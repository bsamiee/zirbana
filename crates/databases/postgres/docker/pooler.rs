use core::{cmp::Ordering, fmt::Display, iter, net::Ipv4Addr, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use bollard::container::LogOutput;
use bollard::models::{ContainerCreateBody, ExecConfig, HostConfig, ResourcesUlimits};
use futures::StreamExt;
use futures::future::{join, join_all, join3};
use ipnet::Ipv4Net;
use itertools::Itertools;
use secrecy::{ExposeSecret, SecretString};
use sqlx::{AssertSqlSafe, PgConnection, Row};
use tokio::io::AsyncWriteExt;
use zirbana_docker::containers::files::{FileUpdate, Upload, UploadChange};
use zirbana_docker::containers::health::{Check, Probe};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Project, containers::exec::Limits, projects::plan::Plan, projects::plan::Policy};
use zirbana_registry::PinnedImage;

use super::containers::{READY, readiness, upload};
use super::tls::{self, ServerTls};
use crate::connection::{Access, Connection, Tls};
use crate::errors::{Cause, PostgresError};
use crate::installation::{POOLER, POOLER_PORT};
use crate::pgbouncer::{DatabaseRoutes, Entry, OPEN_FILES, PoolerLimits, PoolerSample, Routes, Step, Timeline, answer, count, entries, listed, servers, unless_absent};
use crate::roles::{PooledLogin, PoolerChanges};
use crate::server::{Server, identifier, poll, with_connection};

// --- [VALUES] --------------------------------------------------------------------------

const FOLDER: &str = "/etc/pgbouncer";

const SETTINGS: &str = "/etc/pgbouncer/pgbouncer.ini";

const LIMITS: &str = "/etc/pgbouncer/limits.ini";

const LOGINS: &str = "/etc/pgbouncer/userlist.txt";

const ROUTES: &str = "/etc/pgbouncer/routes.ini";

const AUTHORITY: &str = "/etc/pgbouncer/authority.pem";

