use core::error::Error;
use core::iter;
use core::net::Ipv4Addr;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;
use std::sync::Arc;

use aws_sdk_s3::error::SdkError;
use bollard::models::ContainerSummaryStateEnum::{self, CREATED, RUNNING};
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use hyper::{Method, Uri};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use redis::ErrorKind;
use russh::keys::agent::client::AgentClient;
use russh::keys::{PrivateKey, PublicKey};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::{Connection, PgConnection};
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;
use url::Url;
use zirbana::daemon::HostDuty;
use zirbana::decoding::read;
use zirbana::hosting::ResourceKind;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_backup::Archive;
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::rotation::{Plan, Rotated};
use zirbana_deployment::state::work::rotation::Phase;
use zirbana_docker_tests::{Network, Outage};
use zirbana_faults::Failpoint;
use zirbana_object_storage::{Endpoint, REGION};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_postgres_tests::sqlstate;
use zirbana_provisioning::graph::Interruption;
use zirbana_telemetry::storage::StoredSeries;

use super::monitoring::query;
use super::paths::{mesh, mesh_address};
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, answering, app, eventually, internet, undisturbed};
use crate::support::machines::{Machine, creates_a_component, starts_a_container, writes_the_routes};
use crate::support::services::{database_server, recorded_port};
use crate::support::stores::{Archives, archive_store_on};
use crate::support::{BUSYBOX, Invocation, WITHIN, succeeded, variant};

// --- [VALUES] --------------------------------------------------------------------------

const KEYS: &str = "/root/.ssh/authorized_keys";

