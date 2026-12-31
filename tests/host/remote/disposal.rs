use core::array;
use core::assert_matches;
use core::error::Error;
use core::iter;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use bollard::models::VolumeCreateRequest;
use hyper::{Method, Uri};
use itertools::Itertools;
use rstest::rstest;
use rustix::process::Signal;
use secrecy::SecretString;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::reference::Segment;
use zirbana_backup::Subject;
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::retirement::Retirement;
use zirbana_deployment::retirement::report::{Outcome, Reason, Removals, Settlement, Target};
use zirbana_deployment::state::work::Disclosed;
use zirbana_docker_tests::Outage;
use zirbana_faults::Fault;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::{login, sqlstate};
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::holder;

use super::backups::in_an_hour;
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, app, internet};
use crate::support::machines::{Machine, private_url};
use crate::support::stores::{Answer, Archives, Tenant, archive_store_on};
use crate::support::{BUSYBOX, WITHIN, interrupt_worker, succeeded, unique, variant};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct Removed {
    outcomes: Vec<Outcome>,
}

#[derive(Debug, Deserialize)]
struct Saved {
    archives: Vec<Archive>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
struct Archive {
    id: String,
    subject: Subject,
}

// --- [DEFINITIONS] ---------------------------------------------------------------------

fn holding(name: &str, resources: &Value) -> Value { app(name, resources, &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } })) }

fn sharing(service: &str, id: &str, apps: &[&str]) -> Value { json!({ "service": service, "id": id, "serves": apps.iter().map(|app| format!("app:{app}")).collect::<Vec<_>>() }) }

fn archiving(endpoint: &str) -> Value { json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": "us-east-1" } }, "deletion": { "credential": "ARCHIVE_DELETE" } }) }

// --- [OPERATIONS] ----------------------------------------------------------------------

fn removal<const MACHINES: usize>(shop: &Deployment<MACHINES>, data: &[&str]) -> Command {
    let named = data.iter().flat_map(|address| ["--delete", address]);
    shop.engine(&["destroy", "production", "--apply", "--json"].into_iter().chain(named).collect::<Vec<_>>())
}

async fn review<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Result<Retirement<Disclosed>, Box<dyn Error>> {
    let output = timeout(WITHIN, shop.engine(&["destroy", "production", "--json"]).output()).await??;
    Ok(read(succeeded(output)?.as_bytes())?)
}

async fn mounted(machine: &Machine) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    const VOLUMES: &str = r#"{{range .Mounts}}{{if eq .Type "volume"}}{{.Name}}{{end}}{{end}}"#;
    let running = machine.components().await?.into_iter().map(|(address, id)| Ok::<_, io::Error>((address.to_string(), machine.exec(&["docker", "inspect", "--format", VOLUMES, &id])?)));
    Ok(running.filter_ok(|(_, volume)| !volume.is_empty()).collect::<io::Result<_>>()?)
}

async fn container(machine: &Machine, owner: &str) -> Result<String, Box<dyn Error>> {
    let running = machine.components().await?.into_iter().find(|(address, _)| address.root().to_string() == owner);
    Ok(running.ok_or_else(|| format!("{owner} does not run"))?.1)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CONTENT]

