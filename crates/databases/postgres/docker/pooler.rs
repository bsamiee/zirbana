use core::{cmp::Ordering, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, ResourcesUlimits};
use futures::future::{OptionFuture, join_all, join3};
use ipnet::IpNet;
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use sqlx::{AssertSqlSafe, PgConnection};
use tokio::io::{AsyncReadExt, AsyncWriteExt, empty};
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, DockerError};
use zirbana_reachability::paths::Transport;
use zirbana_registry::{PinnedImage, sha256};
use zirbana_terminal::process::{CommandError, ExitStatus, Process};

use super::containers::{READY, readiness, upload};
use super::{Container, tls, tls::ServerTls};
use crate::connection::{roots, ssl_mode};
use crate::errors::PostgresError;
use crate::installation::{POOLER, POOLER_PORT};
use crate::pgbouncer::{LOGIN_RETRY, Live, OPEN_FILES, PooledLogin, Pooler, PoolerLimits, Route, Routes, Traffic, answer, settle};
use crate::roles::random_password;
use crate::server::{SILENCE, identifier, liveness, poll};

// --- [VALUES] --------------------------------------------------------------------------

const SETTINGS: &str = "/etc/pgbouncer/pgbouncer.ini";
const LIMITS: &str = "/etc/pgbouncer/limits.ini";
const LOGINS: &str = "/etc/pgbouncer/userlist.txt";
const ROUTES: &str = "/etc/pgbouncer/routes.ini";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PoolerConfiguration {
    pub tls: Transport = Transport::Plain,
    pub client_tls: Option<ServerTls> = None,
    pub logins: BTreeMap<String, SecretString>,
    pub limits: PoolerLimits,
    pub routes: Routes,
    pub renews_sessions: bool = false,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolerState {
    pub limits: PoolerLimits,
    pub routes: Routes,
    pub logins: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'server> Container<'server> {
    pub const fn pooler(self, port: NonZero<u16>, password: &'server SecretString) -> Pooler<'server> { Pooler { container: self, port, password, .. } }

    pub async fn console(&self) -> Result<Option<(NonZero<u16>, SecretString)>, PostgresError> {
        let running = self.docker.container(&self.pooler_name()).await?.filter(zirbana_docker::containers::Container::is_running);
        let port = running.and_then(|pooler| pooler.served().find(|published| published.container.number == POOLER_PORT)?.port);
        OptionFuture::from(port.map(async |port| Ok((port, self.console_password().await?)))).await.transpose()
    }

    pub async fn console_password(&self) -> Result<SecretString, PostgresError> {
        let file = self.docker.read_file(&self.pooler_name(), LOGINS).await?;
        let held = file.and_then(|file| users(&String::from_utf8_lossy(&file)).find(|(user, _)| user == POOLER));
        Ok(held.map_or_else(random_password, |(_, password)| password))
    }

    pub(super) fn pooler_name(&self) -> String { self.docker.project.container_name(format_args!("{}-{POOLER}", self.name)) }
}

impl Pooler<'_> {
    pub fn spec(&self, image: PinnedImage) -> ContainerSpec {
        let (Container { docker, name, .. }, descriptors) = (self.container, i64::try_from(OPEN_FILES).ok());
        let service = ContainerSpec::service(&docker.project, &format!("{name}-{POOLER}"), image, &[(POOLER_PORT, Some(self.port))], ContainerCreateBody {
            cmd: Some(["pgbouncer", SETTINGS].map(str::to_owned).into()),
            user: Some("postgres".to_owned()),
            stop_signal: Some("SIGINT".to_owned()),
            stop_timeout: Some(90),
            host_config: Some(HostConfig {
                init: Some(true),
                ulimits: Some(vec![ResourcesUlimits { name: Some("nofile".to_owned()), soft: descriptors, hard: descriptors }]),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        });
        ContainerSpec { probe: Probe { check: Some(Check::Command(readiness(POOLER_PORT, POOLER))), within: READY, .. }, ..service }
    }

    pub async fn run(&self, configuration: &PoolerConfiguration, container: ContainerSpec, within: Duration) -> Result<String, PostgresError> {
        let PoolerConfiguration { logins, limits, renews_sessions, .. } = configuration;
        let (docker, own) = (self.container.docker, self.container.pooler_name());
        docker.recover(|unit| *unit == own).await?;

        let held = self.routes().await?;
        let led = Some(&held).filter(|held| configuration.routes.order(held) != Ordering::Greater);
        let kept = |(name, route): (&String, &Route)| (name.clone(), led.and_then(|held| held.names.get(name)).unwrap_or(route).clone());
        let routes = Routes { timeline: led.map_or(configuration.routes.timeline, |held| held.timeline), names: configuration.routes.names.iter().map(kept).collect() };
        let files = self.settings(configuration, [])?.into_iter().chain([upload(LIMITS, limits.to_string()), upload(ROUTES, routes.render()?)]);
        let declared = ContainerSpec { uploads: files.map(|file| Upload { on_change: UploadChange::Keep, ..file }).collect(), ..container };
        docker.install(&declared).await?;

        let pooler = docker.container(&own).await?.ok_or_else(|| DockerError::missing(format!("container {own}")))?;
        let settings = self.settings(configuration, pooler.subnets())?;
        let loading = self.change_files(async |console| {
            let (former, current) = (self.logins().await?, self.routes().await?);
            let moves = routes.names.iter().any(|(name, route)| current.names.get(name).is_some_and(|held| held != route));
            let added = (!moves && routes != current).then(|| routes.supersede(&current).and_then(|()| routes.render())).transpose()?;
            let limits = upload(LIMITS, limits.file(&PoolerLimits::observe(console).await?));
            let ended = former.into_keys().filter(|login| !logins.contains_key(login)).collect::<BTreeSet<_>>();
            Ok(((moves, ended), settings.into_iter().chain([limits]).chain(added.map(|routes| upload(ROUTES, routes))).collect()))
        });
        let (moves, ended) = loading.await?;
        OptionFuture::from(renews_sessions.then(|| self.renew(|_| true))).await.transpose()?;
        self.disconnect(&ended, within).await?;
        self.close_excess(within).await?;
        OptionFuture::from(moves.then(|| self.route(&routes, within))).await.transpose()?;
        Ok(pooler.id)
    }

    pub async fn observe(&self) -> Result<PoolerState, PostgresError> {
        let asking = self.with_console(async |console| Ok((PoolerLimits::observe(console).await?, Live::read(console).await?.routes)));
        let (answered, written, logins) = join3(asking, self.routes(), self.logins()).await;
        let (limits, live) = answered?;
        Ok(PoolerState { limits, routes: Routes { timeline: written?.timeline, ..live }, logins: logins?.into_keys().collect() })
    }

    fn settings(&self, PoolerConfiguration { tls, client_tls, logins, limits, .. }: &PoolerConfiguration, networks: impl IntoIterator<Item = IpNet>) -> Result<Vec<Upload>, PostgresError> {
        const AUTHORITY: &str = "/etc/pgbouncer/authority.pem";
        let unlimited = logins.keys().filter(|login| !limits.users.contains_key(*login));
        PostgresError::unless("pooler", unlimited.map(|login| format!("has no connection for `{login}`")))?;
        let retry = LOGIN_RETRY.as_secs_f64();
        let settings = format!(
            "[databases]
%include {ROUTES}

[pgbouncer]
listen_addr = *
%include {}
auth_file = {LOGINS}
admin_users = {POOLER}
ignore_startup_parameters = extra_float_digits
track_extra_parameters = statement_timeout, lock_timeout, transaction_timeout, idle_in_transaction_session_timeout, jit
default_pool_size = 1
max_user_connections = 1
log_connections = 0
log_disconnections = 0
reserve_pool_timeout = 0.001
server_idle_timeout = 10
server_login_retry = {retry}
server_fast_close = 1
server_tls_sslmode = {}
{}client_login_timeout = 120
query_wait_timeout = 120
{}dns_max_ttl = 1
dns_nxdomain_ttl = 1
%include {LIMITS}
",
            tls::POOLER_SETTINGS,
            ssl_mode(tls),
            roots(tls, ["/etc/ssl/certs/ca-bundle.crt", AUTHORITY]).into_iter().format_with("", |file, write| write(&format_args!("server_tls_ca_file = {file}\n"))),
            liveness(["tcp_keepidle", "tcp_keepintvl", "tcp_keepcnt", "tcp_user_timeout"], SILENCE).format_with("", |(name, value), write| write(&format_args!("{name} = {value}\n")))
        );
        let authority = tls.authority().map(|certificates| upload(AUTHORITY, certificates));
        Ok([upload(SETTINGS, settings), self.render(logins)?].into_iter().chain(authority).chain(tls::pooler(client_tls.as_ref(), networks)).collect())
    }

    // --- [FILES]

    pub(crate) async fn change_limits(&self, logins: &BTreeMap<String, PooledLogin>, change: impl Fn(PoolerLimits) -> PoolerLimits) -> Result<(), PostgresError> {
        let changing = self.change_files(async |console| {
            let live = PoolerLimits::observe(console).await?;
            let limits = change(live.clone());
            let kept = self.logins().await?.into_iter().filter(|(user, _)| !logins.contains_key(user));
            let admitted = logins.iter().filter(|(user, _)| limits.users.contains_key(*user)).filter_map(|(user, login)| match login {
                PooledLogin::Admitted { secret, .. } | PooledLogin::Disconnected { replacement: Some(secret) } => Some((user.clone(), secret.clone())),
                PooledLogin::Disconnected { replacement: None } | PooledLogin::Removed => None,
            });
            let files = vec![upload(LIMITS, limits.file(&live)), self.render(&kept.chain(admitted).collect())?];
            Ok((limits, files))
        });
        let limits = changing.await?;
        let unlimited = limits.users.keys().filter(|user| user.contains('\''));
        PostgresError::unless("pooler", unlimited.map(|user| format!("cannot limit `{user}`, as its files hold no name with a quote")))
    }

    async fn change_files<T>(&self, decide: impl AsyncFnOnce(&mut PgConnection) -> Result<(T, Vec<Upload>), PostgresError>) -> Result<T, PostgresError> {
        let lock = self.lock().await?;
        let changing = self.with_console(async |console| {
            let (decided, files) = decide(&mut *console).await?;
            self.load(lock, console, files).await.map(|()| decided)
        });
        changing.await
    }

    fn render(&self, logins: &BTreeMap<String, SecretString>) -> Result<Upload, PostgresError> {
        let is_representable = |text: &str| !text.contains(char::is_control);
        let refused = logins.iter().filter(|(name, secret)| !is_representable(name) || name.contains(['\'', '"']) || !is_representable(secret.expose_secret()));
        PostgresError::unless("pooler", refused.map(|(name, _)| format!("cannot hold login `{name}`, as its files take no quotes and no control characters")))?;
        let quoted = |text: &str| text.replace('"', "\"\"");
        let users = iter::once((POOLER, self.password)).chain(logins.iter().map(|(user, password)| (user.as_str(), password)));
        let lines = users.format_with("", |(user, password), write| write(&format_args!("\"{}\" \"{}\"\n", quoted(user), quoted(password.expose_secret()))));
        Ok(upload(LOGINS, lines.to_string()))
    }

    async fn read(&self, path: &str) -> Result<String, PostgresError> {
        let file = self.container.docker.read_file(&self.container.pooler_name(), path).await?;
        Ok(file.map_or_default(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }

    async fn logins(&self) -> Result<BTreeMap<String, SecretString>, PostgresError> { Ok(users(&self.read(LOGINS).await?).filter(|(name, _)| name != POOLER).collect()) }

    async fn load(&self, mut lock: Process<DockerError>, console: &mut PgConnection, files: Vec<Upload>) -> Result<(), PostgresError> {
        let held = join_all(files.iter().map(|file| self.read(&file.path))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let changed = iter::zip(files, held).filter(|(file, held)| held.as_bytes() != file.bytes.expose_secret()).map(|(file, _)| {
            let staged = format!("{}.{}", file.path, sha256(file.bytes.expose_secret()).digest());
            (file.path.clone(), Upload { path: staged, ..file })
        });
        let (paths, staged): (Vec<_>, Vec<_>) = changed.unzip();
        if !staged.is_empty() {
            self.container.docker.upload(&self.container.pooler_name(), &staged).await?;
            let moves = iter::zip(&staged, &paths).format_with("", |(file, path), write| write(&format_args!("mv -f {} {path}; ", file.path)));
            lock.write_all(format!("{{ {moves}echo; }}\n").as_bytes()).await.map_err(DockerError::from)?;
            lock.read_u8().await.map_err(DockerError::from)?;
        }
        answer(console, "RELOAD").await?;
        Ok(lock.success(empty()).await.map(drop)?)
    }

    async fn lock(&self) -> Result<Process<DockerError>, PostgresError> {
        const FOLDER: &str = "/etc/pgbouncer";
        let (root, patience) = (ExecConfig { user: Some("0".to_owned()), ..ExecConfig::default() }, format!("--timeout={}", READY.as_secs()));
        let mut lock = self.container.docker.commands(&self.container.pooler_name()).with(root).open(["flock", &patience, FOLDER, "sh", "-c", "echo; exec sh -e"]).await?;
        let locked = lock.read_u8().await.map_err(DockerError::from);
        match locked {
            Err(DockerError::Exited { source: CommandError { status: ExitStatus::Exited(1), .. }, .. }) =>
                Err(PostgresError::refused("pooler", format_args!("is being changed by another program for more than {READY:?}"))),
            locked => Ok(locked.map(|_| lock)?),
        }
    }

    // --- [ROUTES]

    pub async fn route(&self, routes: &Routes, within: Duration) -> Result<bool, PostgresError> {
        let leading = self.with_console(async |console| {
            let open = Live::read(console).await?.routes.names;
            settle(console, &routes.due(|name, _| open.get(name).is_some_and(|held| held.traffic == Traffic::Open))).await?;
            let written = self.settled_routes().await?;
            routes.supersede(&written)?;
            let live = Live::read(console).await?;
            self.lead(console, &live, &written, routes).await
        });
        leading.await?;
        Ok(self.retired(within, |_| true).await?.is_empty())
    }

    pub(super) async fn settled_routes(&self) -> Result<Routes, PostgresError> {
        let lock = self.lock().await?;
        let routes = self.routes().await?;
        lock.success(empty()).await?;
        Ok(routes)
    }

    pub(super) async fn lead(&self, console: &mut PgConnection, live: &Live, written: &Routes, desired: &Routes) -> Result<(), PostgresError> {
        let held = |name: &str| live.routes.names.get(name);
        self.pause(console, &desired.due(|name, route| held(name).is_some_and(|held| held.traffic == Traffic::Open && held != route))).await?;
        let [served, stated, wanted] = [&live.routes, written, desired].map(|routes| routes.clone().with_traffic(Traffic::Open));
        if stated != wanted || served.names != wanted.names {
            let lock = self.lock().await?;
            desired.supersede(&self.routes().await?)?;
            self.load(lock, &mut *console, vec![upload(ROUTES, desired.render()?)]).await?;
        }
        self.pause(console, &desired.due(|name, route| route.traffic != Traffic::Open && held(name).is_none())).await?;
        for name in desired.due(|name, route| route.traffic == Traffic::Draining && live.is_used(name)) {
            command(console, "RECONNECT", &name).await?;
        }
        for name in desired.due(|name, route| route.traffic == Traffic::Open && held(name).is_some_and(|held| held != route)) {
            command(console, "RESUME", &name).await?;
        }
        Ok(())
    }

    async fn routes(&self) -> Result<Routes, PostgresError> { Ok(Routes::read(&self.read(ROUTES).await?)) }

    async fn pause(&self, console: &mut PgConnection, names: &[String]) -> Result<(), PostgresError> {
        const ANSWER: Duration = Duration::from_secs(5);
        let pausing = join_all(names.iter().map(|name| self.with_console(async |own| Ok(command(own, "PAUSE", name).await?))));
        let paused = poll(ANSWER, async || {
            let live = Live::read(console).await?.routes.names;
            let open = names.iter().filter(|name| !live.get(*name).is_some_and(|route| route.traffic != Traffic::Open)).join(", ");
            Ok(if open.is_empty() { Ok(()) } else { Err(open) })
        });
        tokio::select! {
            biased;
            answered = pausing => PostgresError::all(answered.into_iter().filter_map(Result::err)),
            is_paused = paused => is_paused?.map_err(|open| PostgresError::refused("pooler", format_args!("does not pause {}", open.unwrap_or_else(|| names.join(", "))))),
        }
    }
}

async fn command(console: &mut PgConnection, verb: &str, name: &str) -> Result<(), sqlx::Error> { answer(console, AssertSqlSafe(format!("{verb} {}", identifier(name)))).await.map(drop) }

fn users(file: &str) -> impl Iterator<Item = (String, SecretString)> {
    let entries = file.lines().filter_map(|line| line.strip_prefix('"')?.strip_suffix('"')?.split_once("\" \""));
    entries.map(|(name, secret)| (name.replace("\"\"", "\""), secret.replace("\"\"", "\"").into()))
}
