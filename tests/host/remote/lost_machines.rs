use core::assert_matches;
use core::cell::RefCell;
use core::error::Error;
use core::future::pending;
use core::pin::pin;
use core::str::FromStr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Output;

use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use hyper::{Method, Uri};
use itertools::Itertools;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::time::{sleep, timeout};
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts_tests::committed;
use zirbana_deployment::state::availability::Fenced;
use zirbana_docker_tests::Outage;
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::record::Waiting;

use super::backups::run_in;
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, Plan, WITHIN, answering, app, eventually, internet, undisturbed};
use crate::support::machines::{Interrupted, Machine};
use crate::support::suppliers::Incus;
use crate::support::{self, BUSYBOX, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const UNATTENDED: Duration = Duration::from_mins(4);

const PATIENCE: Duration = Duration::from_secs(15);

pub(super) const HOST: &str = "example.org";

const SERVE: &str = "app:web/process:serve";

const LEDGER: &str = "/var/lib/rancher/ledger";

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Deserialize)]
struct Report {
    machines: BTreeMap<String, Condition>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Condition {
    state: State,
    stage: Option<String>,
    waiting: Option<Waiting>,
    requires_action: bool,
    #[serde(default)]
    fences: BTreeMap<Address, Fenced>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum State {
    Absent,
    Ordered,
    Active,
    Cordoned,
    Off,
    Lost,
}

// --- [WRITERS]

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Entry {
    number: u64,
    writer: String,
}

impl FromStr for Entry {
    type Err = Box<dyn Error>;

    fn from_str(line: &str) -> Result<Self, Self::Err> {
        let (number, writer) = line.trim().split_once('|').ok_or_else(|| format!("no entry of a writer: {line:?}"))?;
        Ok(Self { number: number.parse()?, writer: writer.to_owned() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn changes_power(method: &Method, uri: &Uri) -> bool { method == Method::PUT && uri.path().ends_with("/state") }

fn entries(text: &str) -> Outcome<Vec<Entry>> { text.lines().map(str::parse).collect() }

fn writers(entries: &[Entry]) -> Vec<&str> { entries.iter().map(|entry| entry.writer.as_str()).dedup().collect() }

async fn condition<const MACHINES: usize>(shop: &Deployment<MACHINES>, machine: &str) -> Outcome<Condition> {
    let mut report: Report = shop.answer(&["machine", "status", "production"]).await?;
    Ok(report.machines.remove(&format!("machine:{machine}")).ok_or_else(|| format!("no {machine} in {report:?}"))?)
}

async fn until<const MACHINES: usize>(shop: &Deployment<MACHINES>, machine: &str, is_reached: impl Fn(&Condition) -> bool) -> Outcome<Condition> {
    let mut last = None;
    let reaching = async {
        loop {
            match condition(shop, machine).await? {
                condition if is_reached(&condition) => break Ok::<_, Box<dyn Error>>(condition),
                condition => last = Some(condition),
            }
            sleep(Duration::from_millis(250)).await;
        }
    };
    let reached = timeout(UNATTENDED, reaching).await;
    reached.unwrap_or_else(|elapsed| Err(format!("{machine}: {elapsed}, {last:?}\n{}", shop.controller_journals()).into()))
}

pub(super) async fn copies(machines: &[&Machine], process: &str) -> Outcome<Vec<usize>> {
    let process = process.parse::<Address>()?;
    let counting = stream::iter(machines).then(async |machine| Ok(machine.components().await?.keys().filter(|component| process.contains(component)).count()));
    counting.try_collect().await
}

async fn is_primary(machine: &Machine) -> bool { machine.query("postgres", "select pg_is_in_recovery()").await.is_ok_and(|answer| answer == "f") }

pub(super) async fn primaries<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Vec<&Machine> {
    stream::iter(&shop.machines).filter_map(async |machine| is_primary(machine).await.then_some(machine)).collect().await
}

async fn page(entrance: &Machine) -> Outcome {
    let page = entrance.served(HOST).await?;
    Ok((page == "page").ok_or_else(|| format!("{} served {page:?}", entrance.name()))?)
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn routed(entrances: &[&str], routes: &Value) -> Value { json!({ "zone": { "externalZone": { "id": format!("zone:{HOST}") } }, "ingress": { "entrances": entrances }, "routes": routes }) }

fn resident(mounts: &Value) -> Value { json!({ "entry": ["tail", "-f", "/dev/null"], "mounts": mounts, "keep": { "stop": { "signal": "KILL" } } }) }

fn stating(mut machine: Value, place: &str, fields: &Value) -> Value {
    let stated = machine.pointer_mut(place).map(|held| with(held.take(), fields));
    machine.pointer_mut(place).into_iter().zip(stated).for_each(|(held, stated)| *held = stated);
    machine
}

pub(super) fn impatient(machine: Value) -> Value { stating(machine, "/connection", &json!({ "timeout": "3s" })) }

fn sized(machine: Value, cpus: u32) -> Value { stating(machine, "/capacity/incus.machine", &json!({ "cpus": cpus })) }

pub(super) fn till(sale: &str) -> Value {
    const TABLE: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 -c "create table if not exists sale (
        number bigint generated always as identity, timeline text not null default left(pg_walfile_name(pg_current_wal_lsn()), 8))""#;
    const SELL: &str = r#"exec /nix/store/*-perl-5*[0-9]/bin/perl -MIO::Socket::INET -e '
        my $listener = IO::Socket::INET->new(LocalPort => 8080, Listen => 64, ReuseAddr => 1) or die $!;
        $SIG{CHLD} = "IGNORE";
        while (my $client = $listener->accept) {
            next if fork;
            $SIG{CHLD} = "DEFAULT";
            defined <$client> or exit;
            while (<$client>) { last if /^\r?\n$/ }
            my $sale = `psql "\$ZIRBANA_DB_POOL_URL" -XAtqc "\$SALE"`;
            my $status = $? ? "503 Service Unavailable" : "200 OK";
            print $client "HTTP/1.1 $status\r\nConnection: close\r\nContent-Length: ", length($sale), "\r\n\r\n", $sale;
            exit;
        }'"#;
    let processes = json!({
        "migrate": { "entry": ["sh", "-c", TABLE], "run": "release" },
        "sell": { "entry": ["sh", "-c", SELL], "env": { "SALE": sale }, "port": 8080, "keep": { "ready": { "tcp": 8080 }, "stop": { "signal": "KILL" } } }
    });
    json!({ "id": "app:till", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "resources": { "db": { "postgres": {} } }, "processes": processes })
}

fn bookkeeper() -> Value {
    const WRITE: &str = r#"writer=$(cat /proc/sys/kernel/random/uuid)
        while :; do
            last=$(tail -n 1 /ledger/entries 2>/dev/null)
            echo "$((${last%%|*} + 1))|$writer" >>/ledger/entries
            sleep 0.1
        done"#;
    with(resident(&json!({ "/ledger": "volume:ledger" })), &json!({ "entry": ["sh", "-c", WRITE] }))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_host_without_power_starts_again_while_visitors_are_served_and_one_database_server_writes() -> Outcome {
    const SELL: &str = "app:till/process:sell";
    const SALE: &str = "insert into sale default values returning number, timeline";
    let shop = Deployment::on("power", ["north", "south", "west"]).await?.with_shared_state().await?;
    let incus = Incus::serve(&shop).await?;
    let private = |target: &str, name: &Value| with(json!({ "target": target, "visibility": "private" }), name);
    let place = [SERVE, SELL].map(|process| json!({ "workload": process, "replicas": 2 }));
    let environment = json!({
        "machines": shop.machines.each_ref().map(|machine| with(impatient(incus.declaration(machine, "adopt")), &json!({ "site": machine.name() }))).as_slice(),
        "networks": shop.networks(),
        "instances": [{ "id": "instance:ledger", "service": "postgres", "serves": ["app:till"], "standbys": { "count": 2, "synchronous": 1 } }],
        "place": place
    });
    let routes = json!([private(SERVE, &json!({})), private(SELL, &json!({ "subdomain": "till" }))]);
    shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering("page") })), till(SALE)]), &with(environment, &routed(&["machine:north", "machine:south", "machine:west"], &routes)))?;
    shop.converge().await?;
    for machine in &shop.machines {
        shop.install_controller(machine).await?;
    }

    let [former] = primaries(&shop).await.try_into().map_err(|found: Vec<_>| format!("{} servers of one database write", found.len()))?;
    let survivors = shop.machines.iter().filter(|machine| machine.name() != former.name()).collect_array::<2>().ok_or("two machines stay")?;
    let [entrance, _] = survivors;
    let moving = [copies(&[former], SERVE).await?, copies(&[former], SELL).await?].concat();
    assert_ne!(moving, [0, 0], "no copy runs on {}, so nothing has to move once it is lost", former.name());
    let sales = RefCell::new(Vec::new());
    let sell = async || -> Outcome {
        let sale = entrance.served(&format!("till.{HOST}")).await?.parse::<Entry>()?;
        sales.borrow_mut().push(sale);
        Ok(())
    };
    eventually(&sell).await?;

    let slow = incus.hold().await;
    let start = Pause::after(0);
    let _supplier = incus.intercept(&start.point, changes_power)?;
    let leader = shop.controllers().await?.leader;
    drop(former.interrupt(Outage::PowerLoss).await?);
    if leader.is_some_and(|leader| leader.as_ref() == former.name()) {
        shop.expire_claims().await?;
    }
    let visitors = async || -> Outcome {
        let (served, _) = tokio::join!(timeout(PATIENCE, eventually(async || page(entrance).await)), sell());
        served.map_err(|elapsed| format!("a visitor who tries again gets no page: {elapsed}"))??;
        Ok((!is_primary(former).await).ok_or("the server that lost its power writes again")?)
    };
    let recovering = async {
        let requested = timeout(UNATTENDED, start.during(pending::<!>())).await;
        requested.map_err(|elapsed| format!("nobody started the server again: {elapsed}\n{}", shop.controller_journals()))??.resume();
        let successor = primaries(&shop).await.into_iter().map(Machine::name).collect::<Vec<_>>();
        assert_eq!((condition(&shop, former.name()).await?.state, successor.len()), (State::Lost, 1), "a standby writes before the server may start: {successor:?}");
        let restored = eventually(async || {
            let running = [copies(&survivors, SERVE).await?, copies(&survivors, SELL).await?].map(|counts| counts.into_iter().sum::<usize>());
            Ok((running == [2, 2]).ok_or_else(|| format!("{running:?} copies run beside the lost machine"))?)
        });
        restored.await.map_err(|error| format!("{error}\n{}", shop.controller_journals()))?;
        let sold = sales.borrow().len();
        eventually(async || Ok((sales.borrow().len() > sold).ok_or("nobody can buy while a machine is lost")?)).await?;
        assert_eq!(condition(&shop, former.name()).await?.state, State::Lost, "a deployment that has to leave the lost machine out");
        shop.converge().await.map_err(|error| format!("a deployment while a machine is lost: {error}"))?;
        drop(slow);
        until(&shop, former.name(), |condition| condition.state == State::Active).await?;
        Ok::<_, Box<dyn Error>>(successor)
    };
    let successor = undisturbed(visitors, recovering).await?;

    page(former).await?;
    eventually(&sell).await?;
    let writing = primaries(&shop).await;
    assert_eq!(writing.iter().map(|machine| machine.name()).collect::<Vec<_>>(), successor, "the former writer follows its successor");
    let writer = writing.first().ok_or("no database server writes")?;
    let followed = async || {
        let followers = writer.query("postgres", "select count(*) from pg_stat_replication where state = 'streaming'").await?;
        Ok((followers == "2").ok_or_else(|| format!("{followers} standbys follow the writer"))?)
    };
    eventually(followed).await?;
    let recorded = entries(&writer.query("till_db", "select number, timeline from sale order by number").await?)?;
    let sold = sales.take();
    assert!(sold.is_sorted_by(|one, next| one.number < next.number), "a visitor saw one writer at a time: {sold:?}");
    assert_eq!(writers(&recorded), ["00000001", "00000002"], "each writer wrote on a timeline of its own, one after the other");
    let [sold, recorded] = [sold, recorded].map(BTreeSet::from_iter);
    assert_eq!(&sold - &recorded, BTreeSet::new(), "no sale a visitor was told of is lost");

    until(&shop, former.name(), |condition| condition.state == State::Active && condition.stage.is_none()).await?;
    let everywhere = shop.machines.each_ref();
    let running = [copies(&everywhere, SERVE).await?, copies(&everywhere, SELL).await?].map(|counts| counts.into_iter().sum::<usize>());
    let plan: Plan = shop.answer(&["plan", "production"]).await?;
    assert_eq!((running, plan.interruptions(), plan.failures.as_slice()), ([2, 2], BTreeMap::new(), &[][..]), "every machine has the active release, and none a copy too many");
    Ok(())
}

#[tokio::test]
async fn a_host_cut_off_from_its_peers_is_the_only_writer_until_its_supplier_has_switched_it_off() -> Outcome {
    const WRITE: &str = "app:books/process:write";
    const TWO_HEARTBEATS: usize = 200;
    let shop = Deployment::on("cut-off", ["north", "south", "files"]).await?.with_shared_state().await?;
    let [north, south, files] = &shop.machines;
    files.export(LEDGER)?;
    let incus = Incus::serve(&shop).await?;
    let define = |place: &Value| {
        let machines = [north.declaration(), south.declaration(), incus.order("web")].map(impatient);
        let environment = json!({
            "machines": machines,
            "sharedFilesystems": [{ "id": "shared-filesystem:books", "source": { "nfsExport": { "location": format!("{}:{LEDGER}", files.address()) } } }],
            "volumes": [{ "id": "volume:ledger", "storage": "shared-filesystem:books" }],
            "recovery": { "after": "1m" },
            "place": place
        });
        shop.define(&json!([app("books", &json!({}), &json!({ "write": bookkeeper() }))]), &environment)
    };
    define(&json!([{ "workload": WRITE, "on": "machine:web" }]))?;
    shop.converge().await?;
    define(&json!([]))?;
    shop.converge().await?;
    for machine in [north, south] {
        shop.install_controller(machine).await?;
    }

    let written = async || -> Outcome<Vec<Entry>> { entries(&files.exec(&["find", LEDGER, "-name", "entries", "-exec", "cat", "{}", ";"])?) };
    let former = shop.machine(incus.server("web")?)?;
    assert_eq!(copies(&[&former, north, south], WRITE).await?, [1, 0, 0], "a writer whose volume one machine has stays there");
    let slow = incus.hold().await;
    let switching = Pause::after(0);
    let _supplier = incus.intercept(&switching.point, changes_power)?;
    let outage = former.interrupt(Outage::Partition(vec![north.address().into(), south.address().into()])).await?;
    let accepted = timeout(UNATTENDED, switching.during(pending::<!>())).await;
    accepted.map_err(|elapsed| format!("nobody switched the server off: {elapsed}\n{}", shop.controller_journals()))??.resume();
    let accepted = written().await?.len();
    eventually(async || Ok((written().await?.len() > accepted + TWO_HEARTBEATS).ok_or("the host that is cut off stopped writing")?)).await?;
    let elsewhere = copies(&[north, south], WRITE).await?;
    assert_eq!((elsewhere, writers(&written().await?).len(), former.system.is_running()?), (vec![0, 0], 1, true), "its supplier accepted the request and has not switched it off yet");
    drop(slow);
    until(&shop, "web", |condition| condition.stage.as_deref() == Some("starting")).await?;
    eventually(async || Ok(former.system.is_running()?.ok_or("nobody started the server again")?)).await?;
    outage.end().await?;

    let returned = until(&shop, "web", |condition| condition.state == State::Active).await?;
    let continued = written().await?.len();
    eventually(async || Ok((written().await?.len() > continued).ok_or("nobody writes any more")?)).await?;
    let (ledger, server) = (written().await?, incus.server("web")?);
    let numbers = ledger.iter().map(|entry| entry.number).collect::<Vec<_>>();
    assert_eq!(numbers, (1..).take(ledger.len()).collect::<Vec<_>>(), "each entry follows the one its writer read last");
    let turns = writers(&ledger);
    assert!(turns.len() > 1 && turns.iter().all_unique(), "each writer began after the last entry of the one before, and none came back: {turns:?}");
    assert_eq!(server.container, former.system.container, "a volume for one machine waits for its server, which starts again");
    assert_eq!((copies(&[&former, north, south], WRITE).await?, returned.fences), (vec![1, 0, 0], BTreeMap::new()), "the writer goes on where its volume is");
    Ok(())
}

#[tokio::test]
async fn servers_nobody_may_cut_run_on_until_they_answer_or_a_person_vouches_for_them() -> Outcome {
    let shop = Deployment::on("spared", ["guest", "rented", "scratch"]).await?;
    let [guest, rented, scratch] = &shop.machines;
    let incus = Incus::serve(&shop).await?;
    incus.configure("scratch", &json!({ "ephemeral": true })).await?;
    let processes = json!({ "guest": resident(&json!({})), "rented": resident(&json!({})), "scratch": resident(&json!({ "/drafts": "volume:drafts" })) });
    let machines = [guest.declaration(), incus.declaration(rented, "existing"), incus.declaration(scratch, "adopt")].map(impatient);
    let place = ["guest", "rented", "scratch"].map(|name| json!({ "workload": format!("app:notes/process:{name}"), "on": format!("machine:{name}") }));
    let environment = json!({ "machines": machines, "volumes": [{ "id": "volume:drafts" }], "place": place });
    shop.define(&json!([app("notes", &json!({}), &processes)]), &environment)?;
    shop.converge().await?;

    let powered = Failpoint::off();
    let _supplier = incus.intercept(&powered, changes_power)?;
    let before = [rented.components().await?, scratch.components().await?];
    let outage = guest.interrupt(Outage::PowerLoss).await?;
    let silent = join_all([rented, scratch].map(|machine| machine.interrupt(Outage::Partition(vec![shop.network.gateway().into()])))).await.into_iter().collect::<io::Result<Vec<_>>>()?;
    let fence = |machine: &str, word: &[&str]| shop.engine(&[&["machine", "fence", "production", machine, "--json"][..], word].concat()).output();
    let fencing = join_all([fence("machine:guest", &["--off"]), fence("machine:rented", &[]), fence("machine:scratch", &[])]);
    let told = |output: io::Result<Output>| {
        let Output { status, stdout, .. } = output?;
        Ok((ExitCode::try_from(status)?, read::<Report>(&stdout)?))
    };
    let held_up = timeout(WITHIN, fencing).await?.into_iter().map(told).collect::<Outcome<Vec<_>>>()?;
    let conditions = held_up.iter().flat_map(|(code, report)| report.machines.values().map(move |condition| (*code, condition))).collect::<Vec<_>>();
    let stages = conditions.iter().map(|(code, condition)| (*code, condition.state, condition.stage.as_deref(), condition.requires_action)).collect::<Vec<_>>();
    let want = ["starting", "fencing", "fencing"].map(|stage| (ExitCode::Unavailable, State::Lost, Some(stage), true));
    assert_eq!(stages, want, "a word of a person proves that a server is off, and each command says that somebody has to act: {held_up:?}");
    let erased = conditions.last().map(|(_, condition)| *condition);
    assert!(erased.iter().flat_map(|condition| &condition.waiting).any(|waiting| waiting.reason.contains("volume:drafts")), "the data a cut would erase is named: {erased:?}");
    assert_eq!((powered.calls(), [rented.components().await?, scratch.components().await?]), (0, before), "nobody touched the power of a server that runs");

    outage.end().await?;
    join_all(silent.into_iter().map(Interrupted::end)).await.into_iter().collect::<io::Result<()>>()?;
    let returned = async |machine: &str| eventually(async || shop.answer::<Report>(&["machine", "return", "production", machine]).await).await;
    let reports = join_all(["machine:guest", "machine:rented", "machine:scratch"].map(returned)).await.into_iter().collect::<Outcome<Vec<_>>>()?;
    let states = reports.iter().flat_map(|report| report.machines.values()).map(|condition| condition.state).collect::<Vec<_>>();
    let running = [copies(&[guest], "app:notes/process:guest").await?, copies(&[rented], "app:notes/process:rented").await?, copies(&[scratch], "app:notes/process:scratch").await?].concat();
    assert_eq!((states, running, powered.calls()), (vec![State::Active; 3], vec![1; 3], 0), "a machine that answers again is in service: {reports:?}");
    Ok(())
}

#[tokio::test]
async fn work_leaves_a_drained_machine_and_comes_back_without_a_failed_request() -> Outcome {
    const AGENT: &str = "app:web/process:agent";
    const DRAFTS: &str = "app:web/process:drafts";
    let shop = Deployment::on("drained", ["edge", "web", "spare"]).await?;
    let [edge, web, spare] = &shop.machines;
    let incus = Incus::serve(&shop).await?;
    let processes = json!({ "serve": answering("page"), "agent": resident(&json!({})), "drafts": resident(&json!({ "/drafts": "volume:drafts" })) });
    let environment = json!({
        "machines": [edge.declaration(), incus.declaration(web, "adopt"), spare.declaration()],
        "networks": shop.networks(),
        "volumes": [{ "id": "volume:drafts" }],
        "place": [{ "workload": SERVE, "on": ["machine:web", "machine:spare"], "replicas": 2 }, { "workload": AGENT, "replicas": "each" }, { "workload": DRAFTS, "on": "machine:web" }]
    });
    shop.define(&json!([app("web", &json!({}), &processes)]), &with(environment, &routed(&["machine:edge"], &json!([{ "target": SERVE, "visibility": "private" }]))))?;
    shop.converge().await?;

    let machine = async |arguments: &[&str]| -> Outcome<(State, Option<String>)> {
        let report: Report = shop.answer(&[&["machine"][..], arguments].concat()).await?;
        let condition = report.machines.into_values().exactly_one().map_err(|found| format!("a command on one machine reports {}", found.count()))?;
        Ok((condition.state, condition.stage))
    };
    let running = async |machines: &[&Machine]| -> Outcome<[Vec<usize>; 3]> { Ok([copies(machines, SERVE).await?, copies(machines, AGENT).await?, copies(machines, DRAFTS).await?]) };
    let everywhere = [edge, web, spare];
    assert_eq!(running(&everywhere).await?, [vec![0, 1, 1], vec![1, 1, 1], vec![0, 1, 0]]);
    let moving = async {
        let drained = (State::Cordoned, Some("drained".to_owned()));
        assert_eq!(machine(&["drain", "production", "machine:web"]).await?, drained);
        assert_eq!(running(&everywhere).await?, [vec![0, 0, 2], vec![1, 0, 1], vec![0, 1, 0]], "copies move, and what needs data of the machine stays with it");
        shop.converge().await?;
        assert_eq!(running(&everywhere).await?, [vec![0, 0, 2], vec![1, 0, 1], vec![0, 1, 0]], "another deployment brings nothing back");
        assert_eq!(machine(&["drain", "production", "machine:web", "--off"]).await?, (State::Off, Some("drained".to_owned())));
        drop(shop.apply().await?);
        assert_eq!((web.system.is_running()?, running(&[edge, spare]).await?), (false, [vec![0, 2], vec![1, 1], vec![0, 0]]), "its server is off, and another deployment leaves it so");
        assert_eq!(machine(&["return", "production", "machine:web"]).await?, (State::Active, None));
        Ok::<_, Box<dyn Error>>(running(&everywhere).await?.map(|counts| counts.into_iter().sum::<usize>()))
    };
    assert_eq!(undisturbed(async || page(edge).await, moving).await?, [2, 3, 1], "every copy is back, and none too many");
    assert_eq!(copies(&[web], AGENT).await?, [1], "the machine takes work again");
    Ok(())
}

#[tokio::test]
async fn a_machine_serves_on_until_its_new_server_answers_and_when_its_supplier_refuses_the_order() -> Outcome {
    let shop = Deployment::on("succeeded", ["edge", "spare"]).await?;
    let [edge, spare] = &shop.machines;
    let incus = Incus::serve(&shop).await?;
    let subnet = shop.network.subnet().to_string();
    let define = |web: &Value| {
        let environment = json!({
            "machines": [edge.declaration(), web, spare.declaration()],
            "networks": [{ "id": "network:office", "blocks": [&subnet], "subnets": [{ "cidr": &subnet, "machines": ["machine:edge", "machine:web", "machine:spare"] }] }],
            "place": [{ "workload": SERVE, "on": ["machine:web", "machine:spare"], "replicas": 2 }]
        });
        shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering("page") }))]), &with(environment, &routed(&["machine:edge"], &json!([{ "target": SERVE, "visibility": "private" }]))))
    };
    define(&incus.order("web"))?;
    shop.converge().await?;
    let former = shop.machine(incus.server("web")?)?;
    let serving = async |web: &Machine| copies(&[edge, web, spare], SERVE).await;
    assert_eq!(serving(&former).await?, [0, 1, 1]);
    let replace = async || -> Outcome<Output> { Ok(timeout(WITHIN, shop.engine(&["machine", "replace", "production", "machine:web", "--apply", "--json"]).output()).await??) };

    let mut unavailable = incus.order("web");
    unavailable["capacity"]["incus.machine"]["launch"]["image"] = json!("withdrawn");
    define(&unavailable)?;
    let refused = undisturbed(async || page(edge).await, replace()).await?;
    let kept = condition(&shop, "web").await?;
    assert!(!refused.status.success() && format!("{refused:?}").contains("withdrawn"), "the command names what its supplier refused: {refused:?}");
    assert_eq!(
        (kept.state, kept.stage, incus.server("web")?.container, serving(&former).await?),
        (State::Active, None, former.system.container.clone(), vec![0, 1, 1]),
        "nothing of the machine changed"
    );

    define(&incus.order("web"))?;
    let ordering = Pause::after(0);
    let supplier = incus.intercept(&ordering.point, |method, uri| method == Method::POST && uri.path().ends_with("/instances"))?;
    let replacing = async {
        let mut replacing = pin!(replace());
        let ordered = ordering.during(&mut replacing).await.map_err(|unreached| unreached.to_string())?;
        let meanwhile = (condition(&shop, "web").await?, serving(&former).await?);
        assert_eq!((meanwhile.0.state, meanwhile.0.stage.as_deref(), meanwhile.1), (State::Active, Some("ordering"), vec![0, 1, 1]), "the former server works on while the new one is ordered");
        ordered.resume();
        succeeded(replacing.await?)
    };
    undisturbed(async || page(edge).await, replacing).await?;
    drop(supplier);
    let server = shop.machine(incus.server("web")?)?;
    assert_ne!(server.system.container, former.system.container, "the former server is given back");
    assert_eq!((condition(&shop, "web").await?.state, serving(&server).await?), (State::Active, vec![0, 1, 1]), "the new server has the work of the machine");
    Ok(())
}