#[rstest]
#[case::on_seaweedfs_and_valkey(&[])]
#[case::on_rustfs_and_redis(&["rustfs", "redis"])]
#[tokio::test]
async fn what_was_named_goes_and_a_server_stays_with_what_others_have_on_it(#[case] selected: &[&str]) -> Result<(), Box<dyn Error>> {
    const KINDS: [&str; 3] = ["postgres", "kv", "bucket"];
    const ALONE: (&str, &[&str]) = ("alone", &["web"]);
    const BESIDE_OTHERS: [(&str, &[&str]); 2] = [("shared", &["shop", "blog"]), ("foreign", &["desk"])];
    let shop = Deployment::start("disposed").await?;
    let [web] = &shop.machines;
    let declare = |groups: &[(&str, &[&str])]| {
        let apps = groups.iter().flat_map(|(_, names)| *names).map(|name| holding(name, &Tenant::resources(&json!({ "lock": true }))));
        let instances = groups.iter().flat_map(|(id, names)| KINDS.map(|service| sharing(service, &format!("instance:{id}-{service}"), names)));
        shop.define(&json!(apps.collect::<Vec<_>>()), &json!({ "instances": instances.collect::<Vec<_>>(), "selfHosted": selected }))
    };
    let administrator = async |neighbor: &str, name: &str| -> Result<Tenant, Box<dyn Error>> { Tenant::administrator(&web.docker, &shop.state().await?, neighbor, name).await?.through(web).await };

    declare(&[&[ALONE][..], &BESIDE_OTHERS].concat())?;
    shop.converge().await?;
    let desk = administrator("desk", "desk").await?;
    sqlx::query("CREATE DATABASE ledger_db").execute(&mut desk.session(None).await?).await?;
    desk.files.storage().s3().create_bucket().bucket("ledger-files").send().await?;
    for (neighbor, name) in [("web", "web"), ("shop", "shop"), ("shop", "blog"), ("desk", "desk"), ("desk", "ledger")] {
        administrator(neighbor, name).await?.write(name).await?;
    }
    let locked = desk.files.storage().s3().head_object().bucket(desk.files.name()).key("kept").send().await?;
    assert!(locked.object_lock_retain_until_date.is_some(), "the lock holds what the app stored: {locked:?}");
    let volumes = mounted(web).await?.into_iter().filter(|(address, _)| KINDS.iter().any(|service| address.ends_with(&format!("-{service}")))).collect::<BTreeMap<_, _>>();
    assert_eq!(volumes.len(), 9, "each server stores in a volume of its own: {volumes:?}");
    let whole = volumes.values().cloned().collect::<BTreeSet<_>>();
    let left = volumes.into_iter().filter(|(address, _)| !address.contains(":alone-")).map(|(_, volume)| volume).collect::<BTreeSet<_>>();
    web.exec(&["docker", "kill", &container(web, "instance:foreign-postgres").await?])?;

    declare(&[])?;
    shop.converge().await?;
    succeeded(removal(&shop, &[]).output().await?)?;
    assert_eq!(web.volumes().await?, whole, "nobody named any data");

    let named = ["web", "shop", "desk"].iter().flat_map(|app| ["database:db", "kv:cart", "bucket:files"].map(|data| format!("app:{app}/{data}"))).collect::<Vec<_>>();
    for attempt in ["first", "repeated"] {
        succeeded(removal(&shop, &named.iter().map(String::as_str).collect::<Vec<_>>()).output().await?)?;
        assert_eq!(web.volumes().await?, left, "after the {attempt} removal");
    }
    let refused = removal(&shop, &["instance:shared-postgres/runtime"]).output().await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "a server cannot go as a whole while an app has data on it: {refused:?}");
    assert_eq!(web.volumes().await?, left, "after the refusal");

    declare(&BESIDE_OTHERS)?;
    shop.converge().await?;
    for (neighbor, name, is_left) in [("shop", "shop", false), ("shop", "blog", true), ("desk", "desk", false), ("desk", "ledger", true)] {
        let found = administrator(neighbor, name).await?.read().await?;
        let expected = if is_left { Answer::Holds(name.to_owned()) } else { Answer::Nothing };
        assert_eq!(found, array::repeat(expected), "database, keys and bucket of {name}");
    }
    Ok(())
}

#[tokio::test]
async fn a_server_that_cannot_say_what_it_holds_stays_until_it_is_named_as_a_whole() -> Result<(), Box<dyn Error>> {
    const DATA: [&str; 2] = ["app:web/database:db", "app:web/kv:cart"];
    const DAMAGE: &str = r#"find "$(docker volume inspect --format '{{.Mountpoint}}' "$1")" -name pg_control -delete -print"#;
    let shop = Deployment::start("unreadable").await?;
    let [web] = &shop.machines;
    let servers = [sharing("postgres", "instance:rows", &["web"]), sharing("kv", "instance:keys", &["web"])];
    shop.define(&json!([holding("web", &json!({ "db": { "postgres": {} }, "cart": { "kv": {} } }))]), &json!({ "instances": servers }))?;
    shop.converge().await?;
    let volumes = mounted(web).await?;
    let [rows, keys] = ["instance:rows", "instance:keys"].try_map(|server| volumes.get(server).ok_or_else(|| format!("{server} stores in no volume: {volumes:?}")))?;
    shop.define(&json!([]), &json!({}))?;
    shop.converge().await?;

    let damaged = web.exec(&["sh", "-ec", DAMAGE, "sh", rows])?;
    assert!(!damaged.is_empty(), "the server on {rows} loses its control file");
    for change in ["rm", "create"] {
        web.exec(&["docker", "volume", change, keys])?;
    }
    let refused = removal(&shop, &DATA).output().await?;
    let Removed { outcomes } = variant(&refused.stdout).map_err(|error| format!("{error}: {refused:?}"))?;
    let unread = outcomes.iter().filter(|outcome| matches!(outcome.settlement, Settlement::Unavailable(_))).map(|outcome| outcome.target.to_string()).collect::<BTreeSet<_>>();
    assert_eq!((unread, web.volumes().await?), (DATA.map(str::to_owned).into(), [rows, keys].map(Clone::clone).into()), "neither the damaged volume nor the one somebody made since: {outcomes:?}");

    let whole = [&DATA[..], &["instance:rows/runtime", "instance:keys/runtime"]].concat();
    let removed = removal(&shop, &whole).output().await?;
    assert_eq!(ExitCode::try_from(removed.status), Ok(ExitCode::DataErr), "a removal refuses a volume that somebody made since: {removed:?}");
    assert_eq!(web.volumes().await?, BTreeSet::from([keys.clone()]), "a damaged server goes as a whole, and a volume of somebody else never does: {removed:?}");
    Ok(())
}

