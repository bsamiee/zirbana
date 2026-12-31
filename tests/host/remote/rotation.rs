use core::future::ready;
use core::iter;
use core::net::{Ipv4Addr, SocketAddr};
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;
use std::sync::Arc;

use aws_sdk_s3::error::SdkError;
use bollard::models::ContainerSummaryStateEnum::{self, CREATED, RUNNING};
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use itertools::Itertools;
use jiff::Timestamp;
use redis::ErrorKind;
use russh::keys::agent::client::AgentClient;
use russh::keys::{PrivateKey, PublicKey};
use secrecy::{ExposeSecret, SecretString};
use serde::de::DeserializeOwned;
use serde_json::json;
use sysexits::ExitCode;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::Command;
use tokio::time::timeout;
use url::Url;
use zirbana::daemon::HostDuty;
use zirbana::literal;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_accounts_tests::Outcome;
use zirbana_backup::Archive;
use zirbana_backup_tests::ArchiveStore;
use zirbana_declarations::{
    App, BackupSchedule, HostIdentity, Instance, MachineConnection, Process, ProcessRun, ResourceKind, SshIdentity, Standbys, app, backups, bucket, collection, environment, image, instance, kv,
    place, postgres, queue, receive, ssh_agent, ssh_certificate, volume,
};
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::inspection::Inspection;
use zirbana_deployment::rotation::{PendingWork, Plan, Rotated};
use zirbana_deployment::state::logins::Phase;
use zirbana_docker_tests::{Call, Network, Outage};
use zirbana_faults::{Failpoint, Fault};
use zirbana_object_storage::{Endpoint, REGION};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::postgres::{EngineRole, engine_role};
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_postgres_tests::sqlstate;
use zirbana_provisioning::graph::Interruption;
use zirbana_telemetry::storage::StoredSeries;

use super::continuity::{continuous, status};
use super::lost_machines::{UNATTENDED, primaries};
use super::monitoring::query;
use super::paths::{mesh, mesh_address};
use super::tasks::{ended, finish, outcome, querying_later};
use crate::support::deployment::{ASSETS, Deployment};
use crate::support::fixtures::{eventually, settles, undisturbed};
use crate::support::machines::{Machine, creates_a_component};
use crate::support::programs::{httpd, idle, idle_container, idle_daemon, tenant};
use crate::support::services::{database_server, recorded_port};
use crate::support::stores::{self, bucket_of};
use crate::support::{BUSYBOX, Invocation, Running, Variant, WITHIN, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const KEYS: &str = "/root/.ssh/authorized_keys";

const EVERY_STORE: [&str; 4] = ["instance:ledger", "instance:media", "instance:rows", "--apply"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq)]
struct Access {
    programs: BTreeMap<Address, BTreeSet<Url>>,
    roles: BTreeSet<String>,
    duties: [String; 3],
}