#[tokio::test]
async fn one_apply_resizes_every_machine_in_turn_without_a_failed_request_and_brings_back_the_one_its_supplier_refuses() -> Outcome {
    const DRAFTS: &str = "app:web/process:drafts";
    let shop = Deployment::on("resized", ["edge", "web", "spare"]).await?;
    let [edge, web, spare] = &shop.machines;
    let incus = Incus::serve(&shop).await?;
    let processes = json!({ "serve": answering("page"), "drafts": resident(&json!({ "/drafts": "volume:drafts" })) });
    let define = |cpus: u32| {
        let environment = json!({
            "machines": [edge.declaration(), sized(incus.declaration(web, "adopt"), cpus), sized(incus.declaration(spare, "adopt"), cpus)],
            "networks": shop.networks(),
            "volumes": [{ "id": "volume:drafts" }],
            "place": [{ "workload": SERVE, "on": ["machine:web", "machine:spare"], "replicas": 2 }, { "workload": DRAFTS, "on": "machine:web" }]
        });
        let routes = json!([{ "target": SERVE, "visibility": "private" }]);
        shop.define(&json!([app("web", &json!({}), &processes)]), &with(environment, &routed(&["machine:edge"], &routes)))
    };
    let apply = async || -> Outcome<support::Report> {
        let applied = timeout(UNATTENDED, shop.engine(&["apply", "--json", "production"]).envs(internet()).output()).await;
        support::Report::read(&applied.map_err(|elapsed| format!("the machines are not resized: {elapsed}"))??)
    };
    let running = async || -> Outcome<(usize, Vec<usize>)> { Ok((copies(&[web, spare], SERVE).await?.into_iter().sum(), copies(&[web, spare], DRAFTS).await?)) };
    define(1)?;
    shop.converge().await?;

    define(2)?;
    let plan = shop.plan().await?;
    let notes = plan.pointer("/notes").and_then(Value::as_array).ok_or("the plan has no notes")?;
    let resized = notes.iter().filter(|note| note["kind"] == "resizedMachine").cloned().collect::<Vec<_>>();
    let want = json!([
        { "kind": "resizedMachine", "machine": "machine:web", "follows": null, "alone": [DRAFTS] },
        { "kind": "resizedMachine", "machine": "machine:spare", "follows": "machine:web", "alone": [] }
    ]);
    assert_eq!(json!(resized), want, "the plan says who leaves when, and what is down with it: {plan}");
    let visitors = async || -> Outcome {
        page(edge).await?;
        Ok((web.system.is_running()? || spare.system.is_running()?).ok_or("both machines are off at once")?)
    };
    undisturbed(&visitors, async { apply().await?.whole() }).await?;
    let settled: Plan = shop.answer(&["plan", "production"]).await?;
    assert_eq!((settled.interruptions(), running().await?), (BTreeMap::new(), (2, vec![1, 0])), "both servers have their new size, and all work is back");

    define(Incus::LARGEST + 1)?;
    let refused = undisturbed(&visitors, apply()).await?;
    let withheld = refused.withheld.keys().map(String::as_str).collect::<Vec<_>>();
    assert_matches!((refused.failures.as_slice(), withheld.as_slice()), ([failure], ["machine:spare"]) if failure.starts_with("machine:web") && failure.contains("former size"), "{refused:?}");
    let states = [condition(&shop, "web").await?.state, condition(&shop, "spare").await?.state];
    assert_eq!((states, running().await?), ([State::Active; 2], (2, vec![1, 0])), "a machine whose new size is refused works on, and no other leaves for it: {refused:?}");
    Ok(())
}