#[tokio::test]
async fn a_database_protected_later_and_its_archives_outlast_the_app_until_an_apply_lifts_the_protection() -> Result<(), Box<dyn Error>> {
    const DATA: [&str; 1] = ["app:web/database:db"];
    const DATABASES: &str = "SELECT datname::text FROM pg_database WHERE NOT datistemplate AND datname <> 'postgres' ORDER BY datname";
    let shop = Deployment::start("protected").await?;
    let [web] = &shop.machines;
    let Archives { endpoint, writer, deletion, joined: _joined, .. } = archive_store_on(&shop.network, "archives").await?;
    let deploy = async |protect: Option<bool>| -> Result<(), Box<dyn Error>> {
        let database = |name: &str, options: Value| holding(name, &json!({ "db": { "postgres": options } }));
        let (names, apps): (Vec<_>, Vec<_>) = iter::once(("blog", database("blog", json!({})))).chain(protect.map(|protect| ("web", database("web", json!({ "protect": protect }))))).unzip();
        shop.define(&json!(apps), &json!({ "instances": [sharing("postgres", "instance:rows", &names)], "backup": archiving(&endpoint) }))?;
        shop.converge().await
    };
    let words = async |database: &str| -> Result<Vec<String>, Box<dyn Error>> { Ok(sqlx::query_scalar("SELECT word FROM kept").fetch_all(&mut shop.postgres(web, database).await?).await?) };

    deploy(Some(false)).await?;
    for (database, table) in [("web_db", "CREATE TABLE kept AS SELECT 'web' AS word"), ("blog_db", "CREATE TABLE kept AS SELECT 'blog' AS word")] {
        sqlx::query(table).execute(&mut shop.postgres(web, database).await?).await?;
    }
    deploy(Some(true)).await?;
    let archives = async |arguments: &[&str]| -> Result<Vec<Archive>, Box<dyn Error>> {
        let answer = succeeded(shop.engine(&[&["backup"][..], arguments, &["--json"]].concat()).envs(writer).output().await?)?;
        Ok(read::<Saved>(answer.as_bytes())?.archives)
    };
    let saved = archives(&["create", "production", "rows/web_db"]).await?;
    let [Archive { id, subject: Subject { service, name } }] = saved.as_slice() else { return Err(format!("one database has one archive: {saved:?}").into()) };
    deploy(None).await?;
    let volumes = web.volumes().await?;
    let removals = [removal(&shop, &DATA), shop.engine(&["backup", "remove", "production", &format!("{service}/{name}"), id, "--apply"])];
    for mut refused in removals {
        let output = refused.envs(deletion).output().await?;
        assert_eq!(ExitCode::try_from(output.status), Ok(ExitCode::DataErr), "{output:?}");
    }
    assert_eq!((web.volumes().await?, archives(&["list", "production"]).await?), (volumes.clone(), saved), "a refusal that deletes nothing");

    deploy(Some(false)).await?;
    assert_eq!(words("web_db").await?, ["web"], "the app returns to its rows");
    deploy(None).await?;
    succeeded(removal(&shop, &DATA).output().await?)?;
    let databases: Vec<String> = sqlx::query_scalar(DATABASES).fetch_all(&mut shop.postgres(web, "postgres").await?).await?;
    assert_eq!((databases, words("blog_db").await?), (vec!["blog_db".to_owned()], vec!["blog".to_owned()]), "nothing keeps it any longer, and its neighbor stays");
    assert_eq!(web.volumes().await?, volumes, "the server they shared keeps its volume");
    Ok(())
}

// --- [INTERRUPTION]

#[tokio::test]
async fn a_removal_killed_beside_a_running_server_and_after_each_volume_is_finished_by_the_same_command() -> Result<(), Box<dyn Error>> {
    const DATA: [&str; 2] = ["app:web/database:db", "app:web/kv:cart"];
    let shop = Deployment::start("removal").await?;
    let [machine] = &shop.machines;
    let deploy = async |apps: &Value| -> Result<(), Box<dyn Error>> {
        shop.define(apps, &json!({}))?;
        shop.converge().await
    };
    let web = json!([holding("web", &json!({ "db": { "postgres": {} }, "cart": { "kv": {} } }))]);
    deploy(&web).await?;
    let volumes = machine.volumes().await?;
    assert_eq!(volumes.len(), DATA.len(), "each request has a server of its own: {volumes:?}");
    deploy(&json!([])).await?;

    let killed = async |fault: Fault, is_effect: fn(&Method, &Uri) -> bool| -> Result<usize, Box<dyn Error>> {
        let point = fault.at(0);
        let _calls = machine.intercept(&point, is_effect)?;
        let is_killed = interrupt_worker(&point, &mut removal(&shop, &DATA), Signal::KILL).await?;
        is_killed.ok_or_else(|| format!("the removal ended before {point}"))?;
        Ok(machine.volumes().await?.len())
    };
    let is_stop = |method: &Method, uri: &Uri| *method == Method::POST && uri.path().ends_with("/stop");
    let is_volume = |method: &Method, uri: &Uri| *method == Method::DELETE && uri.path().contains("/volumes/");
    let left = [killed(Fault::CrashBefore, is_stop).await?, killed(Fault::CrashAfter, is_volume).await?, killed(Fault::CrashAfter, is_volume).await?];
    assert_eq!(left, [2, 1, 0], "volumes once it died while a server says what it holds, and after each deletion nobody recorded");
    succeeded(removal(&shop, &DATA).output().await?)?;
    assert_eq!((machine.volumes().await?, machine.components().await?), (BTreeSet::new(), BTreeMap::new()), "after the last run");

    deploy(&web).await?;
    assert_eq!(machine.volumes().await?.len(), DATA.len(), "the app has both servers again");
    Ok(())
}

