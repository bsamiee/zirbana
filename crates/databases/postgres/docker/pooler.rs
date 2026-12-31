use core::{cmp::Ordering, fmt::Display, iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, ResourcesUlimits};
use futures::StreamExt;
use futures::future::{OptionFuture, join_all, join3};
use ipnet::Ipv4Net;
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use tokio::io::AsyncWriteExt;
use zirbana_docker::containers::files::{FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, DockerError, containers::exec::Limits, projects::plan::Desired};
use zirbana_registry::PinnedImage;

use super::containers::{READY, readiness, upload};
use super::{Container, tls, tls::ServerTls};
use crate::connection::{Connection, Tls};
use crate::errors::PostgresError;
use crate::installation::{POOLER, POOLER_PORT};
use crate::pgbouncer::{Entry, OPEN_FILES, Pooler, PoolerLimits, Route, Routes, Timeline, Traffic, answer, count, entries, listed, reconnect, servers};
use crate::roles::{Login, PooledLogin};
use crate::server::{identifier, poll};

// --- [VALUES] --------------------------------------------------------------------------

const FOLDER: &str = "/etc/pgbouncer";

const SETTINGS: &str = "/etc/pgbouncer/pgbouncer.ini";

pub(super) const LIMITS: &str = "/etc/pgbouncer/limits.ini";

pub(super) const LOGINS: &str = "/etc/pgbouncer/userlist.txt";

const ROUTES: &str = "/etc/pgbouncer/routes.ini";

const AUTHORITY: &str = "/etc/pgbouncer/authority.pem";