#[tokio::test]
async fn a_new_server_waits_for_each_volume_without_an_archive_until_a_person_gives_it_up() -> Outcome {
    const WORK: &str = "app:web/process:work";
    let shop = Deployment::on("abandoned", ["edge"]).await?;
    let [edge] = &shop.machines;
    let incus = Incus::serve(&shop).await?;
    let environment = json!({
        "machines": [edge.declaration(), incus.order("web")],
        "volumes": [{ "id": "volume:cache" }, { "id": "volume:drafts" }],
        "place": [{ "workload": WORK, "on": "machine:web" }]
    });
    shop.define(&json!([app("web", &json!({}), &json!({ "work": resident(&json!({ "/cache": "volume:cache", "/drafts": "volume:drafts" })) }))]), &environment)?;
    shop.converge().await?;
    let former = shop.machine(incus.server("web")?)?;
    run_in(&former, WORK, "echo kept | tee /cache/mark /drafts/mark").await?;
    incus.lose("web").await?;

    let orders = Fault::CrashAfter.at(0);
    let supplier = incus.intercept(&orders, |method, uri| method == Method::POST && uri.path().ends_with("/instances"))?;
    let replace = async |abandoned: &[&str]| -> Outcome<Output> {
        let abandoned = abandoned.iter().flat_map(|volume| ["--abandon", volume]).collect::<Vec<_>>();
        Ok(timeout(WITHIN, shop.engine(&[&["machine", "replace", "production", "machine:web", "--apply", "--json"][..], &abandoned].concat()).output()).await??)
    };
    let refused = [replace(&[]).await?, replace(&["volume:cache"]).await?];
    assert_eq!((refused.each_ref().map(|output| ExitCode::try_from(output.status)), orders.calls()), ([Ok(ExitCode::DataErr), Ok(ExitCode::DataErr)], 0), "nobody gave up the drafts: {refused:?}");

    let interrupted = orders.run(replace(&["volume:cache", "volume:drafts"])).await.transpose()?;
    assert_eq!((interrupted, orders.calls()), (None, 1), "the engine ends once the former volumes are forgotten and the server is ordered");
    drop(supplier);
    succeeded(replace(&[]).await?)?;
    let server = shop.machine(incus.server("web")?)?;
    let left = run_in(&server, WORK, "ls -A /cache /drafts").await?;
    assert_eq!((condition(&shop, "web").await?.state, left.as_str()), (State::Active, "/cache:\n\n/drafts:"), "one new server, on which the work begins with empty volumes");
    Ok(())
}