// --- [REQUESTS]

#[rstest]
#[case::with_all_workloads(&["destroy", "production", "--workloads", "--apply"], true)]
#[case::from_the_definition(&["apply", "production"], false)]
#[tokio::test]
async fn requests_to_an_app_that_leaves_go_on_for_its_drain_and_no_longer(#[case] command: &[&str], #[case] is_declared: bool) -> Result<(), Box<dyn Error>> {
    const ANSWER: &str = r#"read -r _ path _ && while read -r line && [ ${#line} -gt 1 ]; do :; done
        printf 'HTTP/1.1 200 OK\r\nConnection: close\r\n\r\nbegun '
        [ "$path" != /slow ] || until [ -e /tmp/finish ]; do sleep 0.05; done
        [ "$path" != /endless ] || sleep infinity
        printf done"#;
    const PAST_THE_GRACE_OF_A_PROXY: Duration = Duration::from_secs(12);
    const DRAIN: Duration = Duration::from_secs(15);
    let shop = Deployment::start("requests").await?;
    let [web] = &shop.machines;
    let keep = json!({ "ready": { "tcp": 8080 }, "drain": format!("{}s", DRAIN.as_secs()), "stop": { "signal": "KILL", "within": "1m" } });
    let serve = json!({ "entry": ["nc", "-lk", "-p", "8080", "-e", "sh", "-c", ANSWER], "port": 8080, "keep": keep });
    shop.define(&json!([app("web", &json!({}), &json!({ "serve": serve }))]), &shop.routed("app:web/process:serve"))?;
    shop.converge().await?;
    let copies = web.components().await?.into_iter().filter(|(address, _)| matches!(address.root(), Segment::App(_))).map(|(_, id)| id).collect::<Vec<_>>();

    let client = web.browser("example.org").build()?;
    let ask = async |path: &str| client.get(private_url("example.org", path)).send().await;
    let (mut slow, mut endless) = (ask("/slow").await?, ask("/endless").await?);
    let begun = slow.chunk().await?.ok_or("the answer ended before it began")?;
    endless.chunk().await?.ok_or("the endless answer ended before it began")?;
    if !is_declared {
        shop.define(&json!([]), &json!({}))?;
    }
    let closed = async {
        while web.served("example.org").await.is_ok() {
            sleep(Duration::from_millis(50)).await;
        }
    };
    let mut command = shop.engine(command);
    let mut removing = pin!(command.envs(internet()).output());
    let early = tokio::select! {
        biased;
        () = closed => None,
        output = &mut removing => Some(output?),
    };
    assert_matches!(early, None, "the removal ended although the route still answered");

    let since = Instant::now();
    let finishing = async {
        sleep(PAST_THE_GRACE_OF_A_PROXY).await;
        copies.iter().filter(|copy| web.exec(&["docker", "exec", copy, "touch", "/tmp/finish"]).is_ok()).count()
    };
    let cutting = async { (endless.bytes().await, since.elapsed()) };
    let (removed, told, rest, (cut, after)) = timeout(WITHIN, async { tokio::join!(removing, finishing, slow.bytes(), cutting) }).await?;
    assert_eq!([begun, rest?].concat(), b"begun done", "{told} of {} copies still ran {PAST_THE_GRACE_OF_A_PROXY:?} after the route was closed", copies.len());
    assert!(after < 2 * DRAIN, "a request without an end goes on for {after:?}, where the app states {DRAIN:?}: {cut:?}");
    succeeded(removed?)?;
    assert_eq!(web.components().await?, BTreeMap::new());
    Ok(())
}

// --- [ADOPTION]

