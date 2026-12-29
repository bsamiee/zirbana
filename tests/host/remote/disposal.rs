use core::error::Error;
use core::iter;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Output;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use aws_sdk_s3::primitives::ByteStream;
use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType};
use bollard::query_parameters::CreateContainerOptions;
use hyper::Method;
use itertools::Itertools;
use rstest::rstest;
use rustix::process::Signal;
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use zirbana::reference::Address;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_backup::{Archive, Subject};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_docker::containers::id_of;
use zirbana_docker_tests::{Object, Service, docker};
use zirbana_faults::{Broken, Fault, Line, sweep};
use zirbana_object_storage::{Endpoint, ObjectStorage};
use zirbana_placement::catalog::{Generated, REGION, ServiceEngine};
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::{login, sqlstate};
use zirbana_provisioning::graph::DataEffect;
use zirbana_valkey::{ADMINISTRATOR, container::Engine, key_prefix};

use super::saved::Reviewed;
use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::machine::{Machine, app, with};
use crate::support::services::{recorded_port, secret};
use crate::support::stores::archive_store;
use crate::support::{BUSYBOX, interrupt_worker, own, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const DATABASES: &str = "SELECT datname::text FROM pg_database WHERE NOT datistemplate AND datname <> 'postgres' ORDER BY datname";

const ALONE: &str = r#"exec postgres --single -D "$PGDATA" postgres"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Postgres,
    Bucket,
    Rustfs,
    Kv,
}

impl Kind {
    const fn request(self) -> (&'static str, &'static str) {
        match self {
            Self::Postgres => ("postgres", "database"),
            Self::Bucket | Self::Rustfs => ("bucket", "bucket"),
            Self::Kv => ("kv", "kv"),
        }
    }

    fn options(self) -> Value { if matches!(self, Self::Bucket | Self::Rustfs) { json!({ "lock": true }) } else { json!({}) } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Beside {
    Nothing,
    AnotherApp,
    MadeByHand,
    MadeBeforeAKill,
    MadeSinceItStopped,
    Unreadable,
    Replaced,
}

impl Beside {
    const fn is_refused(self) -> bool { matches!(self, Self::Unreadable | Self::Replaced) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn holding(name: &str, resources: &Value) -> Value { app(name, resources, &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } })) }

fn sharing(service: &str, id: &str, apps: &[Value]) -> Value { json!({ "service": service, "id": id, "serves": apps.iter().map(|app| &app["id"]).collect::<Vec<_>>() }) }

fn removal(machine: &Machine, data: &[&str]) -> Command {
    let named = data.iter().flat_map(|address| ["--delete", address]);
    machine.engine(&["destroy", "production", "--apply"].into_iter().chain(named).collect::<Vec<_>>())
}

fn printed(Output { status, stdout, stderr }: &Output) -> String { format!("{status}\n{}{}", String::from_utf8_lossy(stdout), String::from_utf8_lossy(stderr)) }

fn write_key(unit: &str, engine: Engine, (user, password): (&str, &SecretString), namespace: &str) -> io::Result<String> {
    let auth = format!("{}={}", Engine::PASSWORD_VARIABLE, password.expose_secret());
    docker(&["exec", "--env", &auth, unit, &format!("{engine}-cli"), "-e", "--user", user, "SET", &format!("{}entry", key_prefix(namespace)), "1"], "")
}

fn on_its_volume(unit: &str, script: &str, input: &str) -> Result<String, Box<dyn Error>> {
    let (volume, image) = (format!("--volume={unit}:/var/lib/postgresql"), ServiceEngine::Postgres.image().to_string());
    Ok(docker(&["run", "--rm", "--interactive", "--user=postgres", "--entrypoint=sh", &volume, &image, "-ec", script], input)?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [PROTECTION]

#[rstest]
#[case::on_a_server_of_its_own(&[])]
#[case::on_a_server_it_shares(&["blog"])]
#[tokio::test]
async fn a_protected_database_outlasts_its_app_and_a_backup_until_an_apply_lifts_its_protection(#[case] neighbors: &[&str]) -> Result<(), Box<dyn Error>> {
    const DATA: [&str; 1] = ["app:web/database:db"];
    const KEY: AccessKey<'static> = AccessKey { id: "archive", secret: "archive-secret", session_token: None };
    let machine = Machine::start("protected").await?;
    let declare = |web: Option<bool>, environment: &Value| {
        let web = web.map(|protect| holding("web", &json!({ "db": { "postgres": { "protect": protect } } })));
        let apps = web.into_iter().chain(neighbors.iter().map(|name| holding(name, &json!({ "db": { "postgres": {} } })))).collect::<Vec<_>>();
        let servers = neighbors.first().map(|_| sharing("postgres", "instance:rows", &apps)).into_iter().collect::<Vec<_>>();
        machine.define(&json!(apps), &with(json!({ "instances": servers }), environment))
    };
    let deploy = async |web: Option<bool>| -> Result<(), Box<dyn Error>> {
        declare(web, &json!({}))?;
        machine.converge().await
    };
    let rows = async || -> Result<Vec<String>, Box<dyn Error>> { Ok(sqlx::query_scalar("SELECT word FROM kept").fetch_all(&mut machine.postgres("web_db").await?).await?) };

    deploy(Some(false)).await?;
    sqlx::query("CREATE TABLE kept AS SELECT 'kept' AS word").execute(&mut machine.postgres("web_db").await?).await?;
    deploy(Some(true)).await?;

    let endpoint = Service::seaweedfs(KEY.id, KEY.secret)?.url();
    ObjectStorage::compatible(&Endpoint::compatible(&endpoint, "us-east-1"), KEY).s3().create_bucket().bucket("archives").send().await?;
    declare(Some(true), &json!({ "backup": { "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": "us-east-1" } } } }))?;
    succeeded(machine.engine(&["backup", "create", "production"]).envs([("S3_ACCESS_KEY_ID", KEY.id), ("S3_SECRET_ACCESS_KEY", KEY.secret)]).output().await?)?;
    deploy(Some(true)).await?;

    deploy(None).await?;
    let refused = removal(&machine, &DATA).output().await?;
    assert_eq!((refused.status.success(), machine.volumes().await?.len()), (false, 1), "{}", printed(&refused));

    deploy(Some(false)).await?;
    assert_eq!(rows().await?, ["kept"], "the app returns to its rows");
    deploy(None).await?;
    succeeded(removal(&machine, &DATA).output().await?)?;
    let left: Vec<String> = match machine.volumes().await?.len() {
        0 => Vec::new(),
        _ => sqlx::query_scalar(DATABASES).fetch_all(&mut machine.postgres("postgres").await?).await?,
    };
    assert_eq!(left, neighbors.iter().map(|name| format!("{name}_db")).collect::<Vec<_>>(), "it goes, and nothing of a neighbor");
    Ok(())
}

#[tokio::test]
async fn an_app_starts_on_the_next_machine_once_its_data_on_a_lost_one_is_given_up() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("lost").await?;
    let declare = |id: &str| machine.define(&json!([holding("web", &json!({ "db": { "postgres": {} } }))]), &json!({ "machines": [machine.named(id)] }));
    declare("machine:web")?;
    machine.converge().await?;
    for id in machine.docker.project_containers(&machine.project).await?.into_iter().filter_map(|held| held.id) {
        machine.docker.remove(&id).await?;
    }
    for volume in &machine.volumes().await? {
        docker(&["volume", "rm", volume], "")?;
    }

