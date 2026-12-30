use core::net::Ipv4Addr;
use core::time::Duration;
use std::collections::BTreeSet;
use std::process::Output;

use async_trait::async_trait;
use futures::future::join_all;
use hyper::Method;
use jiff::Timestamp;
use rustix::process::Signal;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::runtime::Runtime;
use tokio::time::timeout;
use zirbana::daemon::HostDuty;
use zirbana::decoding::read;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts::hostinger::Client;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, reply};
use zirbana_code_hosts_tests::committed;
use zirbana_deployment::host::progress::{Phase, Progress};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::state::work::continuity::{Data, DataChange, Restoration, RestoreScope};
use zirbana_docker_tests::{Outage, engine_socket};
use zirbana_faults::Fault;
use zirbana_object_storage::REGION;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::{login, sqlstate};

use super::backups::{in_an_hour, run_in};
use super::continuity::recoverable;
use super::lost_machines::till;
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, WITHIN, app, eventually, internet};
use crate::support::machines::Machine;
use crate::support::services::{database_server, recorded_port};
use crate::support::stores::{Answer, Tenant, archive_store, archive_store_on};
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Report, interrupt_worker, succeeded, variant};

// --- [VALUES] --------------------------------------------------------------------------

const REPLACE: &[&str] = &["machine", "replace", "production", "machine:web", "--apply", "--json"];

const EDITOR: &str = "container:editor";

const PUBLISHER: &str = "app:web/process:publish";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Resumed {
    applied: Report,
}

#[derive(Deserialize)]
struct Replacement {
    archives: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReturnedServer {
    id: String,
    former_directory: String,
}

#[derive(Debug)]
struct Hostinger {
    account: Shelf,
    addresses: Vec<Ipv4Addr>,
}

#[async_trait]
impl Cloud for Hostinger {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let answer = self.account.answer(request).await;
        let Ok(mut body) = read::<Value>(answer.body()) else { return answer };
        let servers = match &mut body {
            Value::Array(servers) => servers.as_mut_slice(),
            server => core::slice::from_mut(server),
        };
        for server in servers {
            let order = server.get("id").and_then(Value::as_u64).and_then(|id| usize::try_from(id).ok()?.checked_sub(1));
            let address = order.and_then(|order| self.addresses.get(order));
            server.pointer_mut("/ipv4/0/address").zip(address).into_iter().for_each(|(stated, address)| *stated = json!(address));
        }
        reply(answer.status(), body.to_string())
    }

    async fn reset(&self) -> Outcome { self.account.reset().await }