#[tokio::test]
async fn an_app_reads_a_database_made_elsewhere_and_then_takes_it_over_with_its_rows() -> Result<(), Box<dyn Error>> {
    const DATABASES: &str = "SELECT datname::text FROM pg_database WHERE NOT datistemplate AND datname <> 'postgres' ORDER BY datname";
    const OWNERS: &str = "SELECT pg_get_userbyid(datdba)::text, tableowner::text FROM pg_database CROSS JOIN pg_tables WHERE datname = current_database() AND tablename = 'entry'";
    const QUERY: &str = r#"exec psql "$ZIRBANA_DB_URL" -X --quiet --no-align --tuples-only --set=ON_ERROR_STOP=1 --set=VERBOSITY=sqlstate --command "$1""#;
    let shop = Deployment::start("adopted").await?;
    let [machine] = &shop.machines;
    let Archives { endpoint, writer, joined: _joined, .. } = archive_store_on(&shop.network, "archives").await?;
    let declare = |names: &[&str], origin: Option<&str>| {
        let source = json!({ "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } } });
        let apps = names.iter().map(|name| with(holding(name, &json!({ "db": { "postgres": {} } })), &source)).collect::<Vec<_>>();
        let overrides = origin.map(|origin| json!({ "app": "app:web", "resources": { "db": { origin: "ledger" } } }));
        shop.define(&json!(apps), &json!({ "instances": [sharing("postgres", "instance:rows", names)], "overrides": overrides.as_slice(), "backup": archiving(&endpoint) }))
    };
    let asked = async |sql: &str| -> Result<String, Box<dyn Error>> {
        let web = container(machine, "app:web").await?;
        Ok(machine.exec(&["docker", "exec", &web, "sh", "-c", QUERY, "sh", sql])?)
    };
    let owners = async || -> Result<(String, String), Box<dyn Error>> { Ok(sqlx::query_as(OWNERS).fetch_one(&mut shop.postgres(machine, "ledger").await?).await?) };
    let logins = async || -> Result<(Option<String>, bool), Box<dyn Error>> {
        let published = machine.exec(&["docker", "port", &container(machine, "instance:rows").await?, &format!("{PORT}/tcp")])?;
        let (_, port) = published.rsplit_once(':').ok_or("the server publishes no port")?;
        let former = sqlstate(login(machine.forward(port.parse()?).await?, "ledger", &SecretString::from("before"), "ledger").await)?;
        let is_open = "SELECT EXISTS (SELECT FROM pg_roles WHERE rolname = 'web_db' AND rolcanlogin)";
        Ok((former, sqlx::query_scalar(is_open).fetch_one(&mut shop.postgres(machine, "postgres").await?).await?))
    };

    declare(&["blog"], None)?;
    shop.converge().await?;
    let mut server = shop.postgres(machine, "postgres").await?;
    for statement in ["CREATE ROLE ledger LOGIN PASSWORD 'before'", "CREATE DATABASE ledger OWNER ledger"] {
        sqlx::query(statement).execute(&mut server).await?;
    }
    sqlx::raw_sql("CREATE TABLE entry (n int); INSERT INTO entry VALUES (1)").execute(&mut shop.postgres(machine, "ledger").await?).await?;

    declare(&["blog", "web"], Some("existing"))?;
    shop.converge().await?;
    asked("INSERT INTO entry VALUES (2)").await?;
    let refused = asked("CREATE TABLE mine (n int)").await.err().map_or_default(|error| error.to_string());
    assert!(refused.contains("42501"), "`existing` gives the app the rows and nothing to define: {refused}");
    assert_eq!((owners().await?, logins().await?), (("ledger".to_owned(), "postgres".to_owned()), (None, true)), "`existing` leaves the database and its login to their owner");
    let saved = succeeded(shop.engine(&["backup", "create", "--json", "production"]).envs(writer).output().await?)?;
    let archived = read::<Saved>(saved.as_bytes())?.archives.into_iter().map(|archive| archive.subject.name).collect::<BTreeSet<_>>();
    assert_eq!(archived, ["blog_db", "ledger"].map(str::to_owned).into(), "a backup holds also the database that an app only reads");

    declare(&["blog", "web"], Some("adopt"))?;
    let review = shop.plan().await?;
    let warned = review.pointer("/changes").and_then(Value::as_array).into_iter().flatten().filter(|change| change.pointer("/reason/adopted").is_some());
    assert_eq!(warned.filter_map(|change| change.get("address")).collect::<Vec<_>>(), ["app:web/database:db"], "the plan says whose login gets another password");
    shop.converge().await?;
    asked("ALTER TABLE entry ADD COLUMN at timestamptz").await?;
    assert_eq!((owners().await?, logins().await?), (("ledger".to_owned(), "ledger".to_owned()), (Some("28P01".to_owned()), false)), "the former password and the app's earlier login are closed");

    declare(&["blog", "web"], None)?;
    shop.converge().await?;
    assert_eq!(asked("SELECT array_agg(n ORDER BY n) FROM entry").await?, "{1,2}", "the app keeps the database once `adopt` is gone");
    let databases: Vec<String> = sqlx::query_scalar(DATABASES).fetch_all(&mut shop.postgres(machine, "postgres").await?).await?;
    assert_eq!(databases, ["blog_db", "ledger"]);
    Ok(())
}

#[tokio::test]
async fn an_app_whose_data_another_one_takes_over_reads_and_writes_until_its_own_next_release() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("handed-over").await?;
    let [web] = &shop.machines;
    let servers = [("postgres", "rows"), ("kv", "keys"), ("bucket", "files")].map(|(service, name)| sharing(service, &format!("instance:{name}"), &["shop", "api"]));
    let declare = |[former, next]: [&Value; 2]| shop.define(&json!([holding("shop", former), holding("api", next)]), &json!({ "instances": servers }));
    let held = |mark: &str| [(); 3].map(|()| Answer::Holds(mark.to_owned()));
    declare([&Tenant::resources(&json!({})), &json!({})])?;
    shop.converge().await?;
    let former = Tenant::recorded(&shop.state().await?, "shop")?.through(web).await?;
    former.write("first").await?;
    let copy = container(web, "app:shop").await?;

    let taken = json!({
        "db": { "postgres": { "aliases": ["app:shop/database:db"] } },
        "cart": { "kv": { "aliases": ["app:shop/kv:cart"] } },
        "files": { "bucket": { "aliases": ["app:shop/bucket:files"] } },
    });
    declare([&json!({}), &taken])?;
    succeeded(timeout(WITHIN, shop.engine(&["apply", "production", "app:api"]).envs(internet()).output()).await??)?;
    let api = Tenant::recorded(&shop.state().await?, "shop")?.through(web).await?;
    assert_eq!((api.read().await?, former.read().await?, container(web, "app:shop").await?), (held("first"), held("first"), copy), "the release of `api` leaves the running `shop` its logins");
    former.write("second").await?;
    assert_eq!(api.read().await?, held("second"), "both write to the same data");

    shop.converge().await?;
    assert_eq!((api.read().await?, former.read().await?), (held("second"), [(); 3].map(|()| Answer::Refused)), "no release holds the logins of `shop` any more");
    Ok(())
}

// --- [SILENCE]

#[tokio::test]
async fn a_docker_that_stops_answering_after_the_release_leaves_the_result_of_the_run() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("silent").await?;
    let [web] = &shop.machines;
    let define = |entry: &str| shop.define(&json!([app("web", &json!({}), &json!({ "serve": { "entry": ["sleep", entry], "keep": { "stop": { "signal": "KILL" } } } }))]), &json!({}));
    define("infinity")?;
    shop.converge().await?;

    define("1d")?;
    let point = Fault::CrashBefore.at(0);
    let _listing = web.intercept(&point, |method, uri| *method == Method::GET && uri.path().ends_with("/images/json"))?;
    let mut applying = pin!(shop.apply());
    let ended = point.run(&mut applying).await;
    assert!(ended.is_none(), "the run ends before it lists the images no release needs: {ended:?}");

    let _silent = web.without_docker()?;
    let report = applying.await?;
    assert_eq!((&report.released, report.failures.is_empty()), (&BTreeSet::from(["web".to_owned()]), false), "{report:?}");
    Ok(())
}