#[tokio::test]
async fn a_new_server_starts_released_images_alone_and_an_app_that_lost_its_own_keeps_no_other_down() -> Outcome {
    const ALONE: &str = "app:alone/process:work";
    const BESIDE: &str = "app:beside/process:work";
    const SHARED: &str = "app:shared/process:work";
    let shop = Deployment::on("image-sent", ["edge"]).await?;
    let [edge] = &shop.machines;
    let incus = Incus::serve(&shop).await?;
    let commit = |version: &str| {
        let (recipe, folders) = (format!("FROM {BUSYBOX}\nCOPY version /version\n"), ["alone", "shared"]);
        let files = folders.iter().flat_map(|folder| [(format!("{folder}/Dockerfile"), recipe.clone()), (format!("{folder}/version"), format!("{version} {folder}"))]).collect::<Vec<_>>();
        committed(shop.author.path(), &files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect::<Vec<_>>(), &[])
    };
    let work = |name: &str| app(name, &json!({}), &json!({ "work": resident(&json!({})) }));
    let built = |name: &str| with(work(name), &json!({ "source": { "dockerfile": { "path": format!("{name}/Dockerfile") } } }));
    let environment = json!({
        "machines": [edge.declaration(), incus.order("web")],
        "place": [{ "workload": ALONE, "on": "machine:web" }, { "workload": BESIDE, "on": "machine:web" }, { "workload": SHARED, "replicas": "each" }]
    });
    shop.define(&json!([built("alone"), work("beside"), built("shared")]), &environment)?;
    commit("released")?;
    shop.converge().await?;
    let before = edge.components().await?;

    incus.lose("web").await?;
    commit("edited")?;
    let replaced = timeout(WITHIN, shop.engine(&["machine", "replace", "production", "machine:web", "--apply", "--json"]).output()).await??;
    let returned: Condition = read(&replaced.stdout).map_err(|error| format!("the command does not say how the machine is: {error}, {replaced:?}"))?;
    assert_eq!((ExitCode::try_from(replaced.status), returned.requires_action), (Ok(ExitCode::Unavailable), true), "somebody has to bring the released files or apply: {replaced:?}");
    assert!(returned.waiting.iter().any(|waiting| waiting.reason.contains("app:alone")), "the app that does not run is named: {returned:?}");
    let server = shop.machine(incus.server("web")?)?;
    let running = [copies(&[&server], ALONE).await?, copies(&[&server], BESIDE).await?, copies(&[&server], SHARED).await?].concat();
    assert_eq!((returned.state, running), (State::Active, vec![0, 1, 1]), "the new server works without the app nobody has an image of: {returned:?}");
    assert_eq!(run_in(&server, SHARED, "cat /version").await?, "released shared", "the image comes from the machine that still runs it");

    commit("released")?;
    let complete: Report = shop.answer(&["machine", "return", "production", "machine:web"]).await?;
    assert!(complete.machines.values().all(|condition| !condition.requires_action), "nothing is left for anybody to do: {complete:?}");
    assert_eq!(run_in(&server, ALONE, "cat /version").await?, "released alone", "its files are those of the release again");
    assert_eq!(edge.components().await?, before, "the machine that was there all along restarts nothing");
    Ok(())
}