impl Access {
    async fn read(shop: &Deployment) -> Outcome<Self> {
        let [web] = &shop.machines;
        Ok(Self { programs: programs(web, RUNNING).await?, roles: passwords(web).await?.into_keys().collect(), duties: duties(shop)? })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [COMMANDS]

impl<const MACHINES: usize> Deployment<MACHINES> {
    pub(super) fn rotate(&self, options: &[&str]) -> Command {
        let mut command = self.engine(&[&["rotate", "production"][..], options].concat());
        command.env("ZIRBANA_LOG", "zirbana=info");
        command
    }
}

async fn reported<T: DeserializeOwned>(mut command: Command) -> Outcome<(ExitCode, T)> {
    let (exit, Variant { value }) = command.answered().await?;
    Ok((exit, value))
}

async fn expect_refusal(mut command: Command) -> Outcome {
    let output = command.within(WITHIN).await?;
    let is_refused = ExitCode::try_from(output.status)? == ExitCode::DataErr && output.stdout.is_empty();
    is_refused.ok_or_else(|| format!("expected a refusal before anything began: {output:?}").into())
}

async fn ends(rotating: Running, phase: Phase) -> Outcome<Rotated> {
    let rotated = rotating.recorded::<Rotated>().await?;
    (rotated.phase == phase).ok_or_else(|| format!("expected a rotation that is {phase}: {rotated}"))?;
    Ok(rotated)
}

async fn settled(mut command: Command, phase: Phase) -> Outcome<Rotated> { ends(command.as_json().start()?, phase).await }

async fn waiting<const MACHINES: usize>(shop: &Deployment<MACHINES>, options: &[&str]) -> Outcome<Running> {
    let is_waiting = |Inspection { holders, state, .. }: &Inspection| holders.is_empty() && state.iter().flat_map(|state| &state.rotation).any(|rotation| rotation.phase == Phase::Moving);
    let mut rotating = shop.rotate(options).as_json().start()?;
    rotating.until(shop.until(WITHIN / 2, async || shop.inspect().await, is_waiting)).await??;
    Ok(rotating)
}

// --- [MOMENTS]

async fn ends_a_login(web: &Machine) -> Outcome<impl Fn(&Call) -> bool + Clone + Send + Sync + 'static> {
    let servers = web.components().await?.into_iter().filter(|(address, _)| matches!(address.root(), Segment::Instance(_))).map(|(_, container)| container);
    let (servers, has_moved) = (Arc::new(servers.collect::<BTreeSet<_>>()), Arc::new(AtomicBool::new(false)));
    Ok(move |call: &Call| {
        let has_moved = has_moved.fetch_or(creates_a_component(call), Ordering::Relaxed);
        has_moved && matches!(call, Call::Upload { container, .. } if servers.contains(container))
    })
}

async fn killed_while(shop: &Deployment, phase: Phase, options: &[&str], is_effect: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> Outcome {
    let [web] = &shop.machines;
    let killed = web.killed(&mut shop.rotate(options), &Fault::CrashAfter.at(0), is_effect).await;
    let (_, open) = reported::<Plan>(shop.rotate(&[])).await?;
    (killed.is_ok() && open.phase == phase).ok_or_else(|| format!("a rotation that should die while it is {phase} ended with {killed:?}, and stands at {open:?}").into())
}

// --- [LOGINS]

fn credentials<'variable>(variables: impl IntoIterator<Item = &'variable str>) -> BTreeSet<Url> {
    let variables = variables.into_iter().filter_map(|variable| variable.split_once('=')).collect::<BTreeMap<_, _>>();
    let servers = variables.values().filter_map(|value| value.parse::<Url>().ok()).filter(|url| !url.username().is_empty());
    let buckets = variables.iter().filter_map(|(name, id)| {
        let resource = name.strip_suffix("_ACCESS_KEY_ID")?;
        let field = |field: &str| variables.get(format!("{resource}_{field}").as_str());
        let mut bucket = field("ENDPOINT")?.parse::<Url>().ok()?.join(field("BUCKET")?).ok()?;
        bucket.set_username(id).ok()?;
        bucket.set_password(field("SECRET_ACCESS_KEY").copied()).ok()?;
        Some(bucket)
    });
    iter::chain(servers, buckets).collect()
}

async fn programs(on: &Machine, state: ContainerSummaryStateEnum) -> Outcome<BTreeMap<Address, BTreeSet<Url>>> {
    let containers = on.docker.summaries().await?.into_iter().filter(|held| held.state == Some(state));
    let programs = containers.filter_map(|held| Some((Address::from(&Component::read(held.labels.as_ref())?), held.id?)));
    let reading = stream::iter(programs).then(async |(program, id)| -> Outcome<_> {
        let container = on.docker.container(&id).await?.ok_or_else(|| format!("{program} went while its logins were read"))?;
        let variables = container.inspection.config.and_then(|config| config.env).unwrap_or_default();
        Ok((program, credentials(variables.iter().map(String::as_str))))
    });
    reading.try_filter(|(_, logins)| ready(!logins.is_empty())).try_collect().await
}

fn joined(programs: &BTreeMap<Address, BTreeSet<Url>>) -> BTreeSet<Url> { programs.values().flatten().cloned().collect() }

async fn logins(on: &Machine) -> Outcome<BTreeSet<Url>> { Ok(joined(&programs(on, RUNNING).await?)) }

async fn issued(web: &Machine, state: ContainerSummaryStateEnum, former: &BTreeSet<Url>) -> Outcome<BTreeSet<Url>> {
    let issued = &joined(&programs(web, state).await?) - former;
    (!issued.is_empty()).ok_or("the rotation handed no login to a program before it stopped")?;
    Ok(issued)
}

async fn passwords(web: &Machine) -> Outcome<BTreeMap<String, String>> {
    let logins = web.query(ADMINISTRATOR, "SELECT rolname, rolpassword FROM pg_authid WHERE rolcanlogin AND rolpassword IS NOT NULL").await?;
    Ok(logins.lines().filter_map(|login| login.split_once('|')).map(|(role, password)| (role.to_owned(), password.to_owned())).collect())
}

async fn administrator(shop: &Deployment) -> Outcome<BTreeSet<Url>> {
    let state = shop.state().await?;
    let server = database_server(&state)?;
    let login = server.administrator().ok_or("the server has no administrator")?;
    let address = format!("postgresql://{}:{}@127.0.0.1:{}/{ADMINISTRATOR}", login.user, login.password.expose_secret(), recorded_port(server, PORT)?);
    Ok(BTreeSet::from([address.parse()?]))
}

async fn is_accepted(login: &Url, on: &Machine) -> Outcome<bool> {
    let port = login.port().and_then(NonZero::new).ok_or_else(|| format!("{login} has no port"))?;
    let port = match login.host_str().and_then(|host| host.parse::<Ipv4Addr>().ok()) {
        Some(host) if host.is_loopback() => on.forward(port).await?,
        _ => on.reach(port).await?,
    };
    let (user, password, object) = (login.username(), SecretString::from(login.password().unwrap_or_default()), login.path().trim_start_matches('/'));
    match login.scheme() {
        "postgresql" => match sqlstate(zirbana_postgres_tests::login(port, user, &password, object).await)?.as_deref() {
            None => Ok(true),
            Some("28P01" | "28000" | "08P01") => Ok(false),
            Some(state) => Err(format!("{login} answers {state}").into()),
        },
        "redis" => match stores::login(port, user, &password).await {
            Ok(_) => Ok(true),
            Err(refusal) if refusal.kind() == ErrorKind::AuthenticationFailed => Ok(false),
            Err(error) => Err(error.into()),
        },
        _ => {
            let storage = Endpoint::new(&format!("http://127.0.0.1:{port}"), REGION).open(AccessKey { id: user, secret: password.expose_secret(), session_token: None })?;
            match storage.s3().list_objects_v2().bucket(object).send().await {
                Ok(_) => Ok(true),
                Err(SdkError::ServiceError(refusal)) if refusal.raw().status().as_u16() == StatusCode::FORBIDDEN.as_u16() => Ok(false),
                Err(error) => Err(error.into()),
            }
        }
    }
}

async fn sign_in(on: &Machine, valid: &BTreeSet<Url>, ended: &BTreeSet<Url>) -> Outcome {
    let asking = stream::iter(valid | ended).map(Ok).try_filter_map(async |login| -> Outcome<_> { Ok(is_accepted(&login, on).await?.then_some(login)) });
    let accepted = asking.try_collect::<BTreeSet<_>>().await?;
    (accepted == *valid).ok_or_else(|| format!("locked out: {:#?}\nended and still accepted: {:#?}", valid - &accepted, &accepted - valid).into())
}

// --- [DUTIES]

fn settings(shop: &Deployment, duty: HostDuty) -> String { EngineHome::System.path(Location::Store).join(shop.project.to_string()).join(format!("{duty}.json")).display().to_string() }

fn duties(shop: &Deployment) -> io::Result<[String; 3]> {
    let [web] = &shop.machines;
    [HostDuty::Backup, HostDuty::Monitor, HostDuty::OutboxRelay].try_map(|duty| web.exec(&["cat", &settings(shop, duty)]))
}

async fn sampled(shop: &Deployment) -> Outcome {
    let since = Timestamp::now().to_string();
    let sampling = async || -> Outcome {
        let series = query::<StoredSeries>(shop, &["series", "--metric", "collection.success", "--since", &since])?;
        let mut pools = series.iter().filter(|series| series.resource.get("collection.source") == Some(&json!("pgbouncer"))).flat_map(|series| &series.samples);
        Ok(pools.any(|sample| sample.value.is_some_and(|value| value > 0.0)).ok_or_else(|| format!("the monitor does not get into the pooler: {series:?}"))?)
    };
    eventually(sampling).await
}

async fn give_up(shop: &Deployment, issued: &BTreeSet<Url>, before: &Access) -> Outcome {
    let ([web], former) = (&shop.machines, joined(&before.programs));
    sign_in(web, &(&former | issued), &BTreeSet::new()).await.map_err(|error| format!("both logins count until one is withdrawn: {error}"))?;
    settled(shop.rotate(&["--withdraw", "--apply"]), Phase::Withdrawn).await?;
    assert_eq!(Access::read(shop).await?, *before, "logins of the programs, roles that can sign in, and what the backup, the monitor and the relay sign in with");
    sign_in(web, &former, issued).await
}

// --- [HOSTS]

async fn configure_sshd(web: &Machine, configuration: &str) -> io::Result<()> {
    web.place("/etc/ssh/sshd_config.d/sources.conf", format!("{configuration}\n")).await?;
    web.exec(&["systemctl", "restart", "ssh.service"]).map(drop)
}

async fn adopt(shop: &Deployment, identity: impl Into<SshIdentity>) -> Outcome {
    let [web] = &shop.machines;
    let machine = web.handle().connection(MachineConnection::new().host(HostIdentity::host_key(&web.host_key)).identity(identity));
    shop.declare(&shop.backend().environments(environment("production").machines(machine)))?;
    shop.engine(&["state", "adopt", "production", "machine:web"]).text().await.map(drop)
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn consumer(name: &str) -> App { app(name, image(BUSYBOX)).processes("serve", idle()) }

fn servers(web: &App, worker: &App) -> [Instance; 3] {
    [instance(ResourceKind::Kv, "ledger").serves(web), instance(ResourceKind::Bucket, "media").serves([web, worker]), instance(ResourceKind::Postgres, "rows").serves([web, worker])]
}

async fn every_store(purpose: &str) -> Outcome<(Deployment, ArchiveStore)> {
    let (shop, stored) = Deployment::start(purpose).await?.with_archives().await?;
    let (media, letters) = (bucket("media"), queue("letters"));
    let web = consumer("web").resources("db", postgres()).resources("jobs", &letters).resources("cart", kv()).resources("files", &media);
    let worker = consumer("worker").resources("db", postgres()).resources("inbox", receive(&letters)).resources("files", &media);
    let production = shop.production().instances(servers(&web, &worker)).collection(collection().every("3s")).backup(backups(bucket_of(&stored)).schedule(BackupSchedule::new("1d", "7d")));
    shop.deploy(&shop.backend().apps([web, worker]).environments(production)).await?;
    Ok((shop, stored))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [INTERRUPTIONS]

#[tokio::test]
async fn a_rotation_that_dies_is_finished_by_the_next_command_and_nobody_is_locked_out_or_keeps_an_ended_login() -> Outcome {
    let (shop, _archives) = every_store("rotation-finished").await?;
    let [web] = &shop.machines;
    let (first, original) = (logins(web).await?, passwords(web).await?);
    shop.back_up(&["rows/worker_db"]).await?;

    killed_while(&shop, Phase::Moving, &EVERY_STORE, creates_a_component).await?;
    web.interrupt(Outage::PowerLoss).await?.end().await?;
    let both = &first | &issued(web, CREATED, &first).await?;
    eventually(async || sign_in(web, &both, &BTreeSet::new()).await).await.map_err(|error| format!("after the machine lost its power: {error}"))?;
    let told = shop.restore(&["rows/worker_db"]).refused(ExitCode::DataErr).await?;
    assert!(told.contains("rotate production --apply"), "nobody learns how to end the rotation that a restore waits for: {told}");
    settled(shop.rotate(&["--apply"]), Phase::Complete).await?;
    let current = logins(web).await?;
    sign_in(web, &current, &(&both - &current)).await.map_err(|error| format!("after the next command finished the rotation: {error}"))?;
    let signing_in = passwords(web).await?;
    let unchanged = signing_in.iter().filter(|(role, password)| original.get(*role) == Some(password)).map(|(role, _)| role).collect_vec();
    assert_eq!(unchanged, Vec::<&String>::new(), "roles that keep the password from before the rotation");

    killed_while(&shop, Phase::Retiring, &EVERY_STORE, ends_a_login(web).await?).await?;
    let moved = programs(web, RUNNING).await?;
    let mover = engine_role("web_db", EngineRole::Mover);
    web.query(ADMINISTRATOR, &format!("SELECT format('ALTER ROLE %I NOLOGIN', pg_get_userbyid(member)) FROM pg_auth_members WHERE roleid = '{mover}'::regrole \\gexec\n")).await?;
    let mut resume = shop.elsewhere(&["rotate", "production", "--apply"]);
    resume.env(ASSETS, shop.path("unstaged"));
    settled(resume, Phase::Complete).await.map_err(|error| format!("beside a relay that somebody stopped, from a runner without an engine to install: {error}"))?;
    assert_eq!(programs(web, RUNNING).await?, moved, "a program changes hands once");
    web.interrupt(Outage::PowerLoss).await?.end().await?;
    let (next, former) = (joined(&moved), &first | &current);
    eventually(async || sign_in(web, &next, &former).await).await.map_err(|error| format!("after a restart of every server: {error}"))?;
    sampled(&shop).await?;
    shop.perform(web, HostDuty::Backup)?;
    let archives = shop.archives().await?;
    let archived = archives.iter().flat_map(|Archive { subject, .. }| [subject.service.as_str(), subject.name.as_str()]).collect::<BTreeSet<_>>();
    assert_eq!(&BTreeSet::from(["bucket", "ledger", "web_db"]) - &archived, BTreeSet::new(), "what the next backup on schedule could not read: {archives:?}");
    Ok(())
}

#[tokio::test]
async fn a_rotation_given_up_at_any_step_leaves_every_program_and_duty_the_login_it_had() -> Outcome {
    let (shop, _archives) = every_store("rotation-withdrawn").await?;
    let [web] = &shop.machines;
    let (original, containers) = (Access::read(&shop).await?, web.components().await?);
    killed_while(&shop, Phase::Issuing, &EVERY_STORE, Call::is_upload).await?;
    give_up(&shop, &BTreeSet::new(), &original).await?;
    assert_eq!(web.components().await?, containers, "nobody had taken a new login, so nothing starts again");
    killed_while(&shop, Phase::Moving, &EVERY_STORE, creates_a_component).await?;
    give_up(&shop, &issued(web, CREATED, &joined(&original.programs)).await?, &original).await?;

    settled(shop.rotate(&EVERY_STORE), Phase::Complete).await?;
    let (rotated, monitor) = (Access::read(&shop).await?, settings(&shop, HostDuty::Monitor));
    web.exec(&["mount", "--bind", &monitor, &monitor])?;
    let (exit, open) = reported::<Rotated>(shop.rotate(&EVERY_STORE)).await?;
    web.exec(&["umount", &monitor])?;
    assert_eq!((exit == ExitCode::Ok, open.phase), (false, Phase::Moving), "the former logins stay for a monitor that got no new one: {open}");
    give_up(&shop, &issued(web, RUNNING, &joined(&rotated.programs)).await?, &rotated).await?;

    let (former, held, containers) = (administrator(&shop).await?, programs(web, RUNNING).await?, web.components().await?);
    let finished = settled(shop.rotate(&["instance:rows/runtime", "--apply"]), Phase::Complete).await?;
    let current = administrator(&shop).await?;
    sign_in(web, &(&current | &joined(&held)), &former).await.map_err(|error| format!("after a server was rotated alone: {error}"))?;
    assert_eq!((programs(web, RUNNING).await?, web.components().await?), (held, containers), "no app takes part, and nothing starts again");

    web.query("web_db", "SELECT jobs.send('letters', '1')").await?;
    settles(async || web.query("worker_db", "SELECT count(*) FROM jobs.job").await, "1", "letters that the relay delivers with its new login").await?;
    sampled(&shop).await?;
    shop.perform(web, HostDuty::Backup)?;

    let signing_in = duties(&shop)?;
    let again = settled(shop.rotate(&["--id", &finished.id.to_string(), "--apply"]), Phase::Complete).await?;
    assert_eq!((again.id, administrator(&shop).await?, duties(&shop)?), (finished.id, current, signing_in), "the same rotation again changes nothing");
    Ok(())
}

#[tokio::test]
async fn a_rotated_login_outlives_a_state_that_is_lost_before_or_during_a_rotation_and_repeats_no_release_task() -> Outcome {
    const COUNT: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c 'create table if not exists runs (at timestamptz default now())' -c 'insert into runs default values'"#;
    let shop = Deployment::start("rotation-state").await?;
    let ([web], media) = (&shop.machines, bucket("media"));
    let counting = Process::new().entry(["sh", "-c", COUNT]).run(ProcessRun::release());
    let till = app("web", image(ServiceEngine::Postgres.image().to_string())).resources("db", postgres()).resources("cart", kv()).resources("files", &media);
    let till = till.processes("serve", idle()).processes("migrate", counting);
    let worker = consumer("worker").resources("db", postgres()).resources("files", &media);
    let production = shop.production().instances(servers(&till, &worker));
    shop.deploy(&shop.backend().apps([&till, &worker]).environments(production)).await?;
    let recovered = async || -> Outcome<BTreeSet<Url>> {
        shop.lose_state()?;
        shop.converge().await?;
        let recovered = logins(web).await?;
        sign_in(web, &recovered, &BTreeSet::new()).await.map_err(|error| format!("after the state was lost: {error}"))?;
        Ok(recovered)
    };

    let first = logins(web).await?;
    settled(shop.rotate(&["app:web", "--apply"]), Phase::Complete).await?;
    let held = programs(web, RUNNING).await?;
    let current = joined(&held);
    sign_in(web, &current, &first).await.map_err(|error| format!("beside an app that shares the bucket: {error}"))?;
    shop.converge().await?;
    assert_eq!(programs(web, RUNNING).await?, held, "a new login is no new release");
    assert_eq!(web.query("web_db", "SELECT count(*) FROM runs").await?, "1", "the task of the release ran again for a new login");

    let known = recovered().await?;
    settled(shop.rotate(&["app:web", "--apply"]), Phase::Complete).await?;
    let next = logins(web).await?;
    sign_in(web, &next, &(&first | &(&current | &known))).await.map_err(|error| format!("logins from before and after the loss: {error}"))?;
    web.inside(till.select("serve").address(), COUNT).await.map_err(|error| format!("the app lost its tables with the state: {error}"))?;

    killed_while(&shop, Phase::Retiring, &EVERY_STORE, ends_a_login(web).await?).await?;
    let known = recovered().await?;
    let state = shop.state().await?;
    for server in ["ledger", "rows"].map(|name| literal!(Name, name)) {
        let valid = state.valid_logins(&server)?;
        let roles = valid.roles.iter().map(|login| login.user).chain(valid.clients.iter().map(|client| &*client.principal));
        let twice = roles.duplicates().chain(valid.former_administrator.map(|login| login.user)).collect_vec();
        assert_eq!(twice, Vec::<&str>::new(), "roles of {server} with a second login, which no rotation is left to end");
    }
    settled(shop.rotate(&EVERY_STORE), Phase::Complete).await?;
    sign_in(web, &logins(web).await?, &known).await.map_err(|error| format!("after the first rotation of the recovered state: {error}").into())
}

// --- [WORK_IN_PROGRESS]

#[tokio::test]
async fn a_rotation_waits_for_a_base_backup_that_has_yet_to_sign_in_to_the_next_server() -> Outcome {
    const FIRST_COPY: &str = "^pgbackrest backup --stanza=ledger";
    let (shop, stored) = Deployment::start("rotation-backup").await?.with_archives().await?;
    let ([web], unit) = (&shop.machines, shop.unit(HostDuty::BaseBackup));
    let [till, desk] = ["till", "desk"].map(|name| consumer(name).resources("db", postgres()));
    let servers = [("ledger", &till), ("rows", &desk)].map(|(name, app)| instance(ResourceKind::Postgres, name).serves(app));
    let production = shop.production().instances(servers).backup(continuous(&stored));
    shop.deploy(&shop.backend().apps([&till, &desk]).environments(production)).await?;

    web.exec(&["systemctl", "start", "--no-block", &unit])?;
    eventually(async || Ok(web.exec(&["pkill", "-STOP", "-f", FIRST_COPY]).map(drop)?)).await.map_err(|error| format!("no copy of the first server began: {error}"))?;
    let (exit, plan) = reported::<Plan>(shop.rotate(&["instance:ledger", "instance:rows"])).await?;
    assert_eq!((exit, &plan.pending), (ExitCode::Ok, &BTreeSet::from([PendingWork::Backup("machine:web".parse()?)])), "a plan names what no login ends before: {plan:?}");
    let rotating = waiting(&shop, &["instance:ledger", "instance:rows", "--apply"]).await?;
    web.exec(&["pkill", "-CONT", "-f", FIRST_COPY])?;
    ends(rotating, Phase::Complete).await?;

    let journal = web.exec(&["journalctl", "--no-pager", "--lines=30", "--unit", &unit])?;
    assert_eq!(web.state_of(&unit, "Result")?, "success", "the backup signed in to the second server with the login it had read at its start:\n{journal}");
    let copied = async || -> Outcome<BTreeSet<String>> {
        let backups = shop.backups().await?;
        let servers = backups.servers().filter(|server| server.intervals.iter().any(|interval| interval.is_current));
        Ok(servers.map(|server| server.instance.to_string()).collect())
    };
    settles(copied, BTreeSet::from(["ledger", "rows"].map(str::to_owned)), "servers that can return to any moment since that backup").await
}

#[tokio::test]
async fn a_rotation_ends_at_the_server_that_took_over_while_a_command_still_held_the_former_login() -> Outcome {
    const HELD: &str = r#"psql "$ZIRBANA_DB_URL" -Xqc 'select 1' >/dev/null && printenv ZIRBANA_DB_URL"#;
    let shop = Deployment::on("rotation-failover", ["north", "south", "west"]).await?;
    let [.., west] = &shop.machines;
    shop.write("sql/sale.sql", "CREATE TABLE sale (number bigint PRIMARY KEY);")?;
    let till = app("till", image(ServiceEngine::Postgres.image().to_string())).resources("db", postgres().structure("./sql"));
    let till = till.processes("serve", idle()).processes("export", querying_later());
    let [serve, export] = ["serve", "export"].map(|process| till.select(process));
    let ledger = instance(ResourceKind::Postgres, "ledger").serves(&till).standbys(Standbys::new(2));
    let production = shop.production().networks(shop.office()).instances(ledger).place([&serve, &export].map(|program| place(program).on(west)));
    shop.deploy(&shop.backend().apps(&till).environments(production)).await?;

    let (serve, export) = (serve.address(), export.address());
    let given = async || -> Outcome<BTreeSet<Url>> {
        let mut address = west.inside(&serve, HELD).await?.parse::<Url>()?;
        address.set_host(Some("ledger"))?;
        address.set_port(Some(PORT.get())).map_err(|()| format!("{address} takes no port"))?;
        Ok(BTreeSet::from([address]))
    };
    let overtaken = async |next: &Machine, death: Option<Fault>| -> Outcome<(Running, String, Running)> {
        let since = Timestamp::now();
        let mut exporting = shop.engine(&["workload", "run", &export, "production"]).start()?;
        let command = exporting.until(shop.started(west, &export, since)).await??;
        let (rotating, machine) = (waiting(&shop, &["instance:ledger", "--apply"]).await?, next.handle().address());
        let promoting = || shop.engine(&["database", "promote", "production", "ledger", "--to", &machine, "--apply"]);
        if let Some(death) = death {
            let writer = primaries(&shop).await.into_iter().exactly_one().map_err(|writers| format!("{} servers write", writers.count()))?;
            writer.killed(&mut promoting(), &death.at(0), Call::is_stop).await?;
        }
        let promoted = succeeded(promoting().within(UNATTENDED).await?);
        promoted.map_err(|failure| format!("the promotion of {}: {failure}", next.name()))?;
        let recorded = status(&shop).await?.replication.map(|replication| replication.writer.to_string());
        let writing = primaries(&shop).await.into_iter().map(Machine::name).collect_vec();
        assert_eq!((recorded, writing), (Some(machine), vec![next.name()]), "one server writes, where the team asked for it");
        Ok((exporting, command, rotating))
    };
    let exported = async |exporting: Running, command: String, next: &Machine| -> Outcome {
        finish(west, &command).await.map_err(|error| format!("the command that was under way while {} took over: {error}", next.name()))?;
        exporting.ended(WITHIN).await.map(drop)
    };

    let writing = primaries(&shop).await.into_iter().map(Machine::name).collect_vec();
    let [next, last] = shop.machines.iter().filter(|machine| !writing.contains(&machine.name())).collect_array().ok_or_else(|| format!("{writing:?} write to one database"))?;
    let former = given().await?;
    let (exporting, command, rotating) = overtaken(next, None).await?;
    exported(exporting, command, next).await?;
    ends(rotating, Phase::Complete).await?;
    let current = eventually(&given).await?;
    sign_in(next, &current, &former).await.map_err(|error| format!("at the server that took over: {error}"))?;

    let (exporting, command, rotating) = overtaken(last, Some(Fault::CrashAfter)).await?;
    let issued = eventually(&given).await?;
    drop(rotating);
    settled(shop.rotate(&["--withdraw", "--apply"]), Phase::Withdrawn).await?;
    exported(exporting, command, last).await?;
    assert_eq!(eventually(&given).await?, current, "a withdrawn rotation leaves the app its login");
    sign_in(last, &current, &issued).await.map_err(|error| format!("at the server that took over from it: {error}"))?;
    let runs = ended(&shop, &export).await?;
    let outcomes = runs.iter().map(outcome).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(outcomes, [(0, false, "1"); 2], "each command signs in to the server that took over with the login it had started with");
    Ok(())
}

// --- [PROGRAMS]

#[tokio::test]
async fn a_site_answers_while_its_logins_change_and_its_former_release_returns_with_the_current_ones() -> Outcome {
    let shop = Deployment::start("rotation-site").await?;
    let [web] = &shop.machines;
    for page in ["first", "second"] {
        let site = tenant("web").processes("serve", httpd(page).port(8080));
        shop.deploy(&shop.backend().apps(&site).environments(shop.serving(site.select("serve"), web))).await?;
    }
    let former = logins(web).await?;
    let visit = async || -> Outcome {
        let page = web.served("example.org").await?;
        Ok((page == "second").ok_or_else(|| format!("a visitor got `{page}` while the logins changed"))?)
    };
    undisturbed(visit, settled(shop.rotate(&["app:web", "--apply"]), Phase::Complete)).await?;
    let current = logins(web).await?;
    sign_in(web, &current, &former).await?;

    shop.engine(&["rollback", "production", "--apply"]).text().await?;
    let (page, held) = (web.served("example.org").await?, logins(web).await?);
    assert_eq!((page.as_str(), &held), ("first", &current), "copies of the former release that stopped with a login of their own time");
    sign_in(web, &current, &former).await
}

#[tokio::test]
async fn a_program_stops_for_a_login_only_when_its_plan_names_it_and_the_caller_allows_it() -> Outcome {
    let shop = Deployment::start("rotation-plan").await?;
    let ([web], db, inbox) = (&shop.machines, postgres(), volume("inbox"));
    let app = consumer("web").resources("db", &db);
    let (serve, source) = (app.select("serve"), app.select(&db).url());
    let importer = idle_container("importer").mounts("/inbox", &inbox).env("SOURCE", &source).after(&serve);
    let feed = idle_daemon("feed").user("nobody").env("SOURCE", &source).after(&serve);
    let production = shop.production().volumes(&inbox).containers(&importer).daemons(&feed);
    shop.deploy(&shop.backend().apps(&app).environments(production)).await?;
    let unit = shop.unit("feed");
    let [serve, importer, feed] = [serve.address(), importer.address(), feed.address()].try_map(|address| address.parse::<Address>())?;
    let running = async || -> Outcome<_> { Ok((programs(web, RUNNING).await?, web.components().await?.remove(&importer), web.state_of(&unit, "InvocationID")?)) };
    let given = async || -> Outcome<BTreeSet<Url>> {
        let variables = web.exec(&["cat", &format!("/proc/{}/environ", web.state_of(&unit, "MainPID")?)])?;
        Ok(&logins(web).await? | &credentials(variables.split('\0')))
    };
    let (before, first, keys) = (running().await?, given().await?, web.exec(&["cat", KEYS])?);
    sign_in(web, &first, &BTreeSet::new()).await?;

    let (exit, plan) = reported::<Plan>(shop.rotate(&[])).await?;
    let stopping = BTreeMap::from([(serve, Interruption::Connections), (importer.clone(), Interruption::Service), (feed.clone(), Interruption::Service)]);
    let refused = plan.refusals.keys().collect::<BTreeSet<_>>();
    assert_eq!((exit, &plan.programs, refused), (ExitCode::DataErr, &stopping, BTreeSet::from([&importer, &feed])), "programs that stop only when the caller allows it: {plan:?}");
    expect_refusal(shop.rotate(&["--apply"])).await?;
    expect_refusal(shop.rotate(&["--withdraw"])).await?;
    assert_eq!(running().await?, before, "a refused rotation leaves nothing to give up");

    killed_while(&shop, Phase::Moving, &["--interrupt", "--apply"], creates_a_component).await?;
    assert_ne!(web.exec(&["cat", KEYS])?, keys, "the new SSH key is authorized beside the former one");
    let (exit, plan) = reported::<Plan>(shop.rotate(&["--withdraw"])).await?;
    assert_eq!((exit, plan.phase), (ExitCode::Ok, Phase::Returning), "programs that kept their login have no reason to stop: {plan:?}");
    settled(shop.rotate(&["--withdraw", "--apply"]), Phase::Withdrawn).await?;
    assert_eq!(running().await?, before, "programs that a withdrawn rotation never reached");
    assert_eq!(web.exec(&["cat", KEYS])?, keys, "the SSH key of a withdrawn rotation still opens the machine");

    let finished = settled(shop.rotate(&["--interrupt", "--apply"]), Phase::Complete).await?;
    assert_eq!(finished.unsupported, BTreeMap::new());
    sign_in(web, &given().await?, &first).await.map_err(|error| format!("logins the app, the container and the daemon run with: {error}"))?;
    let [former, current] = [&keys, &web.exec(&["cat", KEYS])?].try_map(|file| PublicKey::from_openssh(file.trim()))?;
    assert_ne!(former.key_data(), current.key_data());
    shop.converge().await
}

#[tokio::test]
async fn a_store_is_rotated_for_one_of_two_logins_and_while_it_is_stopped_and_serves_its_app_again() -> Outcome {
    let shop = Deployment::start("rotation-stopped").await?;
    let ([web], ledger, extra) = (&shop.machines, "instance:ledger", kv());
    let app = consumer("web").resources("cart", kv());
    let both = app.clone().resources("sessions", &extra);
    let sessions = both.select(&extra).address()?;
    let serving = |app: &App| shop.backend().apps(app).environments(shop.production().instances(instance(ResourceKind::Kv, "ledger").serves(app)));
    shop.deploy(&serving(&both)).await?;
    let first = logins(web).await?;
    let finished = settled(shop.rotate(&[&sessions, "--apply"]), Phase::Complete).await?;
    let current = logins(web).await?;
    let (rotated, kept) = (&current - &first, &current & &first);
    assert_eq!((finished.addresses, rotated.len(), kept.len()), (BTreeSet::from([sessions.parse::<Address>()?]), 1, 1), "one login of two");
    shop.deploy(&serving(&app)).await?;
    sign_in(web, &kept, &rotated).await.map_err(|error| format!("a rotated login ends with its resource, and the one beside it stays: {error}"))?;
    expect_refusal(shop.rotate(&[&sessions, "--apply"])).await?;

    web.exec(&["docker", "stop", &web.copy(ledger).await?])?;
    expect_refusal(shop.rotate(&["app:web", "--apply"])).await?;
    shop.converge().await?;
    sign_in(web, &kept, &BTreeSet::new()).await.map_err(|error| format!("after a refused rotation of a store that did not run: {error}"))?;

    shop.deploy(&shop.backend().environments(shop.production())).await?;
    let volume = web.volumes().await?.into_iter().exactly_one().map_err(|volumes| format!("expected the volume of the store, found {volumes:?}"))?;
    let writer = web.exec(&["docker", "run", "--detach", "--volume", &format!("{volume}:/data"), BUSYBOX, "tail", "-f", "/dev/null"])?;
    let attempts = Failpoint::off();
    let interception = web.intercept(&attempts, Call::is_start)?;
    let (exit, open) = reported::<Rotated>(shop.rotate(&[ledger, "--apply"])).await?;
    drop(interception);
    assert_eq!((exit, open.phase), (ExitCode::DataErr, Phase::Issuing), "a store whose volume another program writes to: {open}");
    let beside = web.docker.volume_consumers(&volume).await?;
    assert_eq!((attempts.calls(), beside), (0, vec![(writer.clone(), true)]), "a second writer on the volume of another");
    web.exec(&["docker", "rm", "--force", &writer])?;
    let returned = settled(shop.rotate(&["--withdraw", "--apply"]), Phase::Withdrawn).await?;
    assert_eq!((returned.id, web.components().await?), (open.id, BTreeMap::new()));

    web.killed(&mut shop.rotate(&[ledger, "--apply"]), &Fault::CrashAfter.at(0), Call::is_start).await?;
    let helpers = web.docker.volume_consumers(&volume).await?;
    assert_eq!(helpers.iter().map(|(_, is_running)| *is_running).collect_vec(), [true], "the rotation died beside its own server");
    settled(shop.elsewhere(&["rotate", "production", "--apply"]), Phase::Complete).await?;
    let left = (web.docker.volume_consumers(&volume).await?, web.volumes().await?);
    assert_eq!(left, (Vec::new(), BTreeSet::from([volume])), "nothing runs on the volume, and it stays");

    shop.deploy(&serving(&app)).await?;
    let returning = logins(web).await?;
    assert_eq!(returning.len(), 1, "the app has one login at the store that was rotated without it: {returning:?}");
    sign_in(web, &returning, &kept).await
}

// --- [MACHINES]

#[tokio::test]
async fn keys_of_a_wireguard_network_change_under_an_open_connection_and_stay_while_a_member_is_silent() -> Outcome {
    const SSH: u16 = 22;
    let shop = Deployment::over(Network::public()?, "rotation-mesh", ["web", "data"]).await?;
    let [web, data] = &shop.machines;
    shop.deploy(&shop.backend().environments(shop.production().mesh(mesh()))).await?;
    let keys = || [web, data].try_map(|machine| machine.exec(&["sh", "-c", r#"wg show "$(wg show interfaces)" public-key"#]));
    let members = |addresses: &BTreeSet<Address>| {
        let members = addresses.iter().filter(|address| matches!(address.segments(), [Segment::Machine(_), Segment::Mesh(_)]));
        members.map(|address| address.root().to_string()).collect::<BTreeSet<_>>()
    };
    let ([former, other], [at_web, at_data]) = (keys()?, [web, data].try_map(mesh_address)?);

    let (_, plan) = reported::<Plan>(shop.rotate(&["machine:web"])).await?;
    assert_eq!(members(&plan.addresses), BTreeSet::from([web.handle().address()]), "{plan:?}");
    let tunnel = zirbana_machine::Machine::from(data.connect().await?).forward(SocketAddr::from((at_web, SSH))).await?;
    let (mut session, mut banner) = (BufReader::new(TcpStream::connect(tunnel.address).await?), String::new());
    session.read_line(&mut banner).await?;
    settled(shop.rotate(&["machine:web", "--apply"]), Phase::Complete).await?;
    session.write_all(banner.as_bytes()).await?;
    let answered = timeout(Duration::from_secs(10), session.read(&mut [0; 1])).await;
    assert_eq!(answered.map_err(|elapsed| format!("the connection that was open during the change: {elapsed}"))??, 1, "the server closed the connection that greeted with {banner:?}");
    let [first, unchanged] = keys()?;
    assert_eq!((first != former, &unchanged), (true, &other), "only the machine that was asked for gets a new key");
    shop.converge().await?;
    assert_eq!(keys()?, [first.clone(), unchanged.clone()], "the next apply finds the key it expects");

    let outage = data.interrupt(Outage::PowerLoss).await?;
    let (exit, kept) = reported::<Rotated>(shop.rotate(&["--apply"])).await?;
    let silent = members(&kept.unsupported.keys().cloned().collect());
    assert_eq!((exit, kept.phase, silent), (ExitCode::DataErr, Phase::Complete, BTreeSet::from([web, data].map(|machine| machine.handle().address()))), "{kept}");
    outage.end().await?;
    eventually(async || data.connect().await.map(drop)).await?;
    assert_eq!(keys()?, [first.clone(), unchanged.clone()], "nobody changed a key that a silent member had not heard of");

    settled(shop.rotate(&["--apply"]), Phase::Complete).await?;
    let [next, after] = keys()?;
    assert_eq!([next != first, after != unchanged], [true, true], "every member gets a new key");
    settles(async || Ok([(web, at_data), (data, at_web)].map(|(from, to)| from.reaches(SocketAddr::from((to, SSH))))), [true, true], "both ways over the mesh").await
}

#[tokio::test]
async fn a_rotated_ssh_key_takes_over_each_entry_of_the_former_one_until_no_source_accepts_that() -> Outcome {
    let shop = Deployment::start("rotation-ssh").await?;
    let ([web], socket) = (&shop.machines, shop.path("agent"));
    let mut agent = Command::new("ssh-agent").arg("-D").arg("-a").arg(&socket).stdout(Stdio::piped()).kill_on_drop(true).spawn()?;
    let announced = BufReader::new(agent.stdout.take().ok_or("the agent has no output")?).lines().next_line().await?;
    announced.ok_or("the agent ended before it named its socket")?;
    let key = PrivateKey::from_openssh(shop.credentials.get("ZIRBANA_MACHINE_WEB_KEY").ok_or("the machine has no key")?)?;
    AgentClient::connect_uds(&socket).await?.add_identity(&key, &[]).await?;

    let login = web.exec(&["cat", KEYS])?;
    let authority = format!("cert-authority {login}\n");
    web.place(KEYS, format!("{authority}no-x11-forwarding {login} deployment operator\n")).await?;
    web.place("/etc/ssh/authorized", format!("{login}\n")).await?;
    configure_sshd(web, "AuthorizedKeysFile .ssh/authorized_keys /etc/ssh/authorized").await?;
    adopt(&shop, ssh_agent().socket(socket.display().to_string())).await?;

    let successor = || -> Outcome<String> {
        let file = web.exec(&["cat", KEYS])?;
        let key = file.strip_prefix(&authority).and_then(|entry| entry.strip_prefix("no-x11-forwarding ")?.strip_suffix(" deployment operator"));
        Ok(key.ok_or_else(|| format!("an authority stays, and the login beside it keeps its options and its comment:\n{file}"))?.to_owned())
    };
    let (exit, open) = reported::<Rotated>(shop.rotate(&["machine:web", "--apply"])).await?;
    assert_eq!((exit, open.phase), (ExitCode::DataErr, Phase::Retiring), "the former key still signs in through another file: {open}");
    configure_sshd(web, "AuthorizedKeysFile .ssh/authorized_keys").await?;
    let finished = settled(shop.rotate(&["--apply"]), Phase::Complete).await?;
    assert_eq!(finished.id, open.id, "the open rotation goes on, and no other one begins");
    let first = successor()?;
    drop(agent);
    let mut again = shop.elsewhere(&["rotate", "production", "machine:web", "--apply"]);
    again.env_remove("ZIRBANA_MACHINE_WEB_KEY");
    settled(again, Phase::Complete).await?;
    assert!([login, first, successor()?].iter().all_unique(), "each rotation has a key of its own");
    Ok(())
}

#[tokio::test]
async fn a_key_that_a_machine_does_not_accept_is_given_up_and_its_certificate_still_signs_in() -> Outcome {
    const CERTIFY: &str = "cd /etc/ssh && ssh-keygen -q -t ed25519 -N '' -f authority && cat >operator.pub && ssh-keygen -q -s authority -I operator -n root operator.pub && cat operator-cert.pub";
    const CERTIFICATES: &str = "TrustedUserCAKeys /etc/ssh/authority.pub";
    const FOREIGN: &str = "# nobody signs in here by a key of their own";

    let shop = Deployment::start("rotation-certificate").await?;
    let [web] = &shop.machines;
    let certificate = web.system.exec(&["sh", "-ec", CERTIFY], &web.exec(&["cat", KEYS])?)?;
    web.place(KEYS, format!("{FOREIGN}\n")).await?;
    configure_sshd(web, &format!("{CERTIFICATES}\nAuthorizedKeysFile none")).await?;
    adopt(&shop, ssh_certificate(certificate)).await?;

    let (exit, open) = reported::<Rotated>(shop.rotate(&["machine:web", "--apply"])).await?;
    assert_eq!((exit, open.phase), (ExitCode::NoPerm, Phase::Issuing), "nobody signs in with the new key while the machine takes certificates alone: {open}");
    assert_ne!(web.exec(&["cat", KEYS])?, FOREIGN, "the rotation left no key behind that somebody has to take back");
    settled(shop.rotate(&["--withdraw", "--apply"]), Phase::Withdrawn).await?;
    assert_eq!(web.exec(&["cat", KEYS])?, FOREIGN, "the key that was given up is gone");

    configure_sshd(web, &format!("{CERTIFICATES}\nAuthorizedKeysFile .ssh/authorized_keys")).await?;
    let (exit, rotated) = reported::<Rotated>(shop.rotate(&["machine:web", "--apply"])).await?;
    assert_eq!((exit, rotated.phase), (ExitCode::DataErr, Phase::Complete), "{rotated}");
    assert_eq!(rotated.unsupported.into_keys().collect_vec(), ["machine:web".parse::<Address>()?], "whoever issued the certificate has to end it");
    configure_sshd(web, "AuthorizedKeysFile .ssh/authorized_keys").await?;
    settled(shop.rotate(&["machine:web", "--apply"]), Phase::Complete).await.map_err(|error| format!("the new key signs in without the certificate: {error}"))?;
    Ok(())
}