// --- [MACHINES]

#[tokio::test]
async fn a_server_of_the_team_that_left_the_definition_is_emptied_and_keeps_data_until_it_is_named() -> Result<(), Box<dyn Error>> {
    const DATA: &str = "app:web/database:db";
    const COPY: &str = r#"sed '/^EnvironmentFile=/d' "$1" > "$2" && systemctl daemon-reload"#;
    let shop = Deployment::start("departed").await?;
    let [web] = &shop.machines;
    let prefix = service_prefix(&shop.project);
    let [ours, theirs] = ["agent", "other.agent"].map(|name| format!("/etc/systemd/system/{prefix}{name}.service"));
    let units = || -> io::Result<BTreeSet<String>> {
        let found = web.exec(&["find", "/etc/systemd/system", "-type", "f", "-name", &format!("{prefix}*.service")])?;
        Ok(found.lines().map(str::to_owned).collect())
    };
    let agent = json!({ "id": "daemon:agent", "command": ["sleep", "infinity"], "keep": { "ready": { "exec": ["true"] } } });
    shop.define(&json!([holding("web", &json!({ "db": { "postgres": {} } }))]), &json!({ "daemons": [agent] }))?;
    shop.converge().await?;
    web.exec(&["sh", "-ec", COPY, "sh", &ours, &theirs])?;
    let (running, volumes) = (web.components().await?, web.volumes().await?);

    shop.define(&json!([]), &json!({ "machines": [] }))?;
    shop.converge().await?;
    assert_eq!((units()?, web.components().await?), (BTreeSet::from([ours, theirs.clone()]), running), "an apply leaves the server as it is");

    for (named, left) in [(&[][..], &volumes), (&[DATA], &BTreeSet::new())] {
        succeeded(removal(&shop, named).output().await?)?;
        web.exec(&["systemctl", "restart", &format!("{prefix}other.agent.service")])?;
        assert_eq!((units()?, web.components().await?), (BTreeSet::from([theirs.clone()]), BTreeMap::new()), "only what somebody else installed runs on, once {named:?} was named");
        assert_eq!(web.volumes().await?, *left, "data goes once it is named: {named:?}");
    }
    let Retirement { removals, outcomes, .. } = review(&shop).await?;
    assert_eq!((removals, outcomes), (Removals::default(), Vec::new()), "the server is forgotten with its last data");
    Ok(())
}