    fn is_near(&self) -> bool { false }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn ordered<const MACHINES: usize>(shop: &Deployment<MACHINES>, run: impl AsyncFnOnce() -> Outcome) -> Outcome {
    let account = Shelf::hostinger(|objects| objects.stock("data-centers", "api/vps/v1/data-centers", &json!([{ "id": 521 }])));
    let addresses = shop.machines.iter().map(Machine::address).collect();
    shop.supplied(Hostinger { account, addresses }, "HOSTINGER_API_TOKEN", run)
}

fn archiving(endpoint: &str) -> Value {
    let order = json!({ "price": "hostingercom-vps-kvm2-usd-1m", "template": 6523 });
    json!({
        "machines": [{ "id": "machine:web", "capacity": { "hostinger.vps": { "dataCenter": 521, "plan": "hostingercom-vps-kvm2", "order": order } } }],
        "backup": { "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } } },
    })
}

async fn execute<const MACHINES: usize>(shop: &Deployment<MACHINES>, writer: [(&str, &str); 2], arguments: &[&str]) -> Outcome<Output> {
    let mut command = shop.engine(arguments);
    command.envs(internet()).envs(writer).env("HOSTINGER_API_TOKEN", "token");
    Ok(timeout(WITHIN, command.output()).await??)
}

async fn lose(machine: &Machine) -> Outcome<Client> {
    let supplier = Client::connect("token")?;
    let [server] = supplier.get::<[Value; 1]>(["vps", "v1", "virtual-machines"], &[]).await?;
    let subscription = server.get("subscription_id").and_then(Value::as_str).ok_or("the server has no subscription")?;
    supplier.delete(["billing", "v1", "subscriptions", subscription, "auto-renewal", "disable"]).await?;
    drop(machine.interrupt(Outage::PowerLoss).await?);
    Ok(supplier)
}

async fn programs(machine: &Machine) -> Outcome<BTreeSet<Address>> {
    let components = machine.components().await?;
    Ok(components.into_keys().filter(|address| matches!(address.segments(), [Segment::App(_) | Segment::Container(_), ..])).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn programs_of_a_lost_machine_wait_for_all_their_data_and_a_second_loss_in_between_loses_nothing_archived() -> Outcome {
    let beside = Runtime::new()?;
    let shop = beside.block_on(Deployment::on("recovered", ["web", "second", "third"]))?;
    let [first, second, third] = &shop.machines;
    ordered(&shop, async || {
        let (_storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
        let run = async |arguments: &[&str]| execute(&shop, writer, arguments).await;
        let (command, keep) = (["tail", "-f", "/dev/null"], json!({ "stop": { "signal": "KILL" } }));
        let editor = json!({ "id": EDITOR, "image": BUSYBOX, "command": command, "mounts": { "/data": "volume:drafts" }, "keep": keep });
        let environment = with(archiving(&endpoint), &json!({ "containers": [editor] }));
        let desk = app("desk", &json!({ "db": { "postgres": {} } }), &json!({ "serve": { "entry": command, "keep": keep } }));
        let define = |version: &str| {
            let publish = json!({ "entry": command, "mounts": { "/drafts": "volume:drafts", "/data": "volume:pages" }, "env": { "VERSION": version }, "keep": keep });
            let web = app("web", &Tenant::resources(&json!({})), &json!({ "publish": publish }));
            let shared = json!({ "app": "app:desk", "resources": { "db": { "existing": "web_db" } } });
            let whole = json!({
                "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:web", "app:desk"] }],
                "overrides": [shared],
                "volumes": [{ "id": "volume:drafts" }, { "id": "volume:pages" }],
            });
            shop.define(&json!([web, desk]), &with(environment.clone(), &whole))
        };
        let write = async |on: &Machine, program: &str, mark: &str| run_in(on, program, &format!("echo {mark} > /data/mark")).await;
        let replace = async || -> Outcome<Replacement> { Ok(read(succeeded(run(REPLACE).await?)?.as_bytes())?) };

        define("released")?;
        Report::read(&run(&["apply", "production", "--json"]).await?)?.whole()?;
        let data = Tenant::recorded(&shop.state().await?, "web")?.through(first).await?;
        data.write("archived").await?;
        for program in [EDITOR, PUBLISHER] {
            write(first, program, "archived").await?;
        }
        succeeded(run(&["backup", "create", "production"]).await?)?;
        data.write("lost").await?;
        write(first, EDITOR, "lost").await?;

        lose(first).await?;
        assert_eq!((replace().await?.archives.len(), programs(second).await?), (5, BTreeSet::new()), "nothing starts on an empty disk");
        let until = in_an_hour();
        let restore = ["backup", "restore", "production", "--keep-until", &until];
        let review = async |plan: &str| -> Outcome<Restoration> { variant(succeeded(run(&[&restore[..], &["--json", "--out", plan]].concat()).await?)?.as_bytes()) };
        let reviewed = review("all.json").await?;
        assert_eq!((reviewed.scope, reviewed.entries.len()), (RestoreScope::MachineRecovery, 5), "a database, keys, a bucket and two volumes: {reviewed:?}");
        succeeded(run(&[&restore[..], &["--resource", "volume:drafts", "--apply"]].concat()).await?)?;
        assert_eq!((programs(second).await?, run_in(second, EDITOR, "cat /data/mark").await?.as_str()), (BTreeSet::from([EDITOR.parse()?]), "archived"), "the app needs more than the drafts");
        write(second, EDITOR, "revised").await?;

        shop.define(&json!([]), &with(environment.clone(), &json!({ "volumes": [{ "id": "volume:drafts" }] })))?;
        let (forgetful, dropped) = second.changes(run(&["apply", "production"])).await?;
        define("released")?;
        let (stale, overwritten) = second.changes(run(&["apply", "--plan", "all.json"])).await?;
        let refused = [&forgetful, &stale].map(|output| ExitCode::try_from(output.status));
        assert_eq!(
            (refused, dropped, overwritten),
            ([Ok(ExitCode::DataErr), Ok(ExitCode::DataErr)], Vec::new(), Vec::new()),
            "data that waits keeps its declaration, and the first review its age: {forgetful:?} {stale:?}"
        );
        assert_eq!(run_in(second, EDITOR, "cat /data/mark").await?, "revised");
        succeeded(run(&["backup", "create", "production"]).await?)?;

        lose(second).await?;
        assert_eq!((replace().await?.archives.len(), programs(third).await?), (1, BTreeSet::new()), "the drafts alone were back, and the other four still wait");
        let (stale, overwritten) = third.changes(run(&["apply", "--plan", "all.json"])).await?;
        let refused = ExitCode::try_from(stale.status);
        assert_eq!((refused, overwritten), (Ok(ExitCode::DataErr), Vec::new()), "the first review would bring back the drafts from before they were revised: {stale:?}");
        define("edited")?;
        let reviewed = review("rest.json").await?;
        let applied = run(&["apply", "--plan", "rest.json", "--json", "--progress", "json"]).await?;
        let progress = str::from_utf8(&applied.stderr)?.lines().map(|line| read::<Progress>(line.as_bytes())).collect::<Result<Vec<_>, _>>()?;
        variant::<Resumed>(succeeded(applied)?.as_bytes())?.applied.whole()?;
        let bucket = reviewed.entries.iter().find_map(|entry| match (&entry.data, &entry.change) {
            (Data::Bucket { owner, .. }, DataChange::Bucket { restore }) => Some((owner, restore.conditions())),
            _ => None,
        });
        let [Progress::BucketRestore { address, conditions }, events @ ..] = progress.as_slice() else { return Err(format!("the run states no conditions of its bucket: {progress:?}").into()) };
        assert_eq!(Some((address, conditions)), bucket);
        let events = events.iter().filter_map(|event| match event {
            Progress::RunEvent { event, .. } => Some(event),
            _ => None,
        });
        let events = events.collect::<Vec<_>>();
        let started = events.iter().position(|event| matches!(event.phase, Phase::Started { .. }) && event.address.kind() == Kind::Process);
        let started = started.ok_or_else(|| format!("the run names no process that started: {progress:?}"))?;
        let returned = events.iter().take(started).filter(|event| matches!(event.phase, Phase::Completed)).map(|event| &event.address).collect::<BTreeSet<_>>();
        let sources = reviewed.entries.iter().filter_map(|entry| entry.owners.first()).collect::<BTreeSet<_>>();
        assert_eq!(&sources - &returned, BTreeSet::new(), "an app started before its data was there: {progress:?}");
        let moment = |address: &str, is_reached: fn(&Phase) -> bool| {
            let reached = events.iter().position(|event| event.address.to_string() == address && is_reached(&event.phase));
            reached.ok_or_else(|| format!("the run says nothing about {address}: {progress:?}"))
        };
        let (drafts, editor) = (moment("volume:drafts", |phase| matches!(phase, Phase::Completed))?, moment(EDITOR, |phase| matches!(phase, Phase::Started { .. }))?);
        assert!(drafts < editor, "the container started before its drafts were there: {progress:?}");

        let data = Tenant::recorded(&shop.state().await?, "web")?.through(third).await?;
        assert_eq!(data.read().await?, [(); 3].map(|()| Answer::Holds("archived".to_owned())), "what was archived before the first loss");
        assert_eq!(
            (programs(third).await?.len(), run_in(third, PUBLISHER, "cat /drafts/mark /data/mark && echo $VERSION").await?.as_str()),
            (3, "revised\narchived\nreleased"),
            "the release that ran, although its definition was edited since, with the newest archive of each volume"
        );
        Ok(())
    })
}

#[test]
fn a_whole_server_returns_to_the_moment_before_a_mistake_and_after_the_loss_of_its_machine_to_the_last_sale() -> Outcome {
    const SALE: &str = "insert into sale default values returning number";
    const MISTAKE: &str = "insert into sale (timeline) values ('before');
        select to_json(clock_timestamp()) #>> '{}';
        insert into sale (timeline) values ('after')";
    const LAST: &str = "select to_json(clock_timestamp()) #>> '{}'; insert into sale (timeline) values ('last')";
    const MARKS: &str = "select string_agg(timeline, ',' order by number) from sale";
    let beside = Runtime::new()?;
    let mut shop = beside.block_on(Deployment::on("returned", ["web", "second"]))?;
    let (endpoint, [_, [(_, id), (_, secret)]], _joined) = beside.block_on(archive_store_on(&shop.network, "archives"))?;
    let engine = format!("unix://{}", engine_socket()?.display());
    let credentials = [("S3_ACCESS_KEY_ID", id), ("S3_SECRET_ACCESS_KEY", secret), ("HOSTINGER_API_TOKEN", "token"), ("DOCKER_HOST", engine.as_str())];
    shop.credentials.extend(credentials.map(|(name, value)| (name.to_owned(), value.to_owned())));
    let [first, second] = &shop.machines;
    ordered(&shop, async || {
        let run = async |arguments: &[&str]| succeeded(timeout(WITHIN, shop.engine(arguments).envs(internet()).output()).await??);
        let environment = json!({
            "instances": [{ "id": "instance:ledger", "service": "postgres", "serves": ["app:till"] }],
            "backup": {
                "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } },
                "continuous": { "keep": "7d", "recoveryPointObjective": "1 min" }
            }
        });
        shop.define(&json!([till(SALE)]), &with(archiving(&endpoint), &environment))?;
        shop.converge().await?;
        let selling = programs(first).await?;
        first.exec(&["systemctl", "start", "--no-block", &format!("{}{}.service", service_prefix(&shop.project), HostDuty::BaseBackup)])?;
        recoverable(&shop, |interval| interval.is_current).await?;

        let instant = first.query("till_db", MISTAKE).await?.trim().parse::<Timestamp>()?;
        first.query("postgres", "create role intruder; select pg_switch_wal()").await?;
        recoverable(&shop, |interval| (interval.from..=interval.until).contains(&instant)).await?;
        let (at, until) = (instant.to_string(), (Timestamp::now() + Duration::from_secs(45)).to_string());
        let returned = run(&["backup", "restore", "production", "ledger", "--at", &at, "--keep-until", &until, "--apply", "--json"]).await?;
        let ReturnedServer { id, former_directory } = variant(returned.as_bytes())?;
        let intruders = first.query("postgres", "select count(*) from pg_roles where rolname = 'intruder'").await?;
        assert_eq!(
            (first.query("till_db", MARKS).await?.trim(), intruders.trim(), programs(first).await?),
            ("before", "0", selling.clone()),
            "the server is as it was at {instant}, with its roles, and the app sells again"
        );
        let is_kept = async || first.query("postgres", &format!("select (pg_stat_file('{former_directory}', true)).isdir is not null")).await;
        let kept = is_kept().await?;
        eventually(async || run(&["backup", "forget", "production", &id, "--apply", "--json"]).await).await?;
        assert_eq!((kept.trim(), is_kept().await?.trim()), ("t", "f"), "the data from before stays until its time is over and somebody forgets it");

        let last = first.query("till_db", LAST).await?.trim().parse::<Timestamp>()?;
        first.query("postgres", "select pg_switch_wal()").await?;
        recoverable(&shop, |interval| interval.until >= last).await?;
        lose(first).await?;
        let Replacement { archives } = read(run(REPLACE).await?.as_bytes())?;
        assert_eq!((archives.len(), programs(second).await?), (1, BTreeSet::new()), "the app waits for its database: {archives:?}");
        run(&["backup", "restore", "production", "--keep-until", &in_an_hour(), "--apply", "--json"]).await?;
        assert_eq!((second.query("till_db", MARKS).await?.trim(), programs(second).await?), ("before,last", selling), "no copy of the database was ever made: {archives:?}");
        Ok(())
    })
}

#[test]
fn an_app_that_lost_its_image_with_the_machine_starts_only_from_the_released_files_or_by_an_apply() -> Outcome {
    const DESK: &str = "app:desk/process:publish";
    const SAYS: &str = "cat /data/mark /version";
    let beside = Runtime::new()?;
    let shop = beside.block_on(Deployment::on("image-lost", ["web", "second"]))?;
    let [first, second] = &shop.machines;
    ordered(&shop, async || {
        let (_storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
        let run = async |arguments: &[&str]| execute(&shop, writer, arguments).await;
        let commit = |name: &str, version: &str| {
            let (recipe, files) = (format!("FROM {BUSYBOX}\nCOPY version /version\n"), ["Dockerfile", "version"].map(|file| format!("{name}/{file}")));
            committed(shop.author.path(), &[(&files[0], &recipe), (&files[1], version)], &[])
        };
        let resident = |volume: &str| json!({ "entry": ["tail", "-f", "/dev/null"], "mounts": { "/data": volume }, "keep": { "stop": { "signal": "KILL" } } });
        let built =
            |name: &str| with(app(name, &json!({}), &json!({ "publish": resident(&format!("volume:{name}")) })), &json!({ "source": { "dockerfile": { "path": format!("{name}/Dockerfile") } } }));
        let editor = json!({ "id": EDITOR, "image": BUSYBOX, "command": ["tail", "-f", "/dev/null"], "mounts": { "/data": "volume:drafts" }, "keep": { "stop": { "signal": "KILL" } } });
        let volumes = ["volume:web", "volume:desk", "volume:drafts"].map(|id| json!({ "id": id }));
        shop.define(&json!([built("web"), built("desk")]), &with(archiving(&endpoint), &json!({ "containers": [editor], "volumes": volumes.as_slice() })))?;
        for name in ["web", "desk"] {
            commit(name, "released")?;
        }
        Report::read(&run(&["apply", "production", "--json"]).await?)?.whole()?;
        for program in [PUBLISHER, DESK, EDITOR] {
            run_in(first, program, "echo archived > /data/mark").await?;
        }
        succeeded(run(&["backup", "create", "production"]).await?)?;

        lose(first).await?;
        let replaced = read::<Replacement>(succeeded(run(REPLACE).await?)?.as_bytes())?;
        assert_eq!((replaced.archives.len(), programs(second).await?), (3, BTreeSet::new()), "all three wait for their volumes");
        for name in ["web", "desk"] {
            commit(name, "edited")?;
        }
        let until = in_an_hour();
        let restore = async || -> Outcome<BTreeSet<&'static str>> {
            let output = run(&["backup", "restore", "production", "--keep-until", &until, "--apply", "--json"]).await?;
            let Resumed { applied } = variant(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
            let failed = ["app:web", "app:desk", EDITOR].into_iter().filter(|program| applied.failures.iter().any(|failure| failure.contains(program))).collect::<BTreeSet<_>>();
            let waiting = applied.withheld.keys().filter(|step| !failed.iter().any(|program| step.starts_with(program))).collect::<Vec<_>>();
            assert_eq!((ExitCode::try_from(output.status), waiting), (Ok(ExitCode::DataErr), Vec::new()), "nothing waits for data any more: {applied:?}");
            Ok(failed)
        };
        assert_eq!(restore().await?, BTreeSet::from(["app:web", "app:desk"]), "nobody holds their images, and the checkout has other files");
        assert_eq!(programs(second).await?, BTreeSet::from([EDITOR.parse()?]), "what did not need a lost image");
        run_in(second, EDITOR, "echo revised > /data/mark").await?;

        commit("web", "released")?;
        assert_eq!(restore().await?, BTreeSet::from(["app:desk"]), "the files of one app are those of its release again");
        assert_eq!(run_in(second, PUBLISHER, SAYS).await?, "archived\nreleased");
        assert_eq!(run_in(second, EDITOR, "cat /data/mark").await?, "revised", "a repeated restore puts no archive over newer data");

        Report::read(&run(&["apply", "production", "--json"]).await?)?.whole()?;
        let released = [run_in(second, PUBLISHER, SAYS).await?, run_in(second, DESK, SAYS).await?];
        assert_eq!(released, ["archived\nreleased", "archived\nedited"], "an apply releases what the checkout has, on the data that came back");
        Ok(())
    })
}

#[test]
fn no_server_is_ordered_for_a_lost_one_while_one_of_its_databases_has_no_archive() -> Outcome {
    let beside = Runtime::new()?;
    let shop = beside.block_on(Deployment::start("unarchived"))?;
    let [machine] = &shop.machines;
    ordered(&shop, async || {
        let (_storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
        let run = async |arguments: &[&str]| execute(&shop, writer, arguments).await;
        let serve = json!({ "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } });
        let apps = ["web", "desk"].map(|name| app(name, &json!({ "db": { "postgres": {} } }), &json!({ "serve": serve })));
        let rows = json!({ "id": "instance:rows", "service": "postgres", "serves": ["app:web", "app:desk"] });
        shop.define(&json!(apps), &with(archiving(&endpoint), &json!({ "instances": [rows] })))?;
        Report::read(&run(&["apply", "production", "--json"]).await?)?.whole()?;
        succeeded(run(&["backup", "create", "production", "--instance", "rows", "--database", "web_db"]).await?)?;

        let supplier = lose(machine).await?;
        let refused = run(REPLACE).await?;
        let servers = supplier.get::<Vec<Value>>(["vps", "v1", "virtual-machines"], &[]).await?;
        assert_eq!((ExitCode::try_from(refused.status), servers), (Ok(ExitCode::DataErr), Vec::new()), "the rows of `desk` are gone with the disk: {refused:?}");
        Ok(())
    })
}

#[tokio::test]
async fn a_restore_ends_the_login_of_a_copy_on_a_lost_machine_which_docker_starts_again_at_its_next_boot() -> Outcome {
    const WRITE: &str = "app:desk/process:write";
    let shop = Deployment::on("booting", ["north", "south"]).await?;
    let [north, south] = &shop.machines;
    let (_storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
    let desk = json!([app("desk", &json!({ "db": { "postgres": {} } }), &json!({ "write": { "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } } }))]);
    let environment = json!({
        "networks": shop.networks(),
        "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:desk"] }],
        "place": [{ "workload": "instance:rows", "on": "machine:north" }, { "workload": WRITE, "replicas": "each" }],
        "backup": { "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } } }
    });
    shop.define(&desk, &environment)?;
    Report::read(&execute(&shop, writer, &["apply", "production", "--json"]).await?)?.whole()?;
    succeeded(execute(&shop, writer, &["backup", "create", "production"]).await?)?;
    let held = async |on: &Machine| -> Outcome<[String; 2]> { Ok([run_in(on, WRITE, "printenv ZIRBANA_DB_USER").await?, run_in(on, WRITE, "printenv ZIRBANA_DB_PASSWORD").await?]) };
    let signs_in = async |[user, password]: &[String; 2]| -> Outcome<Option<String>> {
        let port = north.forward(recorded_port(database_server(&shop.state().await?)?, PORT)?).await?;
        Ok(sqlstate(login(port, user, &password.clone().into(), "desk_db").await)?)
    };
    let former = held(south).await?;
    assert_eq!(signs_in(&former).await?, None, "the copy on the machine that is about to fail");

    let outage = south.interrupt(Outage::PowerLoss).await?;
    let fenced = execute(&shop, writer, &["machine", "fence", "production", "machine:south", "--off", "--json"]).await?;
    succeeded(execute(&shop, writer, &["backup", "restore", "production", "--keep-until", &in_an_hour(), "--apply"]).await?)?;
    assert_eq!(signs_in(&former).await?.as_deref(), Some("28P01"), "Docker starts the former copy with this login before the engine reaches the machine: {fenced:?}");
    let current = held(north).await?;
    assert_eq!((current == former, signs_in(&current).await?), (false, None), "the copy that the restore started again");

    outage.end().await?;
    eventually(async || Ok(succeeded(execute(&shop, writer, &["machine", "return", "production", "machine:south"]).await?)?)).await?;
    assert_eq!(held(south).await?, current, "a machine in service gets the present login");
    Ok(())
}

#[tokio::test]
async fn a_restore_whose_program_and_machine_died_ends_by_itself_and_writers_elsewhere_run_again() -> Outcome {
    const WRITE: &str = "app:desk/process:write";
    let shop = Deployment::on("bereft", ["north", "south", "west"]).await?.with_shared_state().await?;
    let [north, south, west] = &shop.machines;
    let incus = Incus::serve(&shop).await?;
    let (_storage, endpoint, [writer, _]) = archive_store("archives", false).await?;
    let desk = json!([app("desk", &json!({ "db": { "postgres": {} } }), &json!({ "write": { "entry": ["tail", "-f", "/dev/null"], "keep": { "stop": { "signal": "KILL" } } } }))]);
    let environment = json!({
        "machines": shop.machines.each_ref().map(|machine| incus.declaration(machine, "adopt")).as_slice(),
        "networks": shop.networks(),
        "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:desk"] }],
        "place": [{ "workload": "instance:rows", "on": "machine:north" }, { "workload": WRITE, "on": "machine:south" }]
    });
    shop.define(&desk, &environment)?;
    shop.converge().await?;
    for machine in [south, west] {
        shop.install_controller(machine).await?;
    }
    let store = json!({ "backup": { "store": { "s3Compatible": { "bucket": "archives", "endpoint": endpoint, "region": REGION } } } });
    shop.define(&desk, &with(environment, &store))?;
    succeeded(execute(&shop, writer, &["backup", "create", "production"]).await?)?;

    let point = Fault::CrashAfter.at(0);
    {
        let _interception = south.intercept(&point, |method, uri| *method == Method::POST && uri.path().ends_with("/stop"))?;
        let mut restore = shop.engine(&["backup", "restore", "production", "--keep-until", &in_an_hour(), "--apply"]);
        assert!(interrupt_worker(&point, restore.envs(internet()).envs(writer), Signal::KILL).await?, "a restore dies while it stops the writers")
    };
    let process = WRITE.parse::<Address>()?;
    let is_writing = async || -> Outcome<bool> { Ok(programs(south).await?.iter().any(|program| process.contains(program))) };
    assert!(!is_writing().await?, "the writer waits for its database");
    let _slow = incus.hold().await;
    drop(north.interrupt(Outage::PowerLoss).await?);
    shop.expire_claims().await?;
    let is_lost = async || -> Outcome {
        let status = shop.answer::<Value>(&["machine", "status", "production"]).await?;
        Ok((status.pointer("/machines/machine:north/state").and_then(Value::as_str) == Some("lost")).ok_or_else(|| format!("nobody records the loss of the machine: {status}"))?)
    };
    eventually(is_lost).await?;
    let Err(failure) = eventually(async || Ok(is_writing().await?.ok_or("nobody started the writer again")?)).await else { return Ok(()) };
    let asking = ["controller", "machine", "release"].map(async |subject| {
        let status = shop.answer::<Value>(&[subject, "status", "production"]).await;
        status.map_or_else(|unread| format!("{subject}: {unread}"), |status| format!("{subject}: {status}"))
    });
    Err(format!("{failure}\n{}\n{}", join_all(asking).await.join("\n"), shop.controller_journals()).into())
}