const SERVERS: [&str; 3] = ["instance:ledger", "instance:media", "instance:rows"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Login {
    Database(Url),
    Keys(Url),
    Bucket { endpoint: Url, region: String, name: String, id: String, secret: String },
}

impl Login {
    fn all(variables: &[String]) -> BTreeSet<Self> {
        let variables = variables.iter().filter_map(|variable| variable.split_once('=')).collect::<BTreeMap<_, _>>();
        let addresses = variables.values().filter_map(|value| value.parse::<Url>().ok()).filter_map(|url| match url.scheme() {
            "postgresql" => Some(Self::Database(url)),
            "redis" => Some(Self::Keys(url)),
            _ => None,
        });
        let buckets = variables.iter().filter_map(|(name, id)| {
            let resource = name.strip_suffix("_ACCESS_KEY_ID")?;
            let field = |field: &str| variables.get(format!("{resource}_{field}").as_str()).map(|&value| value.to_owned());
            Some(Self::Bucket { endpoint: field("ENDPOINT")?.parse().ok()?, region: field("REGION")?, name: field("BUCKET")?, id: (*id).to_owned(), secret: field("SECRET_ACCESS_KEY")? })
        });
        iter::chain(addresses, buckets).collect()
    }

    const fn address(&self) -> &Url {
        match self {
            Self::Database(url) | Self::Keys(url) | Self::Bucket { endpoint: url, .. } => url,
        }
    }

    async fn is_accepted(&self, web: &Machine) -> Result<bool, Box<dyn Error>> {
        let address = self.address();
        let port = address.port().and_then(NonZero::new).ok_or_else(|| format!("{address} has no port"))?;
        let local = match address.host_str().and_then(|host| host.parse::<Ipv4Addr>().ok()) {
            Some(host) if host.is_loopback() => web.forward(port).await?,
            _ => web.reach(port).await?,
        };
        let mut reached = address.clone();
        reached.set_host(Some("127.0.0.1"))?;
        reached.set_port(Some(local.get())).map_err(|()| format!("{address} takes no port"))?;
        match self {
            Self::Database(_) => match sqlstate(PgConnection::connect_with(&reached.as_str().parse()?).await)?.as_deref() {
                None => Ok(true),
                Some("28P01" | "28000" | "08P01") => Ok(false),
                Some(state) => Err(format!("{address} answers {state}").into()),
            },
            Self::Keys(_) => match redis::Client::open(reached)?.get_multiplexed_async_connection().await {
                Ok(_) => Ok(true),
                Err(refusal) if refusal.kind() == ErrorKind::AuthenticationFailed => Ok(false),
                Err(error) => Err(error.into()),
            },
            Self::Bucket { region, name, id, secret, .. } => {
                let storage = Endpoint::new(reached.as_str().trim_end_matches('/'), region).open(AccessKey { id, secret, session_token: None });
                match storage.s3().list_objects_v2().bucket(name).send().await {
                    Ok(_) => Ok(true),
                    Err(SdkError::ServiceError(refusal)) if refusal.raw().status().as_u16() == StatusCode::FORBIDDEN.as_u16() => Ok(false),
                    Err(error) => Err(error.into()),
                }
            }
        }
    }
}

#[derive(Debug)]
struct Access {
    programs: BTreeMap<Address, BTreeSet<Login>>,
    roles: BTreeSet<String>,
    duties: String,
}

impl Access {
    async fn read(shop: &Deployment) -> Result<Self, Box<dyn Error>> {
        let [web] = &shop.machines;
        Ok(Self { programs: held(shop, RUNNING).await?, roles: passwords(web).await?.into_keys().collect(), duties: duties(shop)? })
    }
}

#[derive(Deserialize)]
struct Archived {
    archives: Vec<Archive>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

fn rotation<const MACHINES: usize>(shop: &Deployment<MACHINES>, options: &[&str]) -> Command {
    let mut command = shop.engine(&[&["rotate", "production", "--json"], options].concat());
    command.envs(internet()).env("ZIRBANA_LOG", "zirbana=info");
    command
}

async fn answered<T: DeserializeOwned>(mut command: Command) -> Result<(ExitCode, T), Box<dyn Error>> {
    let output = command.within(WITHIN).await?;
    let answer = variant(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
    Ok((ExitCode::try_from(output.status).map_err(|_| format!("{output:?}"))?, answer))
}

async fn settled(mut command: Command, phase: Phase) -> Result<Rotated, Box<dyn Error>> {
    let rotated: Rotated = variant(succeeded(command.envs(internet()).within(WITHIN).await?)?.as_bytes())?;
    match rotated.phase {
        reached if reached == phase => Ok(rotated),
        _ => Err(format!("expected a rotation that is {phase}: {rotated}").into()),
    }
}

async fn expect_refusal(mut command: Command) -> Result<(), Box<dyn Error>> {
    let output = command.within(WITHIN).await?;
    let is_refused = ExitCode::try_from(output.status) == Ok(ExitCode::DataErr) && output.stdout.is_empty();
    is_refused.ok_or_else(|| format!("expected a refusal before anything began: {output:?}").into())
}

// --- [MOMENTS]

async fn ends_a_login(web: &Machine) -> Result<impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static, Box<dyn Error>> {
    let servers = web.components().await?.into_iter().filter(|(address, _)| matches!(address.root(), Segment::Instance(_))).map(|(_, container)| container);
    let (servers, has_moved) = (Arc::new(servers.collect::<BTreeSet<_>>()), Arc::new(AtomicBool::new(false)));
    Ok(move |method: &Method, uri: &Uri| {
        let has_moved = has_moved.fetch_or(creates_a_component(method, uri), Ordering::Relaxed);
        has_moved && *method == Method::PUT && uri.path().strip_suffix("/archive").and_then(|path| path.rsplit('/').next()).is_some_and(|container| servers.contains(container))
    })
}

async fn killed_while(shop: &Deployment, phase: Phase, options: &[&str], is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> Result<(), Box<dyn Error>> {
    let [web] = &shop.machines;
    match timeout(WITHIN, web.killed(rotation(shop, options), is_effect)).await {
        Ok(killed) => killed.map_err(|error| format!("a rotation that should die while it is {phase}: {error}"))?,
        Err(error) => return Err(format!("no step of the rotation was the one to die at while it is {phase}: {error}. It stands at {:?}", answered::<Plan>(rotation(shop, &[])).await).into()),
    }
    let (_, open) = answered::<Plan>(rotation(shop, &[])).await?;
    (open.phase == phase).ok_or_else(|| format!("the rotation died while it was {}, and not {phase}", open.phase).into())
}

// --- [LOGINS]

async fn held(shop: &Deployment, state: ContainerSummaryStateEnum) -> Result<BTreeMap<Address, BTreeSet<Login>>, Box<dyn Error>> {
    let [web] = &shop.machines;
    let containers = web.docker.summaries().await?.into_iter().filter(|container| container.state == Some(state));
    let programs = containers.filter_map(|container| Some((Address::from(&Component::read(container.labels.as_ref())?), container.id?)));
    let programs = programs.map(|(program, container)| {
        let variables = read::<Vec<String>>(web.exec(&["docker", "inspect", "--format", "{{json .Config.Env}}", &container])?.as_bytes())?;
        Ok((program, Login::all(&variables)))
    });
    programs.filter_ok(|(_, logins)| !logins.is_empty()).collect()
}

fn joined(programs: &BTreeMap<Address, BTreeSet<Login>>) -> BTreeSet<Login> { programs.values().flatten().cloned().collect() }

fn held_by_daemon(web: &Machine, unit: &str) -> io::Result<BTreeSet<Login>> {
    let variables = web.exec(&["sh", "-ec", r#"tr '\0' '\n' <"/proc/$(systemctl show --property=MainPID --value "$0")/environ""#, unit])?;
    Ok(Login::all(&variables.lines().map(str::to_owned).collect_vec()))
}

async fn passwords(web: &Machine) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let logins = web.query(ADMINISTRATOR, "SELECT rolname, rolpassword FROM pg_authid WHERE rolcanlogin AND rolpassword IS NOT NULL").await?;
    Ok(logins.lines().filter_map(|login| login.split_once('|')).map(|(role, password)| (role.to_owned(), password.to_owned())).collect())
}

async fn administrator(shop: &Deployment) -> Result<BTreeSet<Login>, Box<dyn Error>> {
    let (state, rows) = (shop.state().await?, literal!(Name, "rows"));
    let (port, valid) = (recorded_port(database_server(&state)?, PORT)?, state.valid_logins(&rows)?);
    let address = format!("postgresql://{}:{}@127.0.0.1:{port}/{ADMINISTRATOR}", valid.administrator.user, valid.administrator.password.expose_secret());
    Ok(BTreeSet::from([Login::Database(address.parse()?)]))
}

async fn sign_in(web: &Machine, valid: &BTreeSet<Login>, ended: &BTreeSet<Login>) -> Result<(), Box<dyn Error>> {
    let asking = stream::iter(valid | ended).then(async |login| Ok::<_, Box<dyn Error>>((login.is_accepted(web).await?, login)));
    let (accepted, refused): (BTreeSet<_>, BTreeSet<_>) =
        asking.try_collect::<Vec<_>>().await?.into_iter().partition_map(|(is_accepted, login)| if is_accepted { Either::Left(login) } else { Either::Right(login) });
    let (locked_out, open) = (&refused - ended, &accepted - valid);
    (locked_out.is_empty() && open.is_empty()).ok_or_else(|| format!("locked out: {locked_out:#?}\nended and still accepted: {open:#?}").into())
}

fn configure_sshd(web: &Machine, settings: &str) -> io::Result<()> {
    web.system.exec(&["tee", "/etc/ssh/sshd_config.d/sources.conf"], &format!("{settings}\n"))?;
    web.exec(&["systemctl", "restart", "ssh.service"]).map(drop)
}

// --- [DUTIES]

fn duty(shop: &Deployment, duty: HostDuty) -> String { format!("{}{duty}.service", service_prefix(&shop.project)) }

fn monitor_settings(shop: &Deployment) -> String { EngineHome::System.path(Location::Store).join(shop.project.to_string()).join(format!("{}.json", HostDuty::Monitor)).display().to_string() }

fn duties(shop: &Deployment) -> io::Result<String> {
    let [web] = &shop.machines;
    let [backup, monitor, relay] = [HostDuty::Backup, HostDuty::Monitor, HostDuty::OutboxRelay].map(|unit| duty(shop, unit));
    web.exec(&["sh", "-ec", r#"cat "$0" && systemctl show --property=Environment "$@""#, &monitor_settings(shop), &backup, &monitor, &relay])
}

async fn sampled(shop: &Deployment) -> Result<(), Box<dyn Error>> {
    let since = Timestamp::now().to_string();
    eventually(async || -> Result<(), Box<dyn Error>> {
        let series = query::<StoredSeries>(shop, &["series", "--metric", "collection.success", "--since", &since])?;
        let mut pools = series.iter().filter(|series| series.resource.get("collection.source") == Some(&json!("pgbouncer"))).flat_map(|series| &series.samples);
        pools.any(|sample| sample.value.is_some_and(|value| value > 0.0)).ok_or_else(|| format!("the monitor does not get into the pooler: {series:?}").into())
    })
    .await
}

fn back_up(shop: &Deployment) -> io::Result<()> {
    let [web] = &shop.machines;
    web.exec(&["sh", "-c", r#"systemctl start "$0" || { journalctl --no-pager --lines 30 --unit "$0" >&2; exit 1; }"#, &duty(shop, HostDuty::Backup)]).map(drop)
}

fn invocation(web: &Machine, unit: &str) -> io::Result<String> { web.exec(&["systemctl", "show", "--property=InvocationID", "--value", unit]) }

async fn give_up(shop: &Deployment, issued: &BTreeSet<Login>, before: &Access) -> Result<(), Box<dyn Error>> {
    let ([web], former) = (&shop.machines, joined(&before.programs));
    sign_in(web, &(&former | issued), &BTreeSet::new()).await.map_err(|error| format!("both logins count until one is withdrawn: {error}"))?;
    settled(rotation(shop, &["--withdraw", "--apply"]), Phase::Withdrawn).await?;
    let Access { programs, roles, duties } = Access::read(shop).await?;
    assert_eq!(programs, before.programs, "logins of the programs");
    assert_eq!(roles, before.roles, "roles that can sign in");
    assert_eq!(duties, before.duties, "logins of the backup, the monitor and the relay");
    sign_in(web, &former, issued).await
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn consumer(name: &str, resources: &Value) -> Value { app(name, resources, &json!({ "serve": { "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } } })) }

async fn every_store(purpose: &str) -> Result<(Deployment, zirbana_docker_tests::Endpoint), Box<dyn Error>> {
    let mut shop = Deployment::start(purpose).await?;
    let Archives { endpoint, writer, joined, .. } = archive_store_on(&shop.network, "archives").await?;
    shop.author.credentials.extend(writer.map(|(name, value)| (name.to_owned(), value.to_owned())));
    let (media, letters) = (json!({ "bucket": { "name": "media" } }), json!({ "queue": { "name": "letters" } }));
    let apps = [
        ("web", json!({ "db": { "postgres": {} }, "jobs": letters, "cart": { "kv": {} }, "files": media })),
        ("worker", json!({ "db": { "postgres": {} }, "inbox": { "receive": letters }, "files": media })),
    ];
    let [ledger, files, rows] = SERVERS;
    let environment = json!({
        "instances": [
            { "id": ledger, "service": ResourceKind::Kv, "serves": ["app:web"] },
            { "id": files, "service": ResourceKind::Bucket, "serves": ["app:web", "app:worker"] },
            { "id": rows, "service": ResourceKind::Postgres, "serves": ["app:web", "app:worker"] },
        ],
        "collection": { "every": "3s" },
        "backup": { "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } }, "schedule": { "every": "1d", "keep": "7d" } },
    });
    shop.define(&json!(apps.map(|(name, resources)| consumer(name, &resources))), &environment)?;
    shop.converge().await?;
    Ok((shop, joined.ok_or("the store of the archives joined no network")?))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rotation_that_dies_is_finished_by_the_next_command_and_nobody_is_locked_out_or_keeps_an_ended_login() -> Result<(), Box<dyn Error>> {
    let (shop, _archives) = every_store("rotation-finished").await?;
    let [web] = &shop.machines;
    let begin = [SERVERS.as_slice(), &["--apply"]].concat();
    let (first, original) = (joined(&held(&shop, RUNNING).await?), passwords(web).await?);

    killed_while(&shop, Phase::Moving, &begin, creates_a_component).await?;
    web.interrupt(Outage::PowerLoss).await?.end().await?;
    let issued = &joined(&held(&shop, CREATED).await?) - &first;
    assert!(!issued.is_empty(), "the rotation handed no login to the successor of a program");
    eventually(async || sign_in(web, &(&first | &issued), &BTreeSet::new()).await).await.map_err(|error| format!("after the machine lost its power: {error}"))?;
    settled(rotation(&shop, &["--apply"]), Phase::Complete).await?;
    let current = joined(&held(&shop, RUNNING).await?);
    sign_in(web, &current, &first).await?;
    let signing_in = passwords(web).await?;
    let unchanged = signing_in.iter().filter(|(role, password)| original.get(*role) == Some(password)).map(|(role, _)| role).collect_vec();
    assert!(unchanged.is_empty(), "roles that keep the password from before the rotation: {unchanged:?}");

    killed_while(&shop, Phase::Retiring, &begin, ends_a_login(web).await?).await?;
    let programs = held(&shop, RUNNING).await?;
    let mover = engine_role("web_db", EngineRole::Mover);
    web.query(ADMINISTRATOR, &format!("SELECT format('ALTER ROLE %I NOLOGIN', pg_get_userbyid(member)) FROM pg_auth_members WHERE roleid = '{mover}'::regrole \\gexec\n")).await?;
    let mut resume = shop.elsewhere(&["rotate", "production", "--json", "--apply"]);
    resume.env("ZIRBANA_ENGINE_ASSETS", shop.path("unstaged"));
    settled(resume, Phase::Complete).await.map_err(|error| format!("beside a relay that somebody stopped, from a runner without an engine to install: {error}"))?;
    assert_eq!(held(&shop, RUNNING).await?, programs, "a program changes hands once");
    web.interrupt(Outage::PowerLoss).await?.end().await?;
    let next = joined(&programs);
    eventually(async || sign_in(web, &next, &(&first | &current)).await).await.map_err(|error| format!("after a restart of every server: {error}"))?;
    sampled(&shop).await?;
    back_up(&shop)?;
    let Archived { archives } = shop.answer(&["backup", "list", "production"]).await?;
    let archived = archives.iter().flat_map(|Archive { subject, .. }| [subject.service.as_str(), subject.name.as_str()]).collect::<BTreeSet<_>>();
    assert_eq!(&BTreeSet::from(["bucket", "ledger", "rows"]) - &archived, BTreeSet::new(), "what the next backup on schedule could not read: {archives:?}");
    Ok(())
}

#[tokio::test]
async fn a_rotation_given_up_at_any_step_leaves_every_program_and_duty_the_login_it_had() -> Result<(), Box<dyn Error>> {
    let (shop, _archives) = every_store("rotation-withdrawn").await?;
    let [web] = &shop.machines;
    let begin = [SERVERS.as_slice(), &["--apply"]].concat();
    let (original, containers) = (Access::read(&shop).await?, web.components().await?);
    killed_while(&shop, Phase::Issuing, &begin, writes_the_routes).await?;
    give_up(&shop, &BTreeSet::new(), &original).await?;
    assert_eq!(web.components().await?, containers, "nobody had taken a new login, so nothing starts again");
    killed_while(&shop, Phase::Moving, &begin, creates_a_component).await?;
    let issued = &joined(&held(&shop, CREATED).await?) - &joined(&original.programs);
    assert!(!issued.is_empty(), "the rotation handed no login to the successor of a program");
    give_up(&shop, &issued, &original).await?;

    settled(rotation(&shop, &begin), Phase::Complete).await?;
    let (rotated, settings) = (Access::read(&shop).await?, monitor_settings(&shop));
    web.exec(&["mount", "--bind", &settings, &settings])?;
    let (answer, open) = answered::<Rotated>(rotation(&shop, &begin)).await?;
    web.exec(&["umount", &settings])?;
    assert_eq!((answer == ExitCode::Ok, open.phase), (false, Phase::Moving), "the former logins stay for a monitor that got no new one: {open}");
    let issued = &joined(&held(&shop, RUNNING).await?) - &joined(&rotated.programs);
    assert!(!issued.is_empty(), "no program took a new login before the monitor stopped the rotation");
    give_up(&shop, &issued, &rotated).await?;

    let (former, programs, containers) = (administrator(&shop).await?, held(&shop, RUNNING).await?, web.components().await?);
    let finished = settled(rotation(&shop, &["instance:rows/runtime", "--apply"]), Phase::Complete).await?;
    let current = administrator(&shop).await?;
    sign_in(web, &(&current | &joined(&programs)), &former).await.map_err(|error| format!("after a server was rotated alone: {error}"))?;
    assert_eq!((held(&shop, RUNNING).await?, web.components().await?), (programs, containers), "no app takes part, and nothing starts again");

    web.query("web_db", "SELECT jobs.send('letters', '1')").await?;
    eventually(async || Ok((web.query("worker_db", "SELECT count(*) FROM jobs.job").await? == "1").ok_or("the relay does not get in with its new login")?)).await?;
    sampled(&shop).await?;
    back_up(&shop)?;

    let units = duties(&shop)?;
    let again = settled(rotation(&shop, &["--id", &finished.id.to_string(), "--apply"]), Phase::Complete).await?;
    assert_eq!((again.id, administrator(&shop).await?, duties(&shop)?), (finished.id, current, units), "the same rotation again changes nothing");
    Ok(())
}

#[tokio::test]
async fn a_site_answers_while_its_logins_change_and_its_former_release_returns_with_the_current_ones() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("rotation-site").await?;
    let [web] = &shop.machines;
    let resources = json!({ "db": { "postgres": {} }, "cart": { "kv": {} }, "files": { "bucket": {} } });
    for page in ["first", "second"] {
        shop.define(&json!([app("web", &resources, &json!({ "serve": answering(page) }))]), &shop.routed("app:web/process:serve"))?;
        shop.converge().await?;
    }
    let former = joined(&held(&shop, RUNNING).await?);
    let visit = async || -> Result<(), Box<dyn Error>> {
        let page = web.served("example.org").await?;
        (page == "second").ok_or_else(|| format!("a visitor got `{page}` while the logins changed").into())
    };
    undisturbed(visit, settled(rotation(&shop, &["app:web", "--apply"]), Phase::Complete)).await?;
    let current = joined(&held(&shop, RUNNING).await?);
    sign_in(web, &current, &former).await?;

    succeeded(timeout(WITHIN, shop.engine(&["rollback", "production", "--apply"]).envs(internet()).output()).await??)?;
    assert_eq!(web.served("example.org").await?, "first");
    assert_eq!(joined(&held(&shop, RUNNING).await?), current, "copies of the former release that stopped with a login of their own time");
    sign_in(web, &current, &former).await
}

#[tokio::test]
async fn a_rotated_login_outlives_a_lost_state_and_repeats_no_release_task() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("rotation-state").await?;
    let [web] = &shop.machines;
    let media = json!({ "bucket": { "name": "media" } });
    let count = r#"psql "$ZIRBANA_DB_URL" -X -v ON_ERROR_STOP=1 -c 'create table if not exists runs (at timestamptz default now())' -c 'insert into runs default values'"#;
    let processes = json!({ "serve": { "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } }, "migrate": { "entry": ["sh", "-c", count], "run": "release" } });
    let source = json!({ "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } } });
    let resources = json!({ "db": { "postgres": {} }, "cart": { "kv": {} }, "files": media });
    shop.define(&json!([with(app("web", &resources, &processes), &source), consumer("worker", &json!({ "files": media }))]), &json!({}))?;
    shop.converge().await?;
    let first = joined(&held(&shop, RUNNING).await?);
    let rotate = async || settled(rotation(&shop, &["app:web", "--apply"]), Phase::Complete).await;

    rotate().await?;
    let programs = held(&shop, RUNNING).await?;
    let current = joined(&programs);
    sign_in(web, &current, &first).await.map_err(|error| format!("with an app that shares the bucket: {error}"))?;
    shop.converge().await?;
    assert_eq!(held(&shop, RUNNING).await?, programs, "a new login is no new release");
    assert_eq!(web.query("web_db", "SELECT count(*) FROM runs").await?, "1", "the task of the release ran again for a new login");

    fs_err::remove_dir_all(EngineHome::User(shop.home.path()).path(Location::Store))?;
    shop.converge().await?;
    let recovered = joined(&held(&shop, RUNNING).await?);
    sign_in(web, &recovered, &BTreeSet::new()).await.map_err(|error| format!("after the state was lost: {error}"))?;
    rotate().await?;
    let next = joined(&held(&shop, RUNNING).await?);
    sign_in(web, &next, &(&first | &(&current | &recovered))).await.map_err(|error| format!("logins from before and after the loss: {error}"))?;
    let program = web.copy("app:web/process:serve").await?;
    web.exec(&["docker", "exec", &program, "sh", "-c", count]).map_err(|error| format!("the app lost its tables with the state: {error}"))?;
    Ok(())
}

#[tokio::test]
async fn a_state_lost_while_former_logins_end_returns_with_one_login_for_each_role() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("rotation-lost").await?;
    let [web] = &shop.machines;
    let [ledger, files, rows] = SERVERS;
    let instances = [(ledger, ResourceKind::Kv), (files, ResourceKind::Bucket), (rows, ResourceKind::Postgres)].map(|(id, service)| json!({ "id": id, "service": service, "serves": ["app:web"] }));
    let resources = json!({ "db": { "postgres": {} }, "cart": { "kv": {} }, "files": { "bucket": {} } });
    shop.define(&json!([consumer("web", &resources)]), &json!({ "instances": instances }))?;
    shop.converge().await?;
    let begin = [SERVERS.as_slice(), &["--apply"]].concat();
    killed_while(&shop, Phase::Retiring, &begin, ends_a_login(web).await?).await?;

    fs_err::remove_dir_all(EngineHome::User(shop.home.path()).path(Location::Store))?;
    shop.converge().await?;
    let recovered = joined(&held(&shop, RUNNING).await?);
    sign_in(web, &recovered, &BTreeSet::new()).await.map_err(|error| format!("after the state was lost: {error}"))?;
    let state = shop.state().await?;
    for server in ["ledger", "rows"].map(|name| literal!(Name, name)) {
        let valid = state.valid_logins(&server)?;
        let roles = valid.roles.iter().map(|login| login.user).chain(valid.clients.iter().map(|client| &*client.principal));
        let twice = roles.duplicates().chain(valid.former_administrator.map(|login| login.user)).collect_vec();
        assert_eq!(twice, Vec::<&str>::new(), "roles of {server} with a second login, which no rotation is left to end");
    }

    settled(rotation(&shop, &begin), Phase::Complete).await?;
    let next = joined(&held(&shop, RUNNING).await?);
    sign_in(web, &next, &recovered).await.map_err(|error| format!("after the first rotation of the recovered state: {error}").into())
}

#[tokio::test]
async fn a_program_stops_for_a_login_only_when_its_plan_names_it_and_the_caller_allows_it() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("rotation-plan").await?;
    let [web] = &shop.machines;
    let (serve, importer, feed) = ("app:web/process:serve", "container:importer", "daemon:feed");
    let source = json!({ "SOURCE": { "output": { "from": "app:web/database:db", "field": "url" } } });
    let container = json!({
        "id": importer, "image": BUSYBOX, "command": ["sleep", "infinity"], "mounts": { "/inbox": "volume:inbox" }, "env": source, "after": [serve],
        "keep": { "stop": { "signal": "KILL" } }
    });
    let daemon = json!({ "id": feed, "command": ["sleep", "infinity"], "user": "nobody", "env": source, "after": [serve] });
    let environment = json!({ "volumes": [{ "id": "volume:inbox" }], "containers": [container], "daemons": [daemon] });
    shop.define(&json!([consumer("web", &json!({ "db": { "postgres": {} } }))]), &environment)?;
    shop.converge().await?;
    let unit = format!("{}feed.service", service_prefix(&shop.project));
    let running = async || -> Result<_, Box<dyn Error>> { Ok((held(&shop, RUNNING).await?, web.components().await?.remove(&importer.parse::<Address>()?), invocation(web, &unit)?)) };
    let (before, keys) = (running().await?, web.exec(&["cat", KEYS])?);
    let first = &joined(&before.0) | &held_by_daemon(web, &unit)?;
    sign_in(web, &first, &BTreeSet::new()).await?;

    let (answer, plan) = answered::<Plan>(rotation(&shop, &[])).await?;
    let stopping = BTreeMap::<Address, _>::from([(serve.parse()?, Interruption::Connections), (importer.parse()?, Interruption::Service), (feed.parse()?, Interruption::Service)]);
    assert_eq!(plan.programs, stopping, "{plan:?}");
    let refused = plan.refusals.keys().cloned().collect::<BTreeSet<_>>();
    assert_eq!((answer, refused), (ExitCode::DataErr, BTreeSet::<Address>::from([importer.parse()?, feed.parse()?])), "programs that stop only when the caller allows it: {plan:?}");
    expect_refusal(rotation(&shop, &["--apply"])).await?;
    expect_refusal(rotation(&shop, &["--withdraw"])).await?;
    assert_eq!(running().await?, before, "a refused rotation leaves nothing to give up");

    killed_while(&shop, Phase::Moving, &["--interrupt", "--apply"], creates_a_component).await?;
    assert_ne!(web.exec(&["cat", KEYS])?, keys, "the new SSH key is authorized beside the former one");
    let (answer, plan) = answered::<Plan>(rotation(&shop, &["--withdraw"])).await?;
    assert_eq!((answer, plan.phase), (ExitCode::Ok, Phase::Returning), "programs that kept their login have no reason to stop: {plan:?}");
    settled(rotation(&shop, &["--withdraw", "--apply"]), Phase::Withdrawn).await?;
    assert_eq!(running().await?, before, "programs that a withdrawn rotation never reached");
    assert_eq!(web.exec(&["cat", KEYS])?, keys, "the SSH key of a withdrawn rotation still opens the machine");

    let finished = settled(rotation(&shop, &["--interrupt", "--apply"]), Phase::Complete).await?;
    assert_eq!(finished.unsupported, BTreeMap::new());
    let current = &joined(&held(&shop, RUNNING).await?) | &held_by_daemon(web, &unit)?;
    sign_in(web, &current, &first).await.map_err(|error| format!("logins the app, the container and the daemon run with: {error}"))?;
    let [former, current] = [&keys, &web.exec(&["cat", KEYS])?].map(|file| PublicKey::from_openssh(file.trim()));
    assert_ne!(former?.key_data(), current?.key_data());
    shop.converge().await
}

#[tokio::test]
async fn keys_of_a_wireguard_network_change_under_an_open_connection_and_stay_while_a_member_is_silent() -> Result<(), Box<dyn Error>> {
    const HOLD: &str = r#"nohup bash -c '
            exec 3<>"/dev/tcp/$0/22" && read -r banner <&3 && touch /run/open
            until [ -e /run/changed ]; do sleep 0.05; done
            printf "SSH-2.0-client\r\n" >&3 && timeout 10 head -c 1 <&3 >/run/alive
        ' "$0" >/dev/null 2>&1 &
        until [ -e /run/open ]; do sleep 0.05; done"#;
    const ANSWER: &str = "touch /run/changed; for attempt in {1..100}; do [ -s /run/alive ] && exit; sleep 0.1; done; exit 1";
    const GREET: &str = r#"read -r banner <"/dev/tcp/$0/22" && echo "${banner%%-*}""#;
    let shop = Deployment::over(Network::public()?, "rotation-mesh", ["web", "data"]).await?;
    let [web, data] = &shop.machines;
    shop.define(&json!([]), &json!({ "mesh": mesh() }))?;
    shop.converge().await?;
    let keys = || [web, data].try_map(|machine| machine.exec(&["sh", "-c", r#"wg show "$(wg show interfaces)" public-key"#]));
    let members = |addresses: Vec<&Address>| {
        let members = addresses.into_iter().filter(|address| matches!(address.segments(), [Segment::Machine(_), Segment::Mesh(_)]));
        members.map(|address| address.root().to_string()).collect::<BTreeSet<_>>()
    };
    let ([former, other], [at_web, at_data]) = (keys()?, [web, data].try_map(mesh_address)?);

    let (_, plan) = answered::<Plan>(rotation(&shop, &["machine:web"])).await?;
    assert_eq!(members(plan.addresses.iter().collect()), ["machine:web".to_owned()].into(), "{plan:?}");
    data.exec(&["bash", "-c", HOLD, &at_web.to_string()])?;
    settled(rotation(&shop, &["machine:web", "--apply"]), Phase::Complete).await?;
    data.exec(&["bash", "-c", ANSWER]).map_err(|error| format!("the connection that was open during the change: {error}"))?;
    let [first, unchanged] = keys()?;
    assert_eq!((first != former, &unchanged), (true, &other), "only the machine that was asked for gets a new key");
    shop.converge().await?;
    assert_eq!(keys()?, [first.clone(), unchanged.clone()], "the next apply finds the key it expects");

    let outage = data.interrupt(Outage::PowerLoss).await?;
    let (answer, kept) = answered::<Rotated>(rotation(&shop, &["--apply"])).await?;
    let both = BTreeSet::from(["machine:data".to_owned(), "machine:web".to_owned()]);
    assert_eq!((answer, kept.phase, members(kept.unsupported.keys().collect())), (ExitCode::DataErr, Phase::Complete, both), "{kept}");
    outage.end().await?;
    eventually(async || data.connect().await.map(drop)).await?;
    assert_eq!(keys()?, [first.clone(), unchanged.clone()], "nobody changed a key that a silent member had not heard of");

    settled(rotation(&shop, &["--apply"]), Phase::Complete).await?;
    let [next, after] = keys()?;
    assert_eq!([next != first, after != unchanged], [true, true], "every member gets a new key");
    let greeted = [(web, at_data), (data, at_web)].try_map(|(from, to)| from.exec(&["timeout", "10", "bash", "-c", GREET, &to.to_string()]))?;
    assert_eq!(greeted, ["SSH", "SSH"], "both ways over the mesh");
    Ok(())
}

#[tokio::test]
async fn one_login_of_a_store_is_rotated_beside_another_and_ends_with_its_resource() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("rotation-one").await?;
    let [web] = &shop.machines;
    let environment = json!({ "instances": [{ "id": "instance:ledger", "service": ResourceKind::Kv, "serves": ["app:web"] }] });
    let (cart, sessions) = (json!({ "cart": { "kv": {} } }), "app:web/kv:sessions");
    shop.define(&json!([consumer("web", &with(cart.clone(), &json!({ "sessions": { "kv": {} } })))]), &environment)?;
    shop.converge().await?;
    let first = joined(&held(&shop, RUNNING).await?);
    let finished = settled(rotation(&shop, &[sessions, "--apply"]), Phase::Complete).await?;
    let current = joined(&held(&shop, RUNNING).await?);
    let (rotated, kept) = (&current - &first, &current & &first);
    assert_eq!((finished.addresses, rotated.len(), kept.len()), (BTreeSet::<Address>::from([sessions.parse()?]), 1, 1), "one login of two");

    shop.define(&json!([consumer("web", &cart)]), &environment)?;
    shop.converge().await?;
    sign_in(web, &kept, &rotated).await.map_err(|error| format!("a rotated login ends with its resource, and the one beside it stays: {error}"))?;
    expect_refusal(rotation(&shop, &[sessions, "--apply"])).await
}

#[tokio::test]
async fn a_stopped_store_is_rotated_alone_on_its_volume_and_serves_its_app_again() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("rotation-stopped").await?;
    let [web] = &shop.machines;
    let ledger = "instance:ledger";
    let environment = json!({ "instances": [{ "id": ledger, "service": ResourceKind::Kv, "serves": ["app:web"] }] });
    let cart = json!({ "cart": { "kv": {} } });
    shop.define(&json!([consumer("web", &cart)]), &environment)?;
    shop.converge().await?;
    let kept = joined(&held(&shop, RUNNING).await?);

    let server = web.components().await?.remove(&ledger.parse::<Address>()?).ok_or("the store does not run")?;
    web.exec(&["docker", "stop", &server])?;
    expect_refusal(rotation(&shop, &["app:web", "--apply"])).await?;
    shop.converge().await?;
    sign_in(web, &kept, &BTreeSet::new()).await.map_err(|error| format!("after a refused rotation of a store that did not run: {error}"))?;

    shop.define(&json!([]), &json!({}))?;
    shop.converge().await?;
    let volume = web.volumes().await?.into_iter().exactly_one().map_err(|volumes| format!("expected the volume of the store, found {volumes:?}"))?;
    let writer = web.exec(&["docker", "run", "--detach", "--volume", &format!("{volume}:/data"), BUSYBOX, "tail", "-f", "/dev/null"])?;
    let attempts = Failpoint::off();
    let interception = web.intercept(&attempts, starts_a_container)?;
    let (answer, open) = answered::<Rotated>(rotation(&shop, &[ledger, "--apply"])).await?;
    drop(interception);
    assert_eq!((answer, open.phase), (ExitCode::DataErr, Phase::Issuing), "a store whose volume another program writes to: {open}");
    let beside = web.docker.volume_consumers(&volume).await?;
    assert_eq!((attempts.calls(), beside), (0, vec![(writer.clone(), true)]), "a second writer on the volume of another");
    web.exec(&["docker", "rm", "--force", &writer])?;
    let returned = settled(rotation(&shop, &["--withdraw", "--apply"]), Phase::Withdrawn).await?;
    assert_eq!((returned.id, web.components().await?), (open.id, BTreeMap::new()));

    timeout(WITHIN, web.killed(rotation(&shop, &[ledger, "--apply"]), starts_a_container)).await??;
    let helpers = web.docker.volume_consumers(&volume).await?;
    assert_eq!(helpers.iter().map(|(_, is_running)| *is_running).collect_vec(), [true], "the rotation died beside its own server");
    settled(shop.elsewhere(&["rotate", "production", "--json", "--apply"]), Phase::Complete).await?;
    let left = (web.docker.volume_consumers(&volume).await?, web.volumes().await?);
    assert_eq!(left, (Vec::new(), BTreeSet::from([volume])), "nothing runs on the volume, and it stays");

    shop.define(&json!([consumer("web", &cart)]), &environment)?;
    shop.converge().await?;
    let returning = joined(&held(&shop, RUNNING).await?);
    assert_eq!(returning.len(), 1, "the app has one login at the store that was rotated without it: {returning:?}");
    sign_in(web, &returning, &kept).await
}

#[tokio::test]
async fn a_rotated_ssh_key_takes_over_each_entry_of_the_former_one_until_no_source_accepts_that() -> Result<(), Box<dyn Error>> {
    const PLAIN: &str = "no-x11-forwarding";
    const QUOTED: &str = r#"environment="ROTATION_LABEL=deployment operator",no-agent-forwarding"#;
    const COMMENT: &str = " deployment operator";
    const AUTHORITY: &str = "cert-authority";

    let shop = Deployment::start("rotation-ssh").await?;
    let [web] = &shop.machines;
    let socket = shop.path("agent");
    let mut agent = Command::new("ssh-agent").arg("-D").arg("-a").arg(&socket).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let announced = BufReader::new(agent.stdout.take().ok_or("the agent has no output")?).lines().next_line().await?;
    assert!(announced.is_some(), "the agent ended before it named its socket");
    let key = PrivateKey::from_openssh(shop.credentials.get("ZIRBANA_MACHINE_WEB_KEY").ok_or("the machine has no key")?)?;
    AgentClient::connect_uds(&socket).await?.add_identity(&key, &[]).await?;

    let login = web.exec(&["cat", KEYS])?;
    let login = login.trim();
    web.system.exec(&["tee", KEYS], &format!("# {login}\n{AUTHORITY} {login}\n{PLAIN} {login}\n{QUOTED} {login}{COMMENT}\n"))?;
    web.system.exec(&["tee", "/etc/ssh/authorized"], &format!("{login}\n"))?;
    configure_sshd(web, "AuthorizedKeysFile .ssh/authorized_keys /etc/ssh/authorized")?;
    let connection = json!({ "host": { "hostKey": web.host_key }, "identity": { "sshAgent": { "socket": socket } } });
    shop.define(&json!([]), &json!({ "machines": [with(web.declaration(), &json!({ "connection": connection }))] }))?;
    succeeded(timeout(WITHIN, shop.engine(&["state", "adopt", "production", "machine:web"]).output()).await??)?;

    let entries = || -> Result<_, Box<dyn Error>> {
        let file = web.exec(&["cat", KEYS])?;
        let lines = file.lines().collect_array::<4>().ok_or_else(|| format!("expected a disabled entry, an authority and two logins:\n{file}"))?;
        let entry = |options: &str| lines.iter().find_map(|line| line.strip_prefix(options)?.strip_prefix(' ')).ok_or_else(|| format!("no entry with {options}:\n{file}"));
        let quoted = entry(QUOTED)?.strip_suffix(COMMENT).ok_or_else(|| format!("a login lost its comment:\n{file}"))?;
        let [disabled, authority, plain, quoted] = [entry("#")?, entry(AUTHORITY)?, entry(PLAIN)?, quoted].map(|entry| PublicKey::from_openssh(entry).map(|key| key.key_data().clone()));
        Ok(([disabled?, authority?], [plain?, quoted?]))
    };
    let (answer, open) = answered::<Rotated>(rotation(&shop, &["machine:web", "--apply"])).await?;
    assert_eq!((answer, open.phase), (ExitCode::DataErr, Phase::Retiring), "the former key still signs in through another file: {open}");
    configure_sshd(web, "AuthorizedKeysFile .ssh/authorized_keys")?;
    let finished = settled(rotation(&shop, &["--apply"]), Phase::Complete).await?;
    assert_eq!(finished.id, open.id, "the open rotation goes on, and no other one begins");
    let (preserved, first) = entries()?;
    drop(agent);
    let mut again = shop.elsewhere(&["rotate", "production", "--json", "--apply", "machine:web"]);
    again.env_remove("ZIRBANA_MACHINE_WEB_KEY");
    settled(again, Phase::Complete).await?;
    let (kept, second) = entries()?;
    let original = key.public_key().key_data().clone();
    assert_eq!([&preserved, &kept], [&[original.clone(), original.clone()]; 2], "entries that let nobody in with the key");
    assert!(first.iter().chain(&second).all(|entry| *entry != original) && first.iter().all_equal() && second.iter().all_equal() && first != second, "{first:?}, then {second:?}");
    Ok(())
}

#[tokio::test]
async fn a_key_that_a_machine_does_not_accept_is_given_up_and_its_certificate_still_signs_in() -> Result<(), Box<dyn Error>> {
    const CERTIFY: &str = "cd /etc/ssh && ssh-keygen -q -t ed25519 -N '' -f authority && cat >operator.pub && ssh-keygen -q -s authority -I operator -n root operator.pub && cat operator-cert.pub";
    const CERTIFICATES: &str = "TrustedUserCAKeys /etc/ssh/authority.pub";
    const FOREIGN: &str = "# nobody signs in here by a key of their own";

    let shop = Deployment::start("rotation-certificate").await?;
    let [web] = &shop.machines;
    let certificate = web.system.exec(&["sh", "-ec", CERTIFY], &web.exec(&["cat", KEYS])?)?;
    web.system.exec(&["tee", KEYS], &format!("{FOREIGN}\n"))?;
    configure_sshd(web, &format!("{CERTIFICATES}\nAuthorizedKeysFile none"))?;
    let connection = json!({ "host": { "hostKey": web.host_key }, "identity": { "sshCertificate": { "certificate": certificate } } });
    shop.define(&json!([]), &json!({ "machines": [with(web.declaration(), &json!({ "connection": connection }))] }))?;
    succeeded(timeout(WITHIN, shop.engine(&["state", "adopt", "production", "machine:web"]).output()).await??)?;

    let (answer, open) = answered::<Rotated>(rotation(&shop, &["machine:web", "--apply"])).await?;
    assert_eq!((answer, open.phase), (ExitCode::NoPerm, Phase::Issuing), "nobody signs in with the new key while the machine takes certificates alone: {open}");
    assert_ne!(web.exec(&["cat", KEYS])?, FOREIGN, "the rotation left no key behind that somebody has to take back");
    settled(rotation(&shop, &["--withdraw", "--apply"]), Phase::Withdrawn).await?;
    assert_eq!(web.exec(&["cat", KEYS])?, FOREIGN, "the key that was given up is gone");

    configure_sshd(web, &format!("{CERTIFICATES}\nAuthorizedKeysFile .ssh/authorized_keys"))?;
    let (answer, rotated) = answered::<Rotated>(rotation(&shop, &["machine:web", "--apply"])).await?;
    assert_eq!((answer, rotated.phase), (ExitCode::DataErr, Phase::Complete), "{rotated}");
    assert_eq!(rotated.unsupported.into_keys().collect_vec(), ["machine:web".parse::<Address>()?], "whoever issued the certificate has to end it");
    configure_sshd(web, "AuthorizedKeysFile .ssh/authorized_keys")?;
    settled(rotation(&shop, &["machine:web", "--apply"]), Phase::Complete).await.map_err(|error| format!("the new key signs in without the certificate: {error}"))?;
    Ok(())
}