#[tokio::test]
async fn an_app_moves_to_the_next_server_with_its_archived_rows_once_a_dead_one_is_given_up() -> Result<(), Box<dyn Error>> {
    const FORMER: &str = "machine:web";
    let shop = Deployment::on("dead", ["web", "edge"]).await?;
    let [web, edge] = &shop.machines;
    let Archives { endpoint, writer, joined: _joined, .. } = archive_store_on(&shop.network, "archives").await?;
    let declare = |machine: &Machine| {
        let app = holding("web", &json!({ "db": { "postgres": {} } }));
        shop.define(&json!([app]), &json!({ "machines": [machine.declaration()], "instances": [sharing("postgres", "instance:rows", &["web"])], "backup": archiving(&endpoint) }))
    };
    let archived = async |arguments: &[&str]| -> Result<String, Box<dyn Error>> {
        let ended = timeout(WITHIN, shop.engine(&[&["backup"][..], arguments].concat()).envs(internet()).envs(writer).output()).await;
        succeeded(ended.map_err(|elapsed| format!("{arguments:?}: {elapsed}"))??)
    };
    declare(web)?;
    shop.converge().await?;
    sqlx::query("CREATE TABLE kept AS SELECT 'archived' AS word").execute(&mut shop.postgres(web, "web_db").await?).await?;
    archived(&["create", "production"]).await?;
    drop(web.interrupt(Outage::PowerLoss).await?);

    declare(edge)?;
    let refused = timeout(WITHIN, shop.engine(&["apply", "production"]).envs(internet()).output()).await??;
    assert_eq!((ExitCode::try_from(refused.status), edge.components().await?), (Ok(ExitCode::DataErr), BTreeMap::new()), "the app starts empty before anybody gave its data up: {refused:?}");
    assert!([&refused.stdout, &refused.stderr].iter().any(|text| String::from_utf8_lossy(text).contains("instance:rows")), "nothing names the server whose data is on the dead machine: {refused:?}");
    succeeded(removal(&shop, &["app:web/database:db", FORMER]).output().await?)?;
    shop.converge().await?;
    archived(&["restore", "production", "rows/web_db", "--keep-until", &in_an_hour(), "--apply"]).await?;
    container(edge, "app:web").await?;
    let words: Vec<String> = sqlx::query_scalar("SELECT word FROM kept").fetch_all(&mut shop.postgres(edge, "web_db").await?).await?;
    assert_eq!(words, ["archived"], "the rows on the next server");
    let Retirement { removals, outcomes, .. } = review(&shop).await?;
    let left = removals.resources.keys().map(ToString::to_string).chain(outcomes.iter().map(|outcome| outcome.target.to_string())).filter(|target| target.contains(FORMER)).collect::<Vec<_>>();
    assert_eq!(left, Vec::<String>::new(), "nothing of the dead server is remembered");
    Ok(())
}

// --- [CONTAINERS]