    declare("machine:edge")?;
    succeeded(removal(&machine, &["app:web/database:db"]).output().await?)?;
    machine.converge().await?;
    let state = machine.state().await?;
    let on = [state.hosts.keys().collect::<Vec<_>>(), state.volumes.0.keys().filter_map(|point| point.replica.machine.as_ref()).collect()]
        .map(|names| names.into_iter().map(ToString::to_string).collect::<Vec<_>>());
    assert_eq!((on, machine.volumes().await?.len()), ([vec!["edge".to_owned()], vec!["edge".to_owned()]], 1), "the app has an empty database on the next machine, and the lost one is forgotten");
    Ok(())
}

#[tokio::test]
async fn archives_of_a_protected_database_stay_also_where_an_app_only_reads_it() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("archived").await?;
    let (storage, endpoint, [writer, deletion]) = archive_store("archives", false).await?;
    let declare = |names: &[&str], overrides: &Value| {
        let apps = names.iter().map(|name| holding(name, &json!({ "db": { "postgres": { "protect": true } } }))).collect::<Vec<_>>();
        let backup = json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": "us-east-1" } }, "deletion": { "credential": "ARCHIVE_DELETE" } });
        machine.define(&json!(apps), &json!({ "instances": [sharing("postgres", "instance:rows", &apps)], "backup": backup, "overrides": overrides }))
    };

    declare(&["blog"], &json!([]))?;
    machine.converge().await?;
    sqlx::query("CREATE DATABASE ledger").execute(&mut machine.postgres("postgres").await?).await?;
    declare(&["blog", "web"], &json!([{ "app": "app:web", "resources": { "db": { "existing": "ledger" } } }]))?;
    machine.converge().await?;
    let saved = succeeded(machine.engine(&["backup", "create", "--json", "production"]).envs(writer).output().await?)?.parse::<Value>()?;
    let archives = <[Archive; 2]>::deserialize(saved.get("archives").ok_or("no saved archives")?)?;
    let objects = async || storage.s3().list_objects_v2().bucket("archives").send().await;
    let before = objects().await?;
    assert_eq!(before.contents().len(), archives.len(), "one capture per protected database");
    let mut refused = BTreeMap::new();
    for Archive { subject: Subject { service, name }, id, .. } in archives {
        let removal = machine.engine(&["backup", "remove", "production", &service, &name, &id.to_string(), "--apply"]).envs(deletion).output().await?;
        refused.insert(name, ExitCode::try_from(removal.status));
    }
    assert_eq!(refused, ["blog_db", "ledger"].map(|name| (name.to_owned(), Ok(ExitCode::DataErr))).into());
    assert_eq!(objects().await?.contents(), before.contents(), "both protected archives remain unchanged");
    Ok(())
}

// --- [CONTENT]