const ANSWER: Duration = Duration::from_secs(5);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Pooler<'pooler> {
    pub docker: &'pooler Docker,
    pub project: &'pooler Project,
    pub name: &'pooler str,
    pub port: NonZero<u16>,
    pub password: &'pooler SecretString,
}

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
    pub connected: BTreeSet<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Pooler<'_> {
    fn unit(&self) -> String { self.project.container_name(self.alias()) }

    fn alias(&self) -> String { format!("{}-{POOLER}", self.name) }

    pub fn container(&self, configuration: &PoolerConfiguration) -> Result<ContainerSpec, PostgresError> {
        let PoolerConfiguration { image, labels, limits, routes, .. } = configuration;
        let runtime = [upload(LIMITS, limits.to_string()), upload(ROUTES, routes.render()?)];
        let uploads = self.settings(configuration, [Ipv4Net::from(Ipv4Addr::LOCALHOST)])?.into_iter().chain(runtime).map(|file| Upload { on_change: UploadChange::Keep, ..file }).collect();
        let descriptors = i64::try_from(OPEN_FILES).ok();
        let service = ContainerSpec::service(self.project, &self.alias(), image.clone(), &[(POOLER_PORT, Some(self.port))], ContainerCreateBody {
            cmd: Some(["pgbouncer", SETTINGS].map(str::to_owned).into()),
            user: Some("postgres".to_owned()),
            labels: Some(labels.clone().into_iter().collect()),
            stop_signal: Some("SIGINT".to_owned()),
            stop_timeout: Some(90),
            host_config: Some(HostConfig {
                init: Some(true),
                ulimits: Some(vec![ResourcesUlimits { name: Some("nofile".to_owned()), soft: descriptors, hard: descriptors }]),
                ..HostConfig::default()
            }),
            ..ContainerCreateBody::default()
        });
        Ok(ContainerSpec { probe: Probe { check: Some(Check::Command(readiness(POOLER_PORT, POOLER))), within: READY, .. }, uploads, ..service })
    }

    pub async fn run(&self, configuration: &PoolerConfiguration, within: Duration) -> Result<(), PostgresError> {
        let own = self.unit();
        self.docker.recover_replacements(self.project, |unit| *unit == own).await?;
        let held = self.routes().await?;
        let led = Some(&held).filter(|held| configuration.routes.order(held) != Ordering::Greater);
        let kept = |(name, routes): (&String, &DatabaseRoutes)| (name.clone(), led.and_then(|held| held.databases.get(name)).unwrap_or(routes).clone());
        let routes = Routes { timeline: led.map_or(configuration.routes.timeline, |held| held.timeline), databases: configuration.routes.databases.iter().map(kept).collect() };
        let observed = self.docker.observe_project(self.project, NonZero::<usize>::MIN).await?;
        let declared = self.container(&PoolerConfiguration { routes: routes.clone(), ..configuration.clone() })?;
        let plan = Plan::new(&[declared], &[], &observed, &Policy { keeps_undeclared: true, admits_foreign_endpoints: true, .. })?;
        self.docker.apply_plan(plan, NonZero::<usize>::MIN).await?;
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
        let settings = format!(
            "[databases]
%include {ROUTES}

[pgbouncer]
listen_addr = *
%include {}
auth_file = {LOGINS}
admin_users = {POOLER}
default_pool_size = 1
max_user_connections = 1
ignore_startup_parameters = extra_float_digits
track_extra_parameters = statement_timeout, lock_timeout, transaction_timeout, idle_in_transaction_session_timeout, jit
log_connections = 0
log_disconnections = 0
reserve_pool_timeout = 0.001
server_idle_timeout = 10
server_login_retry = 0.1
server_fast_close = 1
server_tls_sslmode = {}
{}client_login_timeout = 120
query_wait_timeout = 120
tcp_keepidle = 5
tcp_keepintvl = 2
tcp_keepcnt = 3
tcp_user_timeout = 10000
dns_max_ttl = 1
dns_nxdomain_ttl = 1
%include {LIMITS}
",
            tls::POOLER_SETTINGS,
            tls.ssl_mode(),
            roots.into_iter().format_with("", |file, write| write(&format_args!("server_tls_ca_file = {file}\n")))
        );
        let authority = tls.authority().map(|certificates| upload(AUTHORITY, certificates));
        Ok([upload(SETTINGS, settings), upload(LOGINS, self.render(logins)?)].into_iter().chain(authority).chain(tls::pooler(client_tls.as_ref(), networks)).collect())
    }

    // --- [FILES]

    fn render(&self, logins: &BTreeMap<String, SecretString>) -> Result<String, PostgresError> {
        let is_representable = |text: &str| !text.contains(char::is_control);
        let refused = logins.iter().filter(|(name, secret)| !is_representable(name) || name.contains(['\'', '"']) || !is_representable(secret.expose_secret()));
        PostgresError::unless("pooler", refused.map(|(name, _)| format!("cannot hold login `{name}`, as its files take no quotes and no control characters")))?;
        let console = [(POOLER, self.password)];
        let lines = console.into_iter().chain(logins.iter().map(|(name, secret)| (name.as_str(), secret)));
        Ok(lines.format_with("", |(name, secret), write| write(&format_args!("\"{name}\" \"{}\"\n", secret.expose_secret().replace('"', "\"\"")))).to_string())
    }

    async fn read(&self, path: &str) -> Result<String, PostgresError> {
        let file = self.docker.read_file(&self.project.namespace, &self.unit(), path, Limits { .. }).await?;
        Ok(file.map_or_default(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    }

    async fn logins(&self) -> Result<BTreeMap<String, SecretString>, PostgresError> {
        let file = self.read(LOGINS).await?;
        let entries = file.lines().filter_map(|line| line.strip_prefix('"')?.strip_suffix('"')?.split_once("\" \""));
        Ok(entries.filter(|(name, _)| *name != POOLER).map(|(name, secret)| (name.to_owned(), secret.replace("\"\"", "\"").into())).collect())
    }

    async fn load(&self, console: &mut PgConnection, files: Vec<Upload>) -> Result<(), PostgresError> {
        let held = join_all(files.iter().map(|file| self.read(&file.path))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        let uploads = iter::zip(files, held).filter(|(file, held)| held.as_bytes() != file.bytes.expose_secret()).map(|(file, _)| file).collect::<Vec<_>>();
        if !uploads.is_empty() {
            self.docker.update_files(&self.project.namespace, &self.unit(), &FileUpdate { uploads, .. }).await?;
        }
        Ok(answer(console, "RELOAD").await.map(drop)?)
    }

    async fn exclusively<T>(&self, change: impl AsyncFnOnce() -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let command = ["flock".to_owned(), format!("--timeout={}", READY.as_secs()), FOLDER.to_owned()].into_iter().chain(["sh", "-c", "echo; exec cat"].map(str::to_owned));
        let config = ExecConfig { cmd: Some(command.collect()), attach_stdin: Some(true), ..ExecConfig::default() };
        let mut lock = self.docker.attach_exec(&self.unit(), config).await?;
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
        let unit = self.unit();
        let pooler = self.docker.container(&unit).await?.ok_or_else(|| DockerError::Missing { subject: format!("container {unit}") })?;
        let settings = self.settings(configuration, tls::own_networks(&pooler))?;
        let configuring = self.exclusively(async || {
            let former = self.logins().await?;
            self.with_console(async |console| self.load(console, settings).await).await.map(|()| former)
        });
        self.disconnect(&configuring.await?.into_keys().filter(|login| !configuration.logins.contains_key(login)).collect(), within).await
    }

    // --- [CONSOLE]

    pub(super) async fn with_console<T>(&self, run: impl AsyncFnOnce(&mut PgConnection) -> Result<T, PostgresError>) -> Result<T, PostgresError> {
        let session = async |port| {
            let console = Connection { port, user: POOLER, password: self.password, database: POOLER, .. }.options()?.extra_float_digits(None);
            with_connection(&console, run).await
        };
        self.docker.with_loopback(self.port, session).await
    }

    async fn settles(&self, within: Duration, is_settled: impl AsyncFn(&mut PgConnection) -> Result<bool, PostgresError>) -> Result<bool, PostgresError> {
        let polling = poll(within, async || match self.with_console(&is_settled).await {
            Err(lost) if lost.query().map(Cause::from) == Some(Cause::Unreachable) => Ok(Err(Some(lost))),
            observed => Ok(observed?.ok_or(None)),
        });
        match polling.await? {
            Ok(()) => Ok(true),
            Err(Some(Some(lost))) => Err(lost),
            Err(Some(None) | None) => Ok(false),
        }
    }

    // --- [OBSERVATION]

    pub async fn observe(&self) -> Result<PoolerState, PostgresError> {
        let asking = self.with_console(async |console| {
            let (limits, connected) = PoolerLimits::observe(console).await?;
            Ok((limits, connected, entries(console).await?))
        });
        let (answered, routes, logins) = join3(asking, self.routes(), self.logins()).await;
        let (limits, connected, entries) = answered?;
        Ok(PoolerState { limits, routes: Routes::observed(routes?.timeline, &entries), logins: logins?.into_keys().collect(), connected })
    }

    pub async fn sample(&self) -> Result<PoolerSample, PostgresError> { self.with_console(PoolerSample::observe).await }

    // --- [ROUTES]

    pub(super) async fn routes(&self) -> Result<Routes, PostgresError> { Ok(Routes::read(&self.read(ROUTES).await?)) }

    pub(super) async fn lead(&self, console: &mut PgConnection, held: (Option<Timeline>, &BTreeMap<String, Entry>), desired: &Routes) -> Result<(), PostgresError> {
        for step in desired.steps(held) {
            match step {
                Step::Pause(names) => self.pause(console, &names).await?,
                Step::Load => {
                    let loading = self.exclusively(async || {
                        desired.supersede(&self.routes().await?)?;
                        self.load(console, vec![upload(ROUTES, desired.render()?)]).await
                    });
                    loading.await?;
                }
                Step::Reconnect(names) => reconnect(console, &names).await?,
                Step::Resume(names) =>
                    for name in &names {
                        command(console, "RESUME", name).await?;
                    },
            }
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

    pub async fn limit(&self, limits: &PoolerLimits, within: Duration) -> Result<(), PostgresError> { self.change_limits(|_| limits.clone(), within).await }

    async fn change_limits(&self, change: impl FnOnce(&PoolerLimits) -> PoolerLimits, within: Duration) -> Result<(), PostgresError> {
        let limiting = self.exclusively(async || {
            self.with_console(async |console| {
                let (live, _) = PoolerLimits::observe(console).await?;
                let limits = change(&live);
                self.load(console, vec![upload(LIMITS, limits.file(&live))]).await.map(|()| limits)
            })
            .await
        });
        let limits = limiting.await?;
        let exceeding = async |console: &mut PgConnection| {
            let users = listed(console, "SHOW USERS", |row| Ok((row.try_get::<String, _>("name")?, count(row, "current_connections")?))).await?;
            let excess = users.into_iter().filter(|(name, connections)| limits.users.get(name).is_some_and(|limits| *connections > limits.connections));
            Ok::<_, PostgresError>(excess.map(|(name, _)| name).collect::<BTreeSet<_>>())
        };
        let closing = self.with_console(async |console| {
            let excess = exceeding(console).await?;
            let used = listed(console, "SHOW SERVERS", |row| Ok((row.try_get::<String, _>("user")?, row.try_get::<String, _>("database")?))).await?;
            let names = used.into_iter().filter(|(user, _)| excess.contains(user)).map(|(_, database)| database).unique().collect::<Vec<_>>();
            Ok(reconnect(console, &names).await?)
        });
        closing.await?;
        let is_within = self.settles(within, async |console| Ok(exceeding(console).await?.is_empty())).await?;
        is_within.ok_or_else(|| PostgresError::refused("pooler", format_args!("still has more connections than its new limits allow after {within:?}")))
    }

    pub async fn divide<T, E: From<PostgresError>>(poolers: &[(Self, PoolerLimits)], within: Duration, changing_roles: impl Future<Output = Result<T, E>>) -> Result<T, E> {
        let narrowing = join_all(poolers.iter().map(|(pooler, limits)| pooler.change_limits(|live| live.narrowed(limits), within))).await;
        PostgresError::all(narrowing.into_iter().filter_map(Result::err))?;
        let changed = changing_roles.await?;
        let widening = join_all(poolers.iter().map(|(pooler, limits)| pooler.limit(limits, within))).await;
        PostgresError::all(widening.into_iter().filter_map(Result::err))?;
        Ok(changed)
    }

    // --- [LOGINS]

    pub async fn follow(&self, changes: &PoolerChanges, within: Duration) -> Result<BTreeSet<String>, PostgresError> {
        let following = self.exclusively(async || {
            let (held, observed) = join(self.logins(), self.with_console(PoolerLimits::observe)).await;
            let (held, (live, _)) = (held?, observed?);
            let limits = changes.logins.iter().fold(live.clone(), |limits, (user, login)| match login {
                PooledLogin::Admitted { principal, .. } => {
                    let shared = limits.users.get(principal).copied();
                    limits.with(user, shared)
                }
                PooledLogin::Removed => limits.with(user, None),
                PooledLogin::Reset { .. } | PooledLogin::Disconnected { .. } => limits,
            });
            let secrets = changes.logins.iter().filter(|(user, _)| limits.users.contains_key(*user)).filter_map(|(user, login)| match login {
                PooledLogin::Admitted { secret, .. } | PooledLogin::Reset { secret } | PooledLogin::Disconnected { replacement: Some(secret) } => Some((user, secret)),
                PooledLogin::Disconnected { replacement: None } | PooledLogin::Removed => None,
            });
            let kept = held.iter().filter(|(user, _)| !changes.logins.contains_key(*user));
            let logins = kept.chain(secrets).map(|(user, secret)| (user.clone(), secret.clone())).collect();
            let files = vec![upload(LOGINS, self.render(&logins)?), upload(LIMITS, limits.file(&live))];
            self.with_console(async |console| self.load(console, files).await).await
        });
        following.await?;
        let ended = changes.logins.iter().filter(|(_, login)| match login {
            PooledLogin::Disconnected { .. } | PooledLogin::Removed => true,
            PooledLogin::Admitted { .. } | PooledLogin::Reset { .. } => false,
        });
        self.disconnect(&ended.map(|(user, _)| user.clone()).collect(), within).await?;
        self.renew(&changes.databases, within).await
    }

    pub async fn follow_all(poolers: &[Self], server: &Server<'_>, changes: PoolerChanges, within: Duration) -> Result<BTreeSet<String>, PostgresError> {
        let following = join_all(poolers.iter().map(|pooler| pooler.follow(&changes, within))).await;
        let (delayed, refused): (Vec<_>, Vec<_>) = following.into_iter().partition_result();
        PostgresError::all(refused)?;
        let delayed = itertools::concat(delayed);
        let logins = if delayed.is_empty() { changes.logins } else { BTreeMap::new() };
        server.confirm_renewal(PoolerChanges { databases: &changes.databases - &delayed, logins }).await?;
        Ok(delayed)
    }

    async fn disconnect(&self, logins: &BTreeSet<String>, within: Duration) -> Result<(), PostgresError> {
        if logins.is_empty() {
            return Ok(());
        }
        let connected = async |console: &mut PgConnection| {
            let clients = listed(console, "SHOW CLIENTS", |row| Ok((row.try_get::<String, _>("user")?, row.try_get::<i32, _>("id")?.cast_unsigned()))).await?;
            Ok::<_, PostgresError>(clients.into_iter().filter(|(user, _)| logins.contains(user)).map(|(_, client)| client).collect::<BTreeSet<_>>())
        };
        let former = self.with_console(&connected).await?;
        let is_clear = self.settles(within, async |console| {
            let leaving = &connected(console).await? & &former;
            for client in &leaving {
                unless_absent(console, format!("KILL_CLIENT {client}"), "client not found").await?;
            }
            Ok(leaving.is_empty())
        });
        is_clear.await?.ok_or_else(|| PostgresError::refused("pooler", format_args!("still has clients of {} after disconnecting them for {within:?}", logins.iter().format(", "))))
    }

    async fn renew(&self, databases: &BTreeSet<String>, within: Duration) -> Result<BTreeSet<String>, PostgresError> {
        let names = databases.iter().flat_map(|database| Access::ALL.map(|access| access.name(database))).collect::<BTreeSet<_>>();
        let renewing = self.with_console(async |console| {
            let present = entries(console).await?.into_keys().filter(|name| names.contains(name)).collect::<Vec<_>>();
            Ok(reconnect(console, &present).await?)
        });
        renewing.await?;
        let delayed = async |console: &mut PgConnection| {
            let former = servers(console).await?.into_iter().filter(|server| server.is_retired && names.contains(&server.database));
            Ok::<_, PostgresError>(former.map(|server| Access::parse(&server.database).0.to_owned()).collect::<BTreeSet<_>>())
        };
        self.settles(within, async |console| Ok(delayed(console).await?.is_empty())).await?;
        self.with_console(delayed).await
    }
}

async fn command(console: &mut PgConnection, verb: &str, name: &str) -> Result<(), sqlx::Error> { answer(console, AssertSqlSafe(format!("{verb} {}", identifier(name)))).await.map(drop) }

async fn reconnect(console: &mut PgConnection, names: &[String]) -> Result<(), sqlx::Error> {
    for name in names {
        command(console, "RECONNECT", name).await?;
    }
    Ok(())
}