const ANSWER: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PoolerConfiguration {
    pub image: PinnedImage,
    pub labels: BTreeMap<String, String> = BTreeMap::new(),
    pub tls: Tls = Tls::Disabled,
    pub client_tls: Option<ServerTls> = None,
    pub logins: BTreeMap<String, SecretString>,
    pub limits: PoolerLimits,
    pub routes: Routes,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolerState {
    pub limits: PoolerLimits,
    pub routes: Routes,
    pub logins: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'server> Container<'server> {
    pub const fn pooler(self, port: NonZero<u16>, password: &'server SecretString) -> Pooler<'server> {
        Pooler { console: Connection { port, user: POOLER, password, database: POOLER, .. }, container: Some(self) }
    }

    pub(super) fn pooler_name(&self) -> String { self.docker.project.container_name(format_args!("{}-{POOLER}", self.name)) }

    pub(super) fn pooler_spec(&self, image: PinnedImage, port: Option<NonZero<u16>>, user: &str, uploads: impl IntoIterator<Item = Upload>, body: ContainerCreateBody) -> ContainerSpec {
        let descriptors = i64::try_from(OPEN_FILES).ok();
        let service = ContainerSpec::service(&self.docker.project, &format!("{}-{POOLER}", self.name), image, &[(POOLER_PORT, port)], ContainerCreateBody {
            cmd: Some(["pgbouncer", SETTINGS].map(str::to_owned).into()),
            user: Some("postgres".to_owned()),
            stop_signal: Some("SIGINT".to_owned()),
            stop_timeout: Some(90),
            host_config: Some(HostConfig {
                init: Some(true),
                ulimits: Some(vec![ResourcesUlimits { name: Some("nofile".to_owned()), soft: descriptors, hard: descriptors }]),
                ..body.host_config.unwrap_or_default()
            }),
            ..body
        });
        ContainerSpec { probe: Probe { check: Some(Check::Command(readiness(POOLER_PORT, user))), within: READY, .. }, uploads: uploads.into_iter().collect(), ..service }
    }
}

impl Pooler<'_> {
    fn site(&self) -> Result<Container<'_>, PostgresError> { self.container.ok_or_else(|| PostgresError::refused("pooler", "names no container that holds its files")) }

    fn spec(&self, configuration: &PoolerConfiguration) -> Result<ContainerSpec, PostgresError> {
        let PoolerConfiguration { image, labels, limits, routes, .. } = configuration;
        let uploads = self.settings(configuration, [Ipv4Net::from(Ipv4Addr::LOCALHOST)])?.into_iter().chain([upload(LIMITS, limits.to_string()), upload(ROUTES, routes.render()?)]);
        let uploads = uploads.map(|file| Upload { on_change: UploadChange::Keep, ..file });
        let body = ContainerCreateBody { labels: Some(labels.clone().into_iter().collect()), ..ContainerCreateBody::default() };
        Ok(self.site()?.pooler_spec(image.clone(), Some(self.console.port), POOLER, uploads, body))
    }

    pub async fn run(&self, configuration: &PoolerConfiguration, within: Duration) -> Result<(), PostgresError> {
        let (docker, own) = (self.site()?.docker, self.site()?.pooler_name());
        docker.recover(|unit| *unit == own).await?;
        let held = self.routes().await?;
        let led = Some(&held).filter(|held| configuration.routes.order(held) != Ordering::Greater);
        let kept = |(name, route): (&String, &Route)| (name.clone(), led.and_then(|held| held.names.get(name)).unwrap_or(route).clone());
        let routes = Routes { timeline: led.map_or(configuration.routes.timeline, |held| held.timeline), names: configuration.routes.names.iter().map(kept).collect() };
        let declared = self.spec(&PoolerConfiguration { routes: routes.clone(), ..configuration.clone() })?;
        docker.converge(&Desired { keeps_undeclared: true, admits_foreign_endpoints: true, ..declared.into() }).await?;
        self.configure(configuration, within).await?;
        self.limit(&configuration.limits, within).await?;
        if routes == held { Ok(()) } else { self.route(&routes, within).await.map(drop) }
    }

    fn settings(&self, PoolerConfiguration { tls, client_tls, logins, limits, .. }: &PoolerConfiguration, networks: impl IntoIterator<Item: Display>) -> Result<Vec<Upload>, PostgresError> {
        let unlimited = logins.keys().filter(|login| !limits.users.contains_key(*login));
        PostgresError::unless("pooler", unlimited.map(|login| format!("has no connection for `{login}`")))?;
        let roots = match tls {
            Tls::PublicRoots => Some("/etc/ssl/certs/ca-bundle.crt"),
            Tls::Authority(_) | Tls::Server(_) => Some(AUTHORITY),
            Tls::Disabled | Tls::Require => None,
        };
        let own = format!(
            "default_pool_size = 1
max_user_connections = 1
log_connections = 0
log_disconnections = 0
reserve_pool_timeout = 0.001
server_idle_timeout = 10
server_login_retry = 0.1
server_fast_close = 1
server_tls_sslmode = {}
{}client_login_timeout = 120
query_wait_timeout = 120
",
            tls.ssl_mode(),
            roots.into_iter().format_with("", |file, write| write(&format_args!("server_tls_ca_file = {file}\n")))
        );
        let authority = tls.authority().map(|certificates| upload(AUTHORITY, certificates));
        Ok([settings(format_args!("%include {ROUTES}"), POOLER, own), self.render(logins)?].into_iter().chain(authority).chain(tls::pooler(client_tls.as_ref(), networks)).collect())
    }

    // --- [FILES]

    fn render(&self, logins: &BTreeMap<String, SecretString>) -> Result<Upload, PostgresError> {
        let is_representable = |text: &str| !text.contains(char::is_control);
        let refused = logins.iter().filter(|(name, secret)| !is_representable(name) || name.contains(['\'', '"']) || !is_representable(secret.expose_secret()));
        PostgresError::unless("pooler", refused.map(|(name, _)| format!("cannot hold login `{name}`, as its files take no quotes and no control characters")))?;
        let console = Login { user: POOLER, password: self.console.password };
        Ok(user_list(iter::once(console).chain(logins.iter().map(|(user, password)| Login { user, password }))))
    }

    async fn read(&self, path: &str) -> Result<String, PostgresError> {
        let site = self.site()?;
        let file = site.docker.read_file(&site.pooler_name(), path, Limits { .. }).await?;
        Ok(file.map_or_default(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }

    async fn logins(&self) -> Result<BTreeMap<String, SecretString>, PostgresError> { Ok(users(&self.read(LOGINS).await?).filter(|(name, _)| name != POOLER).collect()) }

    async fn load(&self, console: &mut PgConnection, files: Vec<Upload>) -> Result<(), PostgresError> {
        let held = join_all(files.iter().map(|file| self.read(&file.path))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let uploads = iter::zip(files, held).filter(|(file, held)| held.as_bytes() != file.bytes.expose_secret()).map(|(file, _)| file).collect::<Vec<_>>();
        if !uploads.is_empty() {
            self.site()?.docker.update_files(&self.site()?.pooler_name(), &FileUpdate { uploads, .. }).await?;
        }
        Ok(answer(console, "RELOAD").await.map(drop)?)
    }

    pub(crate) async fn exclusively<T>(&self, change: impl AsyncFnOnce() -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let command = ["flock".to_owned(), format!("--timeout={}", READY.as_secs()), FOLDER.to_owned()].into_iter().chain(["sh", "-c", "echo; exec cat"].map(str::to_owned));
        let config = ExecConfig { cmd: Some(command.collect()), attach_stdin: Some(true), ..ExecConfig::default() };
        let mut lock = self.site()?.docker.attach_exec(&self.site()?.pooler_name(), config).await?;
        let reason = match lock.output.next().await.transpose().map_err(DockerError::from)? {
            Some(LogOutput::StdOut { .. }) => None,
            Some(refusal) => Some(refusal.to_string()),
            None => Some(format!("is being changed by another program for more than {READY:?}")),
        };
        reason.map_or(Ok(()), |reason| Err(PostgresError::refused("pooler", reason)))?;
        let changed = change().await?;
        lock.input.shutdown().await?;
        Ok(changed)
    }

    pub async fn configure(&self, configuration: &PoolerConfiguration, within: Duration) -> Result<(), PostgresError> {
        let unit = self.site()?.pooler_name();
        let pooler = self.site()?.docker.container(&unit).await?.ok_or_else(|| DockerError::Missing { subject: format!("container {unit}") })?;
        let settings = self.settings(configuration, tls::own_networks(&pooler))?;
        let configuring = self.exclusively(async || {
            let former = self.logins().await?;
            self.with_console(async |console| self.load(console, settings).await).await.map(|()| former)
        });
        self.disconnect(&configuring.await?.into_keys().filter(|login| !configuration.logins.contains_key(login)).collect(), within).await
    }

    // --- [OBSERVATION]

    pub async fn observe(&self) -> Result<PoolerState, PostgresError> {
        let asking = self.with_console(async |console| Ok((PoolerLimits::observe(console).await?, entries(console).await?)));
        let (answered, routes, logins) = join3(asking, self.routes(), self.logins()).await;
        let (limits, entries) = answered?;
        Ok(PoolerState { limits, routes: Routes { timeline: routes?.timeline, names: entries.into_iter().map(|(name, entry)| (name, entry.route)).collect() }, logins: logins?.into_keys().collect() })
    }

    // --- [ROUTES]

    pub(super) async fn routes(&self) -> Result<Routes, PostgresError> { Ok(Routes::read(&self.read(ROUTES).await?)) }

    pub(super) async fn lead(&self, console: &mut PgConnection, held: (Option<Timeline>, &BTreeMap<String, Entry>), desired: &Routes) -> Result<(), PostgresError> {
        let (_, live) = held;
        let moves = |route: &Route, entry: &Entry| !entry.route.is_beside(route);
        self.pause(console, &desired.due(live, |route, entry| entry.is_some_and(|entry| !entry.is_paused() && (route.traffic.waits() || moves(route, entry))))).await?;
        if !desired.are_loaded(held) {
            let loading = self.exclusively(async || {
                desired.supersede(&self.routes().await?)?;
                self.load(console, vec![upload(ROUTES, desired.render()?)]).await
            });
            loading.await?;
        }
        self.pause(console, &desired.due(live, |route, entry| entry.is_none() && route.traffic.waits())).await?;
        reconnect(console, desired.due(live, |route, entry| route.traffic == Traffic::Draining && entry.is_some_and(|entry| entry.connections > 0))).await?;
        for name in desired.due(live, |route, entry| !route.traffic.waits() && entry.is_some_and(|entry| entry.is_paused() || moves(route, entry))) {
            command(console, "RESUME", &name).await?;
        }
        Ok(())
    }

    async fn pause(&self, console: &mut PgConnection, names: &[String]) -> Result<(), PostgresError> {
        let pausing = join_all(names.iter().map(|name| self.with_console(async |own| Ok(command(own, "PAUSE", name).await?))));
        let paused = poll(ANSWER, async || {
            let live = entries(console).await?;
            let open = names.iter().filter(|name| !live.get(*name).is_some_and(Entry::is_paused)).join(", ");
            Ok(if open.is_empty() { Ok(()) } else { Err(open) })
        });
        tokio::select! {
            biased;
            answered = pausing => PostgresError::all(answered.into_iter().filter_map(Result::err)),
            is_paused = paused => is_paused?.map_err(|open| PostgresError::refused("pooler", format_args!("does not pause {}", open.unwrap_or_else(|| names.join(", "))))),
        }
    }

    pub async fn route(&self, routes: &Routes, within: Duration) -> Result<bool, PostgresError> {
        let leading = self.with_console(async |console| {
            let held = self.routes().await?;
            routes.supersede(&held)?;
            let live = entries(console).await?;
            self.lead(console, (held.timeline, &live), routes).await
        });
        leading.await?;
        self.settles(within, async |console| Ok(!servers(console).await?.iter().any(|server| server.is_retired))).await
    }

    // --- [LIMITS]

    pub async fn limit(&self, limits: &PoolerLimits, within: Duration) -> Result<(), PostgresError> { self.keep_within(|_| limits.clone(), within).await }

    async fn keep_within(&self, change: impl Fn(PoolerLimits) -> PoolerLimits, within: Duration) -> Result<(), PostgresError> {
        let limits = self.change_limits(&BTreeMap::new(), change).await?;
        let exceeding = async |console: &mut PgConnection| {
            let users = listed(console, "SHOW USERS", |row| Ok((row.try_get::<String, _>("name")?, count(row, "current_connections")?))).await?;
            let excess = users.into_iter().filter(|(name, connections)| limits.users.get(name).is_some_and(|limits| *connections > limits.connections));
            Ok::<_, PostgresError>(excess.map(|(name, _)| name).collect::<BTreeSet<_>>())
        };
        let closing = self.with_console(async |console| {
            let excess = exceeding(console).await?;
            let used = listed(console, "SHOW SERVERS", |row| Ok((row.try_get::<String, _>("user")?, row.try_get::<String, _>("database")?))).await?;
            let names = used.into_iter().filter(|(user, _)| excess.contains(user)).map(|(_, database)| database).unique().collect::<Vec<_>>();
            Ok(reconnect(console, names).await?)
        });
        closing.await?;
        let is_within = self.settles(within, async |console| Ok(exceeding(console).await?.is_empty())).await?;
        is_within.ok_or_else(|| PostgresError::refused("pooler", format_args!("still has more connections than its new limits allow after {within:?}")))
    }

    pub async fn divide<T, E: From<PostgresError>>(poolers: &[(Self, PoolerLimits)], within: Duration, changing_roles: impl Future<Output = Result<T, E>>) -> Result<T, E> {
        let narrowing = join_all(poolers.iter().map(|(pooler, limits)| pooler.keep_within(|live| live.narrowed(limits), within))).await;
        PostgresError::all(narrowing.into_iter().filter_map(Result::err))?;
        let changed = changing_roles.await?;
        let widening = join_all(poolers.iter().map(|(pooler, limits)| pooler.limit(limits, within))).await;
        PostgresError::all(widening.into_iter().filter_map(Result::err))?;
        Ok(changed)
    }

    pub(crate) async fn write(&self, console: &mut PgConnection, file: String, changes: &BTreeMap<String, PooledLogin>, limits: &PoolerLimits) -> Result<(), PostgresError> {
        let logins = OptionFuture::from((self.console.user == POOLER && !changes.is_empty()).then(|| self.logins())).await.transpose()?.map(|held| {
            let secrets = changes.iter().filter(|(user, _)| limits.users.contains_key(*user)).filter_map(|(user, login)| Some((user.clone(), login.secret()?.clone())));
            self.render(&held.into_iter().filter(|(user, _)| !changes.contains_key(user)).chain(secrets).collect())
        });
        self.load(console, iter::once(upload(LIMITS, file)).chain(logins.transpose()?).collect()).await
    }
}

// --- [CONSOLE]

async fn command(console: &mut PgConnection, verb: &str, name: &str) -> Result<(), sqlx::Error> { answer(console, AssertSqlSafe(format!("{verb} {}", identifier(name)))).await.map(drop) }

// --- [FILES]

pub(super) fn settings(databases: impl Display, administrators: impl Display, own: impl Display) -> Upload {
    let settings = format!(
        "[databases]
{databases}

[pgbouncer]
listen_addr = *
%include {}
auth_file = {LOGINS}
admin_users = {administrators}
ignore_startup_parameters = extra_float_digits
track_extra_parameters = statement_timeout, lock_timeout, transaction_timeout, idle_in_transaction_session_timeout, jit
{own}tcp_keepidle = 5
tcp_keepintvl = 2
tcp_keepcnt = 3
tcp_user_timeout = 10000
dns_max_ttl = 1
dns_nxdomain_ttl = 1
%include {LIMITS}
",
        tls::POOLER_SETTINGS
    );
    upload(SETTINGS, settings)
}

pub(super) fn user_list<'login>(logins: impl IntoIterator<Item = Login<'login>>) -> Upload {
    let quoted = |text: &str| text.replace('"', "\"\"");
    let lines = logins.into_iter().format_with("", |Login { user, password }, write| write(&format_args!("\"{}\" \"{}\"\n", quoted(user), quoted(password.expose_secret()))));
    upload(LOGINS, lines.to_string())
}

pub(super) fn users(file: &str) -> impl Iterator<Item = (String, SecretString)> {
    let entries = file.lines().filter_map(|line| line.strip_prefix('"')?.strip_suffix('"')?.split_once("\" \""));
    entries.map(|(name, secret)| (name.replace("\"\"", "\""), secret.replace("\"\"", "\"").into()))
}