#[rstest]
#[case::with_databases(&[
    (Kind::Postgres, Beside::Nothing),
    (Kind::Postgres, Beside::AnotherApp),
    (Kind::Postgres, Beside::MadeByHand),
    (Kind::Postgres, Beside::MadeBeforeAKill),
    (Kind::Postgres, Beside::MadeSinceItStopped),
])]
#[case::with_buckets_and_keys(&[(Kind::Bucket, Beside::Nothing), (Kind::Bucket, Beside::AnotherApp), (Kind::Bucket, Beside::MadeByHand), (Kind::Kv, Beside::Nothing), (Kind::Kv, Beside::MadeByHand)])]
#[case::with_buckets_of_rustfs(&[(Kind::Rustfs, Beside::Nothing), (Kind::Rustfs, Beside::AnotherApp), (Kind::Rustfs, Beside::MadeByHand)])]
#[case::that_cannot_say_what_it_holds(&[(Kind::Postgres, Beside::Unreadable), (Kind::Postgres, Beside::Replaced)])]
#[tokio::test]
async fn what_was_named_goes_and_the_volume_of_a_server_only_with_the_last_of_its_content(#[case] servers: &[(Kind, Beside)]) -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("disposed").await?;
    let (apps, instances): (Vec<_>, Vec<_>) = servers
        .iter()
        .enumerate()
        .map(|(index, &(kind, beside))| {
            let (service, _) = kind.request();
            let users = iter::chain([format!("web{index}")], (beside == Beside::AnotherApp).then(|| format!("blog{index}")));
            let apps = users.map(|name| holding(&name, &json!({ "held": { service: kind.options() } }))).collect::<Vec<_>>();
            let instance = sharing(service, &format!("instance:s{index}"), &apps);
            (apps, instance)
        })
        .unzip();
    let named = servers.iter().enumerate().map(|(index, (kind, _))| format!("app:web{index}/{}:held", kind.request().1)).collect::<Vec<_>>();
    let units = (0..servers.len()).map(|index| machine.project.container_name(format_args!("s{index}"))).collect::<Vec<_>>();

    let selected = servers.iter().any(|(kind, _)| *kind == Kind::Rustfs).then_some("rustfs");
    machine.define(&json!(apps.concat()), &json!({ "instances": instances, "selfHosted": selected.as_slice() }))?;
    machine.converge().await?;
    let services = machine.state().await?.services;
    for (index, (unit, &(kind, beside))) in iter::zip(&units, servers).enumerate() {
        let held = services.instances.get(format!("s{index}").as_str()).ok_or("missing server")?;
        match (kind, beside) {
            (Kind::Bucket | Kind::Rustfs, _) => {
                let endpoint = format!("http://127.0.0.1:{}", held.ports.values().next().ok_or("the store has no recorded port")?);
                let key = AccessKey { id: secret(held, Generated::AccessKeyId)?.expose_secret(), secret: secret(held, Generated::SecretAccessKey)?.expose_secret(), session_token: None };
                let storage = ObjectStorage::compatible(&Endpoint::compatible(&endpoint, REGION), key);
                for bucket in held.shares.keys() {
                    storage.s3().put_object().bucket(bucket).key("locked").body(ByteStream::from_static(b"kept")).send().await?;
                    let stored = storage.s3().head_object().bucket(bucket).key("locked").send().await?;
                    assert!(stored.object_lock_retain_until_date.is_some(), "the lock holds the object: {stored:?}");
                }
                if beside == Beside::MadeByHand {
                    storage.s3().create_bucket().bucket("ledger").send().await?;
                }
            }
            (Kind::Postgres, Beside::MadeByHand | Beside::MadeBeforeAKill) => drop(docker(&["exec", unit, "psql", "-U", "postgres", "-c", "CREATE DATABASE ledger"], "")?),
            (Kind::Kv, Beside::MadeByHand) => assert_eq!(write_key(unit, Engine::Valkey, (ADMINISTRATOR, secret(held, Generated::Password)?), "ledger")?, "OK"),
            _ => (),
        }
    }
    for (unit, _) in iter::zip(&units, servers).filter(|(_, (_, beside))| *beside == Beside::MadeBeforeAKill) {
        docker(&["kill", unit], "")?;
    }
    machine.define(&json!([]), &json!({}))?;
    machine.converge().await?;
    let unnamed = removal(&machine, &[]).output().await?;
    assert_eq!((unnamed.status.success(), machine.volumes().await?), (true, units.iter().cloned().collect()), "nobody named any data: {}", printed(&unnamed));

    for (unit, (_, beside)) in iter::zip(&units, servers) {
        match beside {
            Beside::Nothing | Beside::AnotherApp | Beside::MadeByHand | Beside::MadeBeforeAKill => (),
            Beside::MadeSinceItStopped => drop(on_its_volume(unit, ALONE, "CREATE DATABASE ledger\n")?),
            Beside::Unreadable => drop(on_its_volume(unit, r#"mv "$PGDATA/global/pg_control" "$PGDATA/pg_control""#, "")?),
            Beside::Replaced => ["rm", "create"].into_iter().try_for_each(|change| docker(&["volume", change, unit], "").map(drop))?,
        }
    }
    let observed = async || -> Result<Vec<(Kind, Beside, bool, bool)>, Box<dyn Error>> {
        let (volumes, state) = (machine.volumes().await?, machine.state().await?);
        let held = iter::zip(iter::zip(&units, &named), servers).map(|((unit, share), &(kind, beside))| {
            let is_recorded = state.record(&share.parse()?).is_some_and(|record| record.current.is_some());
            Ok::<_, Box<dyn Error>>((kind, beside, volumes.contains(unit), is_recorded))
        });
        held.collect()
    };

    let shares = named.iter().map(String::as_str).collect::<Vec<_>>();
    let wanted = servers.iter().map(|&(kind, beside)| (kind, beside, beside != Beside::Nothing, beside.is_refused())).collect::<Vec<_>>();
    for attempt in ["first", "repeated"] {
        let output = removal(&machine, &shares).output().await?;
        let is_whole = !servers.iter().any(|(_, beside)| beside.is_refused());
        assert_eq!((output.status.success(), observed().await?), (is_whole, wanted.clone()), "volumes and records after the {attempt} removal: {}", printed(&output));
    }
    for (index, (unit, (kind, beside))) in iter::zip(&units, servers).enumerate() {
        let kept = match (kind, beside) {
            (Kind::Postgres, Beside::AnotherApp) => format!("blog{index}_held"),
            (Kind::Postgres, Beside::MadeByHand | Beside::MadeBeforeAKill | Beside::MadeSinceItStopped) => "ledger".to_owned(),
            _ => continue,
        };
        let listed = on_its_volume(unit, ALONE, &format!("{DATABASES}\n"))?;
        let left = listed.lines().filter_map(|line| Some(line.split_once("datname = \"")?.1.split_once('"')?.0)).collect::<Vec<_>>();
        assert_eq!(left, [kept], "databases beside {beside:?}: {listed}");
    }

    let mut reports = Vec::new();
    for (index, share) in shares.iter().enumerate() {
        reports.push(printed(&removal(&machine, &[share, &format!("instance:s{index}/runtime")]).output().await?));
    }
    let stays = iter::zip(&units, servers).filter(|(_, (_, beside))| matches!(beside, Beside::AnotherApp | Beside::Replaced)).map(|(unit, _)| unit.clone());
    assert_eq!(machine.volumes().await?, stays.collect::<BTreeSet<_>>(), "a server named as a whole goes, unless an app has data on it or the volume is another one: {reports:#?}");
    Ok(())
}

// --- [INTERRUPTION]

#[tokio::test]
async fn a_removal_killed_after_any_deletion_is_finished_by_the_same_command_and_its_app_can_return() -> Result<(), Broken<Box<dyn Error>>> {
    const DATA: [&str; 2] = ["app:web/database:db", "app:web/kv:keys"];
    let web = json!([holding("web", &json!({ "db": { "postgres": {} }, "keys": { "kv": {} } }))]);
    let deploy = async |machine: &Machine, apps: &Value| -> Result<(), Box<dyn Error>> {
        machine.define(apps, &json!({}))?;
        machine.converge().await
    };
    let idle = Mutex::new(Vec::<Machine>::new());
    sweep(Fault::KilledAfter, 3, async |line: &Arc<Line>| {
        let held = idle.lock().pop();
        let machine = match held {
            Some(machine) => machine,
            None => {
                let machine = Machine::start("removal").await?;
                deploy(&machine, &web).await?;
                machine
            }
        };
        let volumes = machine.volumes().await?;
        assert_eq!(volumes.len(), DATA.len(), "each request has a server of its own: {volumes:?}");
        deploy(&machine, &json!([])).await?;

        machine.through(line, |method, _| *method == Method::DELETE)?;
        let interrupted = interrupt_worker(line, &mut removal(&machine, &DATA), Signal::KILL).await?;
        machine.reconnect()?;
        if interrupted {
            succeeded(removal(&machine, &DATA).output().await?)?;
        }
        assert_eq!(machine.volumes().await?, BTreeSet::new(), "removal after {line}, interrupted={interrupted}");

        deploy(&machine, &web).await?;
        assert_eq!(machine.volumes().await?, volumes, "the app has both servers again");
        idle.lock().push(machine);
        Ok(())
    })
    .await
    .map(drop)
}

// --- [REQUESTS]

#[tokio::test]
async fn a_removed_app_gets_its_own_stop_period_to_finish_requests() -> Result<(), Box<dyn Error>> {
    use tokio::time::{Instant, interval, timeout};
    use zirbana_service_manager::supervision::Stop;

    const PERIOD: Duration = Duration::from_secs(1);
    const SERVE: &str = r#"read -r _ path _ && while read -r line && [ ${#line} -gt 1 ]; do :; done
        printf 'HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nbegun'
        [ "$path" != /endless ] || exec tail -f /dev/null"#;
    let machine = Machine::start("requests").await?;
    let keep = json!({ "ready": { "tcp": 8080 }, "stop": { "signal": "KILL", "within": format!("{}s", PERIOD.as_secs()) } });
    let serve = json!({ "entry": ["nc", "-lk", "-p", "8080", "-e", "sh", "-c", SERVE], "port": 8080, "keep": keep });
    machine.define(&json!([app("web", &json!({}), &json!({ "serve": serve }))]), &machine.routed("app:web/process:serve"))?;
    machine.converge().await?;

    let client = reqwest::Client::builder().no_proxy().build()?;
    let visit = |path: &str| client.get(format!("http://{}:8081{path}", machine.private)).header(http::header::HOST, "example.org").send();
    let draining = async {
        let mut endless = visit("/endless").await?;
        assert_eq!(endless.chunk().await?.as_deref(), Some(&b"begun"[..]));
        let routed = async {
            let (mut visits, mut last) = (interval(Duration::from_millis(100)), Instant::now());
            loop {
                visits.tick().await;
                let asked = Instant::now();
                match visit("/").await {
                    Ok(answer) if answer.status().is_success() => last = asked,
                    Ok(_) | Err(_) => break last,
                }
            }
        };
        let ended = async {
            drop(endless.bytes().await);
            Instant::now()
        };
        let mut removing = machine.engine(&["destroy", "production", "--workloads", "--apply"]);
        let (removed, last, ended) = tokio::join!(removing.output(), routed, ended);
        succeeded(removed?)?;
        Ok::<_, Box<dyn Error>>(ended.duration_since(last))
    };
    let waited = timeout(Duration::from_mins(1), draining).await??;
    assert!((PERIOD..<Stop>::GRACE).contains(&waited), "the request went on for {waited:?} after the route, and the app states {PERIOD:?}");
    Ok(())
}

// --- [ADOPTION]

#[tokio::test]
async fn an_app_reads_a_database_made_elsewhere_and_then_takes_it_over_with_its_rows() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("adopted").await?;
    let declare = |names: &[&str], origins: &[(&str, &str)]| {
        let source = json!({ "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } } });
        let apps = names.iter().map(|name| with(holding(name, &json!({ "db": { "postgres": {} } })), &source)).collect::<Vec<_>>();
        let overrides = origins.iter().map(|&(name, origin)| json!({ "app": format!("app:{name}"), "resources": { "db": { origin: "ledger" } } })).collect::<Vec<_>>();
        machine.define(&json!(apps), &json!({ "instances": [sharing("postgres", "instance:rows", &apps)], "overrides": overrides }))
    };
    let asked = |sql: &str| -> io::Result<String> {
        let command = r#"exec psql "$ZIRBANA_DB_URL" -X --quiet --no-align --tuples-only --set=ON_ERROR_STOP=1 --set=VERBOSITY=sqlstate --command "$1""#;
        docker(&["exec", &machine.project.container_name("app.web.serve.1"), "sh", "-c", command, "sh", sql], "")
    };
    let owners = async || -> Result<(String, String), Box<dyn Error>> {
        let owners = "SELECT pg_get_userbyid(datdba)::text, tableowner::text FROM pg_database CROSS JOIN pg_tables WHERE datname = current_database() AND tablename = 'entry'";
        Ok(sqlx::query_as(owners).fetch_one(&mut machine.postgres("ledger").await?).await?)
    };
    let logins = async || -> Result<(Option<String>, bool), Box<dyn Error>> {
        let state = machine.state().await?;
        let server = state.services.instances.values().next().ok_or("no server is recorded")?;
        let former = sqlstate(login(recorded_port(server, PORT)?, "ledger", &SecretString::from("before"), "ledger").await)?;
        let is_open = "SELECT EXISTS (SELECT FROM pg_roles WHERE rolname = 'web_db' AND rolcanlogin)";
        Ok((former, sqlx::query_scalar(is_open).fetch_one(&mut machine.postgres("postgres").await?).await?))
    };
    let warns = async || -> Result<bool, Box<dyn Error>> { Ok(succeeded(machine.engine(&["plan", "production"]).output().await?)?.contains("login `ledger` a new password")) };

    declare(&["blog"], &[])?;
    machine.converge().await?;
    let mut server = machine.postgres("postgres").await?;
    for statement in ["CREATE ROLE ledger LOGIN PASSWORD 'before'", "CREATE DATABASE ledger OWNER ledger"] {
        sqlx::query(statement).execute(&mut server).await?;
    }
    sqlx::raw_sql("CREATE TABLE entry (n int); INSERT INTO entry VALUES (1)").execute(&mut machine.postgres("ledger").await?).await?;

    let entering = async || -> Result<Vec<String>, Box<dyn Error>> {
        let held = "SELECT rolname::text FROM pg_roles WHERE rolname IN ('web_db', 'desk_db') AND has_database_privilege(rolname, 'ledger', 'CONNECT') ORDER BY 1";
        Ok(sqlx::query_scalar(held).fetch_all(&mut machine.postgres("postgres").await?).await?)
    };
    declare(&["blog", "web", "desk"], &[("web", "existing"), ("desk", "existing")])?;
    machine.converge().await?;
    assert_eq!(entering().await?, ["desk_db", "web_db"], "two apps read one database, each with its own login");
    asked("INSERT INTO entry VALUES (2)")?;
    let refused = asked("CREATE TABLE mine (n int)").err().map_or_default(|error| error.to_string());
    assert!(refused.contains("42501"), "`existing` gives the app the rows and nothing to define: {refused}");
    assert_eq!((owners().await?, logins().await?), (("ledger".to_owned(), "postgres".to_owned()), (None, true)), "`existing` leaves the database and its login to their owner");

    declare(&["blog", "web", "desk"], &[("web", "adopt")])?;
    assert!(warns().await?, "the plan says that others lose the login");
    machine.converge().await?;
    assert!(!warns().await?, "the login keeps its password from then on");
    asked("ALTER TABLE entry ADD COLUMN at timestamptz")?;
    assert_eq!((owners().await?, logins().await?), (("ledger".to_owned(), "ledger".to_owned()), (Some("28P01".to_owned()), false)), "the former password and the app's earlier login are closed");
    assert_eq!(entering().await?, [""; 0], "logins that still enter the database their app no longer reads through them");

    declare(&["blog", "web", "desk"], &[])?;
    machine.converge().await?;
    assert_eq!(asked("SELECT array_agg(n ORDER BY n) FROM entry")?, "{1,2}", "the app keeps the database once `adopt` is gone");
    let databases: Vec<String> = sqlx::query_scalar(DATABASES).fetch_all(&mut machine.postgres("postgres").await?).await?;
    assert_eq!(databases, ["blog_db", "desk_db", "ledger"]);
    Ok(())
}

// --- [SILENCE]

#[tokio::test]
async fn a_docker_that_stops_answering_after_the_release_leaves_the_result_of_the_run() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("silent").await?;
    machine.define(&json!([holding("web", &json!({}))]), &json!({}))?;
    let line = Arc::new(Line::new(Fault::KilledBefore, 0));
    machine.through(&line, |method, uri| *method == Method::GET && uri.path().ends_with("/images/json"))?;
    let mut applying = pin!(machine.apply());
    let ended = line.until_killed(&mut applying).await;
    assert!(ended.is_none(), "the run ends before it lists the images no release needs: {ended:?}");

    machine.disconnect()?;
    let report = applying.await?;
    assert_eq!((&report.released, report.failures.is_empty()), (&BTreeSet::from(["web".to_owned()]), false), "{report:?}");
    Ok(())
}

// --- [MACHINES]

#[tokio::test]
async fn a_server_of_the_team_that_left_the_definition_is_emptied_and_keeps_data_until_it_is_named() -> Result<(), Box<dyn Error>> {
    use zirbana_deployment::machines::removal::{DockerCleanup, Uninstall};
    use zirbana_deployment::retirement::Retirement;
    use zirbana_deployment::retirement::report::{Effect, HostCleanup};

    const DATA: &str = "app:web/database:db";
    let machine = Machine::start("departed").await?;
    let prefix = service_prefix(&machine.project);
    let agent = format!("{prefix}agent");
    let peer = format!("{prefix}other.agent");
    let unit = |name: &str| format!("/etc/systemd/system/{name}.service");
    let units = || {
        let services = machine.exec(&["find", "/etc/systemd/system", "-type", "f", "-name", &format!("{prefix}*.service")])?;
        Ok::<_, io::Error>(services.lines().map(str::to_owned).collect::<BTreeSet<_>>())
    };
    let daemon = json!({ "id": "daemon:agent", "command": ["sleep", "infinity"], "keep": { "ready": { "exec": ["true"] } } });
    machine.define(&json!([holding("web", &json!({ "db": { "postgres": {} } }))]), &json!({ "daemons": [daemon] }))?;
    machine.converge().await.map_err(|error| {
        let service = format!("{agent}.service");
        let startup = machine.exec(&["systemctl", "show", "--property=ExecStartPost", &service]).unwrap_or_else(|failure| failure.to_string());
        let journal = machine.exec(&["journalctl", "--no-pager", "-n", "20", "-u", &service]).unwrap_or_else(|failure| failure.to_string());
        format!("{error}\n{startup}\n{journal}")
    })?;
    let stored = machine.volumes().await?;
    machine.exec(&["sh", "-ec", r#"sed '/^EnvironmentFile=/d' "$1" > "$2""#, "sh", &unit(&agent), &unit(&peer)])?;
    machine.exec(&["systemctl", "daemon-reload"])?;

    machine.define(&json!([]), &json!({ "machines": [] }))?;
    machine.converge().await?;
    let running = machine.running().await?;
    let review = succeeded(machine.engine(&["destroy", "production", "--json"]).output().await?)?;
    let plan = zirbana::decoding::read::<Retirement>(review.as_bytes())?;
    let removals = plan.actions.into_iter().filter_map(|(_, effect)| match effect {
        Effect::Host(HostCleanup { engine, .. }) => Some(engine),
        _ => None,
    });
    assert_eq!(removals.exactly_one()?, Uninstall { units: BTreeSet::from([agent.clone()]), paths: BTreeSet::new(), docker: DockerCleanup::Foreign });
    assert_eq!((units()?, machine.running().await?, stored.len()), (BTreeSet::from([unit(&agent), unit(&peer)]), running, 1));

    for (named, left) in [(&[][..], &stored), (&[DATA], &BTreeSet::new())] {
        succeeded(removal(&machine, named).output().await?)?;
        machine.exec(&["systemctl", "restart", &format!("{peer}.service")])?;
        let is_recorded = !machine.state().await?.hosts.is_empty();
        let found = (units()?, machine.running().await?, machine.volumes().await?, is_recorded);
        assert_eq!(found, (BTreeSet::from([unit(&peer)]), BTreeMap::new(), left.clone(), !left.is_empty()), "after {named:?} was named");
    }
    Ok(())
}

// --- [CONTAINERS]

#[rstest]
#[case::stamped(true)]
#[case::unstamped(false)]
#[tokio::test]
async fn a_saved_removal_leaves_a_volume_created_again_under_the_same_name(#[case] stamped: bool) -> Result<(), Box<dyn Error>> {
    use bollard::models::VolumeCreateRequest;
    use zirbana::literal;
    use zirbana_state::Scope;
    use zirbana_state_tests::holder;

    let machine = Machine::start("recreated-volume").await?;
    let writer = "container:writer";
    let container = json!({ "id": writer, "image": ServiceEngine::Seaweedfs.image().to_string(), "command": ["master"] });
    machine.define(&json!([]), &json!({ "containers": [container] }))?;
    machine.converge().await?;
    machine.define(&json!([]), &json!({}))?;
    machine.converge().await?;

    let volume = machine.volumes().await?.into_iter().exactly_one()?;
    let original = machine.docker.volume(&volume).await?.ok_or("the writer left no volume")?;
    let claim = machine.store().open(&literal!(Name, "production"), Scope::everything(), &holder("writer")).await?;
    claim
        .update(|state| {
            let retained = state.volumes.0.values_mut().exactly_one().map_err(|_| "the writer needs one volume")?;
            let created = original.created_at.as_deref().ok_or("Docker omitted the volume creation time")?.parse()?;
            retained.created = stamped.then_some(created);
            Ok::<_, Box<dyn Error>>(())
        })
        .await?;
    claim.release().await?;
    machine.saved(&["destroy", "production", "--delete", writer]).await?;

    machine.docker.remove_observed_volume(&original).await?;
    let mut labels = original.labels;
    labels.insert("generation".into(), unique("replacement"));
    let request = VolumeCreateRequest { name: Some(volume.clone()), labels: Some(labels), ..VolumeCreateRequest::default() };
    let replacement = machine.docker.api().create_volume(request).await?;
    let replay = machine.replayed().await?;
    let after = machine.docker.volume(&volume).await?;
    assert_eq!(after.map(|current| current.labels), Some(replacement.labels), "{replay:?}");
    assert!(!replay.status.success(), "{replay:?}");
    Ok(())
}

#[tokio::test]
async fn a_stopped_container_outside_the_project_blocks_volume_deletion_at_preview() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("shared-volume").await?;
    let files = "volume:files";
    let declaration = json!({ "id": "container:writer", "image": BUSYBOX, "command": ["tail", "-f", "/dev/null"], "mounts": { "/data": files }, "keep": { "stop": { "signal": "KILL" } } });
    machine.define(&json!([]), &json!({ "volumes": [{ "id": files }], "containers": [declaration] }))?;
    machine.converge().await?;
    let writer = machine.docker.container(&machine.project.container_name("writer")).await?.ok_or("the volume writer did not start")?;
    let volume = writer.mounts.into_iter().flatten().filter_map(|mount| mount.name).exactly_one()?;
    machine.define(&json!([]), &json!({}))?;
    machine.converge().await?;
    let retained = machine.state().await?.volumes;
    let preview = ["destroy", "production", "--delete", files];
    machine.saved(&preview).await?;

    let reader = unique("reader");
    own(&machine.docker, &[Object::Named(&reader)])?;
    let mount = Mount { typ: Some(MountType::VOLUME), source: Some(volume.clone()), target: Some("/data".into()), read_only: Some(true), ..Mount::default() };
    let host = HostConfig { mounts: Some(vec![mount]), ..HostConfig::default() };
    let body = ContainerCreateBody { image: writer.image, cmd: Some(vec!["true".into()]), host_config: Some(host), ..ContainerCreateBody::default() };
    let options = CreateContainerOptions { name: Some(reader), ..CreateContainerOptions::default() };
    let id = machine.docker.api().create_container(Some(options), body).await?.id;
    machine.docker.launch(&id).await?;
    machine.docker.wait_exit(&id, None).await?;

    let deletions = Arc::new(Line::intact());
    let target = format!("/volumes/{volume}");
    machine.through(&deletions, move |method, uri| *method == Method::DELETE && uri.path().ends_with(&target))?;
    let replay = machine.replayed().await?;
    let refused = machine.engine(&preview).output().await?;
    let consumers = machine.docker.volume_consumers(&volume).await?;
    let statuses = [replay.status, refused.status].map(ExitCode::try_from);
    let kept = machine.state().await?.volumes;
    machine.docker.remove_stopped(&id).await?;
    assert_eq!((statuses, consumers, deletions.met(), kept), ([ExitCode::DataErr; 2].map(Ok), vec![(id, false)], 0, retained), "{replay:?} {refused:?}");

    succeeded(machine.replayed().await?)?;
    assert_eq!((deletions.met(), machine.volumes().await?, machine.state().await?.volumes.0), (1, BTreeSet::new(), BTreeMap::new()));
    Ok(())
}

#[tokio::test]
async fn what_a_dropped_container_stored_stays_and_each_plan_names_it() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("dropped").await?;
    let store = |name: &&str| json!({ "id": format!("container:{name}"), "image": ServiceEngine::Seaweedfs.image().to_string(), "command": ["master"] });
    let declare = |names: &[&str]| machine.define(&json!([]), &json!({ "containers": names.iter().map(store).collect::<Vec<_>>() }));
    declare(&["first", "second"])?;
    machine.converge().await?;
    let whole = machine.volumes().await?;
    assert_eq!(whole.len(), 2, "each container stores in a volume of its own: {whole:?}");
    let cases = [("first", &["second"][..], ["destroy", "production"].as_slice(), ["destroy", "production", "--apply"].as_slice()), ("second", &[], &["plan", "production"], &["apply", "production"])];
    for (name, left, planning, removing) in cases {
        let unit = machine.project.container_name(name);
        let held = machine.docker.container(&unit).await?.ok_or("the container does not stand")?;
        let volume = held.mounts.into_iter().flatten().find_map(|mount| mount.name).ok_or("the container stores in no volume")?;
        declare(left)?;
        let plan = printed(&machine.engine(planning).output().await?);
        let removed = printed(&machine.engine(removing).output().await?);
        assert_eq!((machine.docker.container(&unit).await?.is_some(), machine.volumes().await?), (false, whole.clone()), "{name} goes and both volumes stay: {removed}");
        let named = plan.lines().find(|line| line.contains(&volume) && line.contains(&format!("container:{name}")));
        assert_eq!(named.map(|line| line.contains("destroy --delete")), Some(false), "{planning:?} names volume {volume} with its owner, and no command that cannot delete it: {plan}");
    }
    declare(&["first"])?;
    machine.converge().await?;
    assert_eq!(machine.volumes().await?, whole, "a container that returns stores where it did");
    Ok(())
}

// --- [CACHES]

#[tokio::test]
async fn a_cache_keeps_its_login_through_a_replacement_and_leaves_nothing_behind() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("cached").await?;
    let shop = holding("shop", &json!({ "hot": { "cache": {} } }));
    let declare = |app: &Value, services: &[&str]| machine.define(&json!([app]), &json!({ "selfHosted": services }));
    declare(&shop, &[])?;
    machine.converge().await?;
    let state = machine.state().await?;
    let (name, held) = state.services.instances.iter().find(|(_, held)| !held.shares.is_empty()).ok_or("no record of the cache")?;
    let (unit, namespace) = (machine.project.container_name(name), held.shares.keys().next().ok_or("the cache has no namespace")?);
    let login = held.login(namespace).ok_or("the cache has no login")?;
    let stored = async || -> Result<_, Box<dyn Error>> {
        let container = machine.docker.container(&unit).await?.ok_or("the cache does not stand")?;
        let volume = container.mounts.iter().flatten().find_map(|mount| mount.name.clone()).ok_or("the cache keeps its logins in no volume")?;
        Ok((container, volume))
    };

    let first = stored().await?;
    machine.docker.restart(id_of(&first.0)?).await?;
    machine.docker.wait_ready_as_recorded(&machine.project, &first.0).await?;
    assert_eq!(write_key(&unit, Engine::Valkey, login, namespace)?, "OK", "a restart keeps the login of the app");
    declare(&shop, &["redis"])?;
    machine.converge().await?;
    let second = stored().await?;
    assert_eq!((id_of(&first.0)? == id_of(&second.0)?, &first.1), (false, &second.1), "another engine takes over the volume with the logins");
    assert_eq!(write_key(&unit, Engine::Redis, login, namespace)?, "OK", "so does a replacement");

    declare(&holding("web", &json!({})), &[])?;
    machine.converge().await?;
    let after = machine.state().await?;
    let volumes = docker(&["volume", "ls", "--quiet", "--filter", &format!("name={}", first.1)], "")?;
    let left = (machine.docker.container(&unit).await?.is_some(), volumes, machine.volumes().await?, after.volumes.0, after.services.instances.into_keys().collect::<Vec<_>>());
    assert_eq!(
        left,
        (false, String::new(), BTreeSet::new(), BTreeMap::new(), Vec::new()),
        "container, its volume, volumes of the project, machines that hold a volume, and records after the app left"
    );
    Ok(())
}

// --- [EXPIRY]

#[tokio::test]
async fn a_plan_says_when_another_policy_deletes_what_a_bucket_or_stream_holds() -> Result<(), Box<dyn Error>> {
    let checkout = Checkout::new(&local_docker().await?, "expiring")?;
    let declare = |media: &Value, events: &Value| checkout.define(&json!({ "apps": [holding("web", &json!({ "media": { "bucket": media }, "events": { "stream": events } }))] }));
    let policies = [
        ("bucket:media", json!({ "expire": "30d" }), true),
        ("bucket:media", json!({ "expire": "7d" }), true),
        ("bucket:media", json!({ "expire": "30d" }), false),
        ("bucket:media", json!({}), false),
        ("bucket:media", json!({ "lock": true }), false),
        ("bucket:media", json!({}), true),
        ("stream:events", json!({ "retention": "3d" }), true),
        ("stream:events", json!({ "retention": "9d" }), false),
        ("stream:events", json!({ "retention": "9d", "size": "2GB" }), true),
        ("stream:events", json!({ "retention": "9d", "size": "1GB" }), true),
        ("stream:events", json!({}), true),
    ];
    let unlimited = json!({});
    declare(&unlimited, &unlimited)?;
    checkout.converge().await?;
    for (resource, policy, deletes) in policies {
        if resource == "bucket:media" { declare(&policy, &unlimited) } else { declare(&unlimited, &policy) }?;
        let review = succeeded(checkout.engine(&["plan", "--json"])?.output().await?)?;
        let address = format!("app:web/{resource}").parse::<Address>()?;
        let effect = zirbana::decoding::read::<Reviewed>(review.as_bytes())?.changes.into_iter().find(|change| change.address == address).map(|change| change.data);
        assert_eq!(effect.map(|data| data == DataEffect::Deleted), Some(deletes), "the policy of {resource} becomes {policy}: {review}");
        checkout.converge().await?;
    }
    Ok(())
}