#[tokio::test]
async fn a_saved_removal_takes_no_volume_that_somebody_uses_or_made_again_since() -> Result<(), Box<dyn Error>> {
    const OWNERS: [&str; 3] = ["container:first", "container:second", "volume:files"];
    let shop = Deployment::start("reviewed").await?;
    let [web] = &shop.machines;
    let storing = |name: &str| json!({ "id": format!("container:{name}"), "image": ServiceEngine::Seaweedfs.image().to_string(), "command": ["master"], "keep": { "stop": { "signal": "KILL" } } });
    let writer = json!({ "id": "container:writer", "image": BUSYBOX, "command": ["sleep", "infinity"], "mounts": { "/data": "volume:files" }, "keep": { "stop": { "signal": "KILL" } } });
    shop.define(&json!([]), &json!({ "volumes": [{ "id": "volume:files" }], "containers": [storing("first"), storing("second"), writer] }))?;
    shop.converge().await?;
    let volumes = mounted(web).await?;
    let [first, second, files] = ["container:first", "container:second", "container:writer"].try_map(|user| volumes.get(user).ok_or_else(|| format!("{user} stores in no volume: {volumes:?}")))?;
    let whole = volumes.values().cloned().collect::<BTreeSet<_>>();

    shop.define(&json!([]), &json!({}))?;
    succeeded(removal(&shop, &[]).output().await?)?;
    assert_eq!((web.components().await?, web.volumes().await?), (BTreeMap::new(), whole.clone()), "containers go and what they stored stays");
    let Retirement { outcomes, .. } = review(&shop).await?;
    let told = outcomes.iter().filter_map(|outcome| match outcome {
        Outcome { target: Target::Volume { name, .. }, settlement: Settlement::Kept(Reason::Stored(owner)) } => Some((owner.to_string(), name.clone())),
        _ => None,
    });
    let owned = volumes.iter().map(|(user, volume)| (user.replace("container:writer", "volume:files"), volume.clone())).collect::<BTreeMap<_, _>>();
    assert_eq!(told.collect::<BTreeMap<_, _>>(), owned, "a review says whose each volume is: {outcomes:?}");

    let claim = shop.store.open(&literal!(Name, "production"), Scope::everything(), &holder("former engine")).await?;
    let undated = claim.update(|state| {
        state.volumes.anonymous.values_mut().filter(|held| held.volume == *first).for_each(|held| held.created = None);
        Ok::<_, StateFailure>(())
    });
    undated.await?;
    claim.release().await?;
    let named = OWNERS.iter().flat_map(|owner| ["--delete", owner]);
    shop.saved(&["destroy", "production"].into_iter().chain(named).collect::<Vec<_>>()).await?;
    let reader = unique("reader");
    web.exec(&["docker", "run", "--name", &reader, "--volume", &format!("{files}:/data:ro"), BUSYBOX, "true"])?;
    let used = shop.replayed().await?;
    assert_eq!(ExitCode::try_from(used.status), Ok(ExitCode::DataErr), "a stopped container of somebody else mounts one since the review: {used:?}");
    assert_eq!(web.volumes().await?, whole, "after the refusal of a used volume");
    web.exec(&["docker", "rm", &reader])?;

    for (volume, code, known) in [(first, ExitCode::TempFail, "by its labels alone"), (second, ExitCode::DataErr, "by the time of its creation")] {
        let original = web.docker.volume(volume).await?.ok_or("a reviewed volume is gone")?;
        web.docker.remove_volume(volume).await?;
        let labels = original.labels.into_iter().chain([("generation".to_owned(), unique("replacement"))]).collect();
        let made = web.docker.api().create_volume(VolumeCreateRequest { name: Some(volume.clone()), labels: Some(labels), ..VolumeCreateRequest::default() }).await?;
        let changed = shop.replayed().await?;
        let current = web.docker.volume(volume).await?.map(|volume| volume.labels);
        assert_eq!(ExitCode::try_from(changed.status), Ok(code), "somebody made one again that is told apart {known}: {changed:?}");
        assert_eq!((web.volumes().await?, current.as_ref()), (whole.clone(), Some(&made.labels)), "nothing goes, also not what is as it was reviewed");
    }

    succeeded(removal(&shop, &["container:first", "volume:files"]).output().await?)?;
    assert_eq!(web.volumes().await?, BTreeSet::from([second.clone()]), "the others go once they are named without it");
    Ok(())
}

// --- [CACHES]

#[tokio::test]
async fn a_cache_keeps_its_login_through_another_engine_and_leaves_nothing_behind() -> Result<(), Box<dyn Error>> {
    let shop = Deployment::start("cached").await?;
    let [web] = &shop.machines;
    let deploy = async |resources: Value, services: &[&str]| -> Result<(), Box<dyn Error>> {
        let client = json!({ "source": { "image": { "reference": ServiceEngine::Valkey.image().to_string() } } });
        shop.define(&json!([with(holding("shop", &resources), &client)]), &json!({ "selfHosted": services }))?;
        shop.converge().await
    };
    let asked = async |script: &str| -> Result<String, Box<dyn Error>> { Ok(web.exec(&["docker", "exec", &container(web, "app:shop").await?, "sh", "-c", script])?) };
    let servers = async || -> Result<_, Box<dyn Error>> {
        let running = web.components().await?.into_iter().filter(|(address, _)| matches!(address.root(), Segment::Instance(_))).collect::<Vec<_>>();
        Ok((running, web.volumes().await?))
    };
    let login = r#"printf '%s' "${ZIRBANA_HOT_URL%@*}""#;

    deploy(json!({ "hot": { "cache": {} } }), &[]).await?;
    let (first, issued) = (servers().await?, asked(login).await?);
    deploy(json!({ "hot": { "cache": {} } }), &["redis"]).await?;
    let second = servers().await?;
    assert_eq!((first.0 == second.0, first.1), (false, second.1), "another engine takes over the volume with the logins");
    assert_eq!((asked(login).await?, asked(r#"valkey-cli -u "$ZIRBANA_HOT_URL" ping"#).await?.as_str()), (issued, "PONG"));

    deploy(json!({}), &[]).await?;
    assert_eq!(servers().await?, (Vec::new(), BTreeSet::new()), "neither server nor volume outlasts the request");
    Ok(())
}
