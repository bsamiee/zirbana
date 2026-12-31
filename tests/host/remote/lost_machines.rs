use core::assert_matches;
use core::cell::RefCell;
use core::convert::identity;
use core::error::Error;
use core::future::pending;
use core::str::FromStr;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::join_all;
use futures::{StreamExt, stream};
use hyper::Method;
use itertools::Itertools;
use serde::Deserialize;
use serde_json::json;
use sysexits::ExitCode;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_code_hosts_tests::committed;
use zirbana_declarations::{
    App, AutomaticRecovery, Process, ProcessRun, Ready, Replicas, ResourceKind, Standbys, Visibility, Volume, app, backups, dockerfile, environment, external_zone, image, ingress, instance, place,
    postgres, route, shared_filesystem, volume,
};
use zirbana_deployment::plan::notes::Note;
use zirbana_deployment::releases;
use zirbana_deployment::requests::machines::{MachineReport, MachineStatus, Replacement};
use zirbana_deployment::state::availability::Availability;
use zirbana_docker_tests::{Call, Outage};
use zirbana_faults::{Failpoint, Fault, Pause};
use zirbana_placement::catalog::ServiceEngine;

use crate::support::deployment::{APPLY, Deployment, HOST};
use crate::support::fixtures::{eventually, undisturbed};
use crate::support::machines::{EXPORTS, Machine, copies};
use crate::support::programs::{httpd, idle, idle_container, kill_on_stop, site};
use crate::support::stores::bucket_of;
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Invocation, Variant, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const UNATTENDED: Duration = Duration::from_mins(4);

pub(super) const STARTED: &str = "select pg_postmaster_start_time()";

pub(super) const FOLLOWED: &str = "count(*) = 2 from pg_stat_replication where state = 'streaming'";

pub(super) const REPLACE: &[&str] = &["machine", "replace", "production", "machine:web", "--apply"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Resumed {
    applied: releases::Outcome,
}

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

// --- [WRITERS]

fn entries(text: &str) -> Outcome<Vec<Entry>> { text.lines().map(str::parse).collect() }

fn writers(entries: &[Entry]) -> Vec<&str> { entries.iter().map(|entry| entry.writer.as_str()).dedup().collect() }

async fn is_primary(machine: &Machine) -> bool { machine.query("postgres", "select pg_is_in_recovery()").await.is_ok_and(|answer| answer == "f") }

pub(super) async fn primaries<const MACHINES: usize>(shop: &Deployment<MACHINES>) -> Vec<&Machine> {
    stream::iter(&shop.machines).filter_map(async |machine| is_primary(machine).await.then_some(machine)).collect().await
}

// --- [MACHINES]

fn changes_power(call: &Call) -> bool { matches!(call, Call::Other { method: Method::PUT, path } if path.ends_with("/state")) }

fn orders(call: &Call) -> bool { matches!(call, Call::Other { method: Method::POST, path } if path.ends_with("/instances")) }

fn only(report: MachineReport) -> Outcome<MachineStatus> { Ok(report.machines.into_values().exactly_one().map_err(|found| format!("a command on one machine reports {}", found.count()))?) }

async fn status<const MACHINES: usize>(shop: &Deployment<MACHINES>, machine: &str) -> Outcome<MachineStatus> {
    let report = shop.answer::<MachineReport>(&["machine", "status", "production"]).await?;
    let found = report.machines.into_iter().find(|(id, _)| id.name().as_ref() == machine);
    Ok(found.ok_or_else(|| format!("no {machine} is reported"))?.1)
}

pub(super) async fn until<const MACHINES: usize>(shop: &Deployment<MACHINES>, machine: &str, is_reached: impl Fn(&MachineStatus) -> bool) -> Outcome<MachineStatus> {
    shop.until(UNATTENDED, async || status(shop, machine).await, is_reached).await
}

async fn requested<const MACHINES: usize>(shop: &Deployment<MACHINES>, change: Pause) -> Outcome {
    let requested = timeout(UNATTENDED, change.during(pending::<!>())).await;
    requested.map_err(|elapsed| format!("nobody asked the supplier for another state of the server: {elapsed}\n{}", shop.controller_journals()))??.resume();
    Ok(())
}

pub(super) async fn take_down<const MACHINES: usize>(shop: &Deployment<MACHINES>, machine: &Machine, outage: Outage) -> Outcome {
    let leader = shop.controllers().await?.leader;
    drop(machine.interrupt(outage).await?);
    if leader.is_some_and(|leader| leader.as_ref() == machine.name()) {
        shop.expire_claims().await?;
    }
    Ok(())
}

// --- [PROGRAMS]

async fn page(entrance: &Machine) -> Outcome {
    let page = entrance.served(HOST).await?;
    Ok((page == "page").ok_or_else(|| format!("{} served {page:?}", entrance.name()))?)
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) fn till(sale: &str) -> App {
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
    let sell = Process::new().entry(["sh", "-c", SELL]).env("SALE", sale).port(8080).keep(kill_on_stop().ready(Ready::tcp(8080)));
    let migrate = Process::new().entry(["sh", "-c", TABLE]).run(ProcessRun::release());
    app("till", image(ServiceEngine::Postgres.image().to_string())).resources("db", postgres()).processes("migrate", migrate).processes("sell", sell)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_host_without_power_starts_again_while_visitors_are_served_and_one_database_server_writes() -> Outcome {
    const SALE: &str = "insert into sale default values returning number, timeline";
    const PATIENCE: Duration = Duration::from_secs(15);
    let shop = Deployment::on("power", ["north", "south", "west"]).await?.with_shared_state().await?;
    let incus = Incus::serve(&shop).await?;
    let (web, till) = (site("web", "page"), till(SALE));
    let (serve, sell) = (web.select("web"), till.select("sell"));
    let ledger = instance(ResourceKind::Postgres, "ledger").serves(&till).standbys(Standbys::new(2).synchronous(1));
    let machines = shop.machines.each_ref().map(|machine| incus.adopted(machine).site(machine.name()));
    let production = environment("production").machines(machines).networks(shop.office()).zone(external_zone(HOST)).ingress(ingress(&shop.machines)).instances(ledger);
    let routes = [route(&serve), route(&sell).subdomain("till")].map(|route| route.visibility(Visibility::Private));
    let production = production.routes(routes).place([&serve, &sell].map(|program| place(program).replicas(2)));
    shop.deploy(&shop.backend().apps([&web, &till]).environments(production)).await?;
    for machine in &shop.machines {
        shop.install_controller(machine).await?;
    }

    let [former] = primaries(&shop).await.try_into().map_err(|found: Vec<_>| format!("{} servers of one database write", found.len()))?;
    let survivors = shop.machines.iter().filter(|machine| machine.name() != former.name()).collect_array::<2>().ok_or("two machines stay")?;
    let [entrance, other] = survivors;
    let running =
        async |machines: &[&Machine]| -> Outcome<[usize; 2]> { Ok([copies(machines, &serve.address()).await?, copies(machines, &sell.address()).await?].map(|counts| counts.into_iter().sum())) };
    let started = async || -> Outcome<[String; 2]> { Ok([entrance.query("postgres", STARTED).await?, other.query("postgres", STARTED).await?]) };
    let members = started().await?;
    assert_ne!(running(&[former]).await?, [0, 0], "no copy runs on {}, so nothing has to move once it is lost", former.name());
    let sales = RefCell::new(Vec::new());
    let buy = async || -> Outcome {
        let sale = entrance.served(&format!("till.{HOST}")).await?.parse::<Entry>()?;
        sales.borrow_mut().push(sale);
        Ok(())
    };
    eventually(&buy).await?;

    let (slow, start) = (incus.hold().await, Pause::after(0));
    let _supplier = incus.intercept(&start.point, changes_power)?;
    take_down(&shop, former, Outage::PowerLoss).await?;
    let visitors = async || -> Outcome {
        let (served, _) = tokio::join!(timeout(PATIENCE, eventually(async || page(entrance).await)), buy());
        served.map_err(|elapsed| format!("a visitor who tries again gets no page: {elapsed}"))??;
        Ok((!is_primary(former).await).ok_or("the server that lost its power writes again")?)
    };
    let is_lost = async || -> Outcome<bool> { Ok(matches!(status(&shop, former.name()).await?.availability, Availability::Lost { .. })) };
    let recovering = async {
        requested(&shop, start).await?;
        let successor = primaries(&shop).await.into_iter().map(Machine::name).collect_vec();
        assert_eq!((is_lost().await?, successor.len()), (true, 1), "a standby writes before the server may start: {successor:?}");
        shop.until(WITHIN, async || running(&survivors).await, |running| *running == [2, 2]).await.map_err(|error| format!("copies beside the lost machine: {error}"))?;
        let sold = sales.borrow().len();
        eventually(async || Ok((sales.borrow().len() > sold).ok_or("nobody can buy while a machine is lost")?)).await?;
        assert!(is_lost().await?, "a deployment that has to leave the lost machine out");
        shop.converge().await.map_err(|error| format!("a deployment while a machine is lost: {error}"))?;
        drop(slow);
        until(&shop, former.name(), |status| status.availability == Availability::Active).await?;
        Ok::<_, Box<dyn Error>>(successor)
    };
    let successor = undisturbed(visitors, recovering).await?;

    page(former).await?;
    eventually(&buy).await?;
    let writing = primaries(&shop).await;
    assert_eq!(writing.iter().map(|machine| machine.name()).collect_vec(), successor, "the former writer follows its successor");
    let writer = writing.first().ok_or("no database server writes")?;
    writer.until("postgres", FOLLOWED).await?;
    let recorded = entries(&writer.query("till_db", "select number, timeline from sale order by number").await?)?;
    let sold = sales.take();
    assert!(sold.is_sorted_by(|one, next| one.number < next.number), "a visitor saw one writer at a time: {sold:?}");
    assert_eq!(writers(&recorded), ["00000001", "00000002"], "each writer wrote on a timeline of its own, one after the other");
    let [sold, recorded] = [sold, recorded].map(BTreeSet::from_iter);
    assert_eq!(&sold - &recorded, BTreeSet::new(), "no sale a visitor was told of is lost");

    until(&shop, former.name(), |status| status.availability == Availability::Active && status.stage.is_none()).await?;
    let plan = shop.review().await?;
    assert_eq!((running(&shop.machines.each_ref()).await?, plan.interruptions()), ([2, 2], BTreeMap::new()), "every machine has the active release, and none a copy too many");
    assert_eq!(started().await?, members, "the servers that stayed ran through all of it");
    Ok(())
}

#[tokio::test]
async fn a_host_cut_off_from_its_peers_is_the_only_writer_until_its_supplier_has_switched_it_off() -> Outcome {
    const TWO_HEARTBEATS: usize = 200;
    const WRITE: &str = r#"writer=$(cat /proc/sys/kernel/random/uuid)
        while :; do
            last=$(tail -n 1 /ledger/entries 2>/dev/null)
            echo "$((${last%%|*} + 1))|$writer" >>/ledger/entries
            sleep 0.1
        done"#;
    let shop = Deployment::on("cut-off", ["north", "south", "files"]).await?.with_shared_state().await?;
    let ([north, south, files], incus) = (&shop.machines, Incus::serve(&shop).await?);
    let (shared, web) = (shared_filesystem("books", files.export("/books")?), incus.ordered("web", Incus::IMAGE));
    let ledger = volume("ledger").storage(&shared);
    let books = app("books", image(BUSYBOX)).processes("write", Process::new().entry(["sh", "-c", WRITE]).mounts("/ledger", &ledger).keep(kill_on_stop()));
    let production = environment("production").machines([&north.impatient(), &south.impatient(), &web]).shared_filesystems(&shared).volumes(&ledger).recovery(AutomaticRecovery::new().after("1m"));
    for production in [production.clone().place(place(&books).on(&web)), production] {
        shop.deploy(&shop.backend().apps(&books).environments(production)).await?;
    }
    for machine in [north, south] {
        shop.install_controller(machine).await?;
    }

    let written = async || entries(&files.exec(&["find", EXPORTS, "-name", "entries", "-exec", "cat", "{}", ";"])?);
    let goes_on = async |entries: usize| {
        let written_before = written().await?.len();
        eventually(async || Ok((written().await?.len() > written_before + entries).ok_or("the writer stopped")?)).await
    };
    let former = shop.machine(incus.server("web")?)?;
    let writing = async || copies(&[&former, north, south], &books.address()).await;
    assert_eq!(writing().await?, [1, 0, 0], "a writer whose volume one machine has stays there");
    let (slow, switching) = (incus.hold().await, Pause::after(0));
    let _supplier = incus.intercept(&switching.point, changes_power)?;
    let outage = former.interrupt(Outage::Partition(vec![north.address().into(), south.address().into()])).await?;
    requested(&shop, switching).await?;
    goes_on(TWO_HEARTBEATS).await?;
    assert_eq!((writing().await?, writers(&written().await?).len(), former.system.is_running()?), (vec![1, 0, 0], 1, true), "its supplier accepted the request and has not switched it off yet");
    drop(slow);
    until(&shop, "web", |status| status.stage.as_deref() == Some("starting")).await?;
    eventually(async || Ok(former.system.is_running()?.ok_or("nobody started the server again")?)).await?;
    outage.end().await?;

    let returned = until(&shop, "web", |status| status.availability == Availability::Active).await?;
    goes_on(0).await?;
    let ledger = written().await?;
    let numbers = ledger.iter().map(|entry| entry.number).collect_vec();
    assert_eq!(numbers, (1..).take(ledger.len()).collect_vec(), "each entry follows the one its writer read last");
    let turns = writers(&ledger);
    assert!(turns.len() > 1 && turns.iter().all_unique(), "each writer began after the last entry of the one before, and none came back: {turns:?}");
    assert_eq!(incus.server("web")?.container, former.system.container, "a volume for one machine waits for its server, which starts again");
    assert_eq!((writing().await?, returned.fences), (vec![1, 0, 0], BTreeMap::new()), "the writer goes on where its volume is");
    Ok(())
}

#[tokio::test]
async fn servers_nobody_may_cut_run_on_until_they_answer_or_a_person_vouches_for_them() -> Outcome {
    let shop = Deployment::on("spared", ["guest", "rented", "scratch"]).await?;
    let ([guest, rented, scratch], incus) = (&shop.machines, Incus::serve(&shop).await?);
    incus.configure("scratch", &json!({ "ephemeral": true }))?;
    let drafts = volume("drafts");
    let notes = app("notes", image(BUSYBOX)).processes("guest", idle()).processes("rented", idle()).processes("scratch", idle().mounts("/drafts", &drafts));
    let production = environment("production").machines([guest.impatient(), rented.supplied(incus.capacity()).existing("rented"), incus.adopted(scratch)]).volumes(&drafts);
    let production = production.place(shop.machines.each_ref().map(|machine| place(notes.select(machine.name())).on(machine)));
    shop.deploy(&shop.backend().apps(&notes).environments(production)).await?;

    let powered = Failpoint::off();
    let _supplier = incus.intercept(&powered, changes_power)?;
    let before = [rented.components().await?, scratch.components().await?];
    let outage = guest.interrupt(Outage::PowerLoss).await?;
    let silence = || Outage::Partition(vec![shop.network.gateway().into()]);
    let silent = [rented.interrupt(silence()).await?, scratch.interrupt(silence()).await?];
    let fence = async |machine: &str, word: &[&str]| -> Outcome<(ExitCode, MachineStatus)> {
        let (exit, report) = shop.engine(&[&["machine", "fence", "production", machine][..], word].concat()).answered().await?;
        Ok((exit, only(report)?))
    };
    let fenced = <[_; 3]>::from(tokio::join!(fence("machine:guest", &["--off"]), fence("machine:rented", &[]), fence("machine:scratch", &[]))).try_map(identity)?;
    let stages = fenced.each_ref().map(|(exit, status)| (*exit, matches!(status.availability, Availability::Lost { .. }), status.stage.as_deref(), status.requires_action));
    let want = ["starting", "fencing", "fencing"].map(|stage| (ExitCode::Unavailable, true, Some(stage), true));
    assert_eq!(stages, want, "a word of a person proves that a server is off, and each command says that somebody has to act: {fenced:?}");
    let [.., (_, erased)] = &fenced;
    assert!(erased.waiting.as_ref().is_some_and(|waiting| waiting.reason.contains("volume:drafts")), "the data a cut would erase is named: {erased:?}");
    assert_eq!((powered.calls(), [rented.components().await?, scratch.components().await?]), (0, before), "nobody touched the power of a server that runs");

    outage.end().await?;
    for silence in silent {
        silence.end().await?;
    }
    let returned = join_all(shop.machines.each_ref().map(async |machine| {
        let status = eventually(async || only(shop.answer(&["machine", "return", "production", &machine.handle().address()]).await?)).await?;
        Ok((status.availability, copies(&[machine], &notes.select(machine.name()).address()).await?))
    }));
    let returned = returned.await.into_iter().collect::<Outcome<Vec<_>>>()?;
    assert_eq!((returned, powered.calls()), (vec![(Availability::Active, vec![1]); 3], 0), "a machine that answers again is in service");
    Ok(())
}

#[tokio::test]
async fn work_leaves_a_machine_for_a_drain_and_for_a_new_size_without_a_failed_request_and_a_refused_size_moves_nobody() -> Outcome {
    let shop = Deployment::on("drained", ["edge", "web", "spare"]).await?;
    let ([edge, web, spare], incus) = (&shop.machines, Incus::serve(&shop).await?);
    let drafts = volume("drafts");
    let writing = Process::new().entry(["sh", "-c", "test ! -e /drafts/broken && exec tail -f /dev/null"]).mounts("/drafts", &drafts).keep(kill_on_stop());
    let programs = app("web", image(BUSYBOX)).processes("serve", httpd("page").port(8080)).processes("agent", idle()).processes("drafts", writing);
    let [serve, agent, writer] = ["serve", "agent", "drafts"].map(|name| programs.select(name));
    let declaring = |cpus: u32| {
        let sized = [web, spare].map(|machine| machine.supplied(incus.capacity().cpus(cpus)).adopt(machine.name()));
        let production = environment("production").machines(edge.impatient()).machines(sized).networks(shop.office()).zone(external_zone(HOST)).ingress(ingress(edge)).volumes(&drafts);
        let places = [place(&serve).on([web, spare]).replicas(2), place(&agent).replicas(Replicas::each()), place(&writer).on(web)];
        shop.backend().apps(&programs).environments(production.routes(route(&serve).visibility(Visibility::Private)).place(places))
    };
    shop.deploy(&declaring(1)).await?;

    let machine = async |arguments: &[&str]| only(shop.answer(&[&["machine"][..], arguments].concat()).await?);
    let running = async |machines: &[&Machine]| -> Outcome<[Vec<usize>; 3]> {
        Ok([copies(machines, &serve.address()).await?, copies(machines, &agent.address()).await?, copies(machines, &writer.address()).await?])
    };
    let whole = async |machines: &[&Machine]| -> Outcome<_> {
        let [served, attended, written] = running(machines).await?;
        Ok((served.iter().sum::<usize>(), attended, written))
    };
    let everywhere = [edge, web, spare];
    assert_eq!(running(&everywhere).await?, [vec![0, 1, 1], vec![1, 1, 1], vec![0, 1, 0]]);
    let moving = async {
        assert_matches!(machine(&["drain", "production", "machine:web"]).await?, MachineStatus { availability: Availability::Cordoned { .. }, stage: Some(stage), .. } if stage == "drained");
        assert_eq!(running(&everywhere).await?, [vec![0, 0, 2], vec![1, 0, 1], vec![0, 1, 0]], "copies move, and what needs data of the machine stays with it");
        shop.converge().await?;
        assert_eq!(running(&everywhere).await?, [vec![0, 0, 2], vec![1, 0, 1], vec![0, 1, 0]], "another deployment brings nothing back");
        web.inside(writer.address(), "touch /drafts/broken").await?;
        assert_matches!(machine(&["drain", "production", "machine:web", "--off"]).await?, MachineStatus { availability: Availability::Off { .. }, stage: Some(stage), .. } if stage == "drained");
        drop(shop.apply().await?);
        assert_eq!((web.system.is_running()?, running(&[edge, spare]).await?), (false, [vec![0, 2], vec![1, 1], vec![0, 0]]), "its server is off, and another deployment leaves it so");
        let stuck = shop.engine(&["machine", "return", "production", "machine:web"]).env("ZIRBANA_TIMEOUT", "30s").within(WITHIN).await?;
        assert!(!stuck.status.success(), "a return is over although a program of the machine does not start: {stuck:?}");
        let drained = machine(&["drain", "production", "machine:web"]).await?;
        assert_matches!(drained, MachineStatus { availability: Availability::Cordoned { .. }, stage: Some(stage), .. } if stage == "drained", "a drain after a return that never ended");
        web.exec(&["find", "/var/lib/docker/volumes", "-name", "broken", "-delete"])?;
        assert_matches!(machine(&["return", "production", "machine:web"]).await?, MachineStatus { availability: Availability::Active, stage: None, .. });
        whole(&everywhere).await
    };
    assert_eq!(undisturbed(async || page(edge).await, moving).await?, (2, vec![1, 1, 1], vec![0, 1, 0]), "every copy is back, and none too many");

    shop.declare(&declaring(2))?;
    let plan = shop.review().await?;
    let resized = plan.notes.iter().filter(|note| matches!(note, Note::ResizedMachine { .. })).cloned().collect_vec();
    let [first, second] = ["machine:web", "machine:spare"].try_map(str::parse::<Address>)?;
    let want = [Note::ResizedMachine { machine: first.clone(), follows: None, alone: BTreeSet::from([writer.address().parse()?]) }, Note::ResizedMachine {
        machine: second,
        follows: Some(first),
        alone: BTreeSet::new(),
    }];
    assert_eq!(resized, want, "the plan says who leaves when, and what is down with it");
    let visitors = async || -> Outcome {
        page(edge).await?;
        Ok((web.system.is_running()? || spare.system.is_running()?).ok_or("both machines are off at once")?)
    };
    let resize = async || shop.applied(&mut shop.engine(APPLY), UNATTENDED).await;
    undisturbed(&visitors, async { resize().await?.whole() }).await?;
    let settled = shop.review().await?;
    assert_eq!((settled.interruptions(), whole(&[web, spare]).await?), (BTreeMap::new(), (2, vec![1, 1], vec![1, 0])), "both servers have their new size, and all work is back");

    shop.declare(&declaring(Incus::LARGEST + 1))?;
    let refused = undisturbed(&visitors, resize()).await?;
    let [failure] = refused.failures().try_into().map_err(|failures: Vec<_>| format!("one machine is refused its size: {failures:?}"))?;
    assert!(failure.starts_with("machine:web") && failure.contains("former size"), "{failure}");
    let states = [status(&shop, "web").await?.availability, status(&shop, "spare").await?.availability];
    assert_eq!(
        (refused.withheld(), states, whole(&[web, spare]).await?),
        (BTreeSet::from(["machine:spare".to_owned()]), [Availability::Active, Availability::Active], (2, vec![1, 1], vec![1, 0])),
        "a machine whose new size is refused works on, and no other leaves for it: {refused:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_machine_serves_on_until_its_new_server_answers_and_when_its_supplier_refuses_the_order() -> Outcome {
    let shop = Deployment::on("succeeded", ["edge", "spare"]).await?;
    let ([edge, spare], incus) = (&shop.machines, Incus::serve(&shop).await?);
    let site = site("web", "page");
    let declaring = |image: &str| {
        let web = incus.ordered("web", image);
        let machines = [&edge.impatient(), &web, &spare.impatient()];
        let production = environment("production").machines(machines).networks(shop.office_of(machines)).zone(external_zone(HOST)).ingress(ingress(edge));
        shop.backend().apps(&site).environments(production.routes(route(&site).visibility(Visibility::Private)).place(place(&site).on([&web, &spare.handle()]).replicas(2)))
    };
    shop.deploy(&declaring(Incus::IMAGE)).await?;
    let former = shop.machine(incus.server("web")?)?;
    let serving = async |web: &Machine| copies(&[edge, web, spare], &site.address()).await;
    assert_eq!(serving(&former).await?, [0, 1, 1]);

    shop.declare(&declaring("withdrawn"))?;
    let refused = undisturbed(async || page(edge).await, shop.engine(REPLACE).within(WITHIN)).await?;
    assert!(!refused.status.success() && format!("{refused:?}").contains("withdrawn"), "the command names what its supplier refused: {refused:?}");
    let kept = status(&shop, "web").await?;
    assert_eq!(
        (kept.availability, kept.stage, incus.server("web")?.container, serving(&former).await?),
        (Availability::Active, None, former.system.container.clone(), vec![0, 1, 1]),
        "nothing of the machine changed"
    );

    shop.declare(&declaring(Incus::IMAGE))?;
    let ordering = Pause::after(0);
    let supplier = incus.intercept(&ordering.point, orders)?;
    let replacing = async {
        let mut replacing = shop.engine(REPLACE).start()?;
        let ordered = replacing.paused(ordering).await?;
        let meanwhile = status(&shop, "web").await?;
        assert_eq!(
            (meanwhile.availability, meanwhile.stage.as_deref(), serving(&former).await?),
            (Availability::Active, Some("ordering"), vec![0, 1, 1]),
            "the former server works on while the new one is ordered"
        );
        ordered.resume();
        replacing.text().await
    };
    undisturbed(async || page(edge).await, replacing).await?;
    drop(supplier);
    let server = shop.machine(incus.server("web")?)?;
    assert_ne!(server.system.container, former.system.container, "the former server is given back");
    assert_eq!((status(&shop, "web").await?.availability, serving(&server).await?), (Availability::Active, vec![0, 1, 1]), "the new server has the work of the machine");
    Ok(())
}

#[tokio::test]
async fn a_new_server_starts_released_images_alone_and_waits_for_each_volume_that_nobody_gave_up_and_an_app_that_lost_its_image_keeps_no_other_down() -> Outcome {
    const SAYS: &str = "cat /data/mark /version";
    let (shop, stored) = Deployment::on("image-sent", ["edge"]).await?.with_archives().await?;
    let ([edge], incus) = (&shop.machines, Incus::serve(&shop).await?);
    let commit = |version: &str, apps: &[&str]| {
        let recipe = format!("FROM {BUSYBOX}\nCOPY version /version\n");
        let files = apps.iter().flat_map(|app| [(format!("{app}/Dockerfile"), recipe.clone()), (format!("{app}/version"), format!("{version} {app}"))]).collect_vec();
        committed(shop.root.path(), &files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect_vec(), &[])
    };
    let built = |name: &str| app(name, dockerfile(format!("{name}/Dockerfile")));
    let (web, volumes) = (incus.ordered("web", Incus::IMAGE), ["pages", "drafts", "cache", "logs"].map(volume));
    let [pages, drafts, cache, logs] = &volumes;
    let apps = [built("alone"), app("beside", image(BUSYBOX)), built("shared")].map(|app| app.processes("work", idle()));
    let ([alone, beside, shared], desk) = (&apps, built("desk").processes("work", idle().mounts("/data", pages)));
    let editor = idle_container("editor").mounts("/data", drafts).mounts("/cache", cache).mounts("/logs", logs);
    let production = environment("production").machines([&edge.impatient(), &web]).volumes(&volumes).containers(&editor).backup(backups(bucket_of(&stored)));
    let production = production.place([alone, &desk].map(|app| place(app).on(&web))).place([place(beside).on(&web), place(&editor).on(&web), place(shared).replicas(Replicas::each())]);
    shop.declare(&shop.backend().apps(&apps).apps(&desk).environments(production))?;
    commit("released", &["alone", "desk", "shared"])?;
    shop.converge().await?;
    let (before, former) = (edge.components().await?, shop.machine(incus.server("web")?)?);
    former.inside(editor.address(), "touch /cache/mark /logs/mark").await?;
    for (program, volume) in [(desk.address(), pages), (editor.address(), drafts)] {
        former.inside(program, "echo archived >/data/mark").await?;
        shop.back_up(&[&volume.address()]).await?;
    }

    incus.lose("web").await?;
    commit("edited", &["alone", "desk", "shared"])?;
    let order = Fault::CrashAfter.at(0);
    let supplier = incus.intercept(&order, orders)?;
    let replace = |abandoned: &[&Volume]| {
        let mut command = shop.engine(REPLACE);
        command.args(abandoned.iter().flat_map(|volume| ["--abandon".to_owned(), volume.address()]));
        command
    };
    replace(&[]).refused(ExitCode::DataErr).await?;
    replace(&[logs]).refused(ExitCode::DataErr).await?;
    assert_eq!(order.calls(), 0, "nobody gave up the cache");
    let interrupted = order.run(replace(&[cache, logs]).text()).await;
    assert_matches!(interrupted, None, "the engine ends once the former volumes are forgotten and the server is ordered");
    drop(supplier);
    let (exit, replaced) = replace(&[]).answered::<Replacement>().await?;
    let waiting = replaced.status.waiting.as_ref().is_some_and(|waiting| waiting.reason.contains(&alone.address()));
    assert_eq!((exit, replaced.status.requires_action, waiting), (ExitCode::Unavailable, true, true), "somebody has to bring the released files or apply, for the app that is named: {replaced:?}");
    let server = shop.machine(incus.server("web")?)?;
    let running = server.addresses().await?;
    let is_running = |program: String| running.iter().any(|address| address.starts_with(&program));
    let programs = [alone.address(), beside.address(), shared.address(), desk.address(), editor.address()].map(is_running);
    assert_eq!(
        (&replaced.status.availability, programs),
        (&Availability::Active, [false, true, true, false, false]),
        "the one new server works without the app nobody has an image of and without those that wait for a volume with an archive: {replaced:?}"
    );
    assert_eq!(server.inside(shared.address(), "cat /version").await?, "released shared", "the image comes from the machine that still runs it");

    let (exit, Variant { value: Resumed { applied } }) = shop.restore(&[]).answered().await?;
    let failed = applied.unfinished.iter().filter(|(_, unfinished)| unfinished.try_as_failed_ref().is_some()).map(|(address, _)| address.root().to_string()).collect::<BTreeSet<_>>();
    assert_eq!((exit, failed), (ExitCode::DataErr, BTreeSet::from([desk.address()])), "nobody holds the image of one app, and the checkout has other files: {applied:?}");
    let left = server.inside(editor.address(), "cat /data/mark && ls -A /cache /logs").await?;
    assert_eq!((left.as_str(), server.newest(&desk.address()).await?), ("archived\n/cache:\n\n/logs:", None), "what needed no lost image begins with its archived volume and two empty ones");
    server.inside(editor.address(), "echo revised >/data/mark").await?;
    commit("released", &["desk"])?;
    shop.restore(&[]).text().await?;
    assert_eq!(server.inside(desk.address(), SAYS).await?, "archived\nreleased desk", "the files of the app are those of its release again");
    assert_eq!(server.inside(editor.address(), "cat /data/mark").await?, "revised", "a repeated restore puts no archive over newer data");

    commit("released", &["alone", "shared"])?;
    let complete = only(shop.answer(&["machine", "return", "production", "machine:web"]).await?)?;
    assert!(!complete.requires_action, "nothing is left for anybody to do: {complete:?}");
    assert_eq!(server.inside(alone.address(), "cat /version").await?, "released alone", "its files are those of the release again");
    assert_eq!(edge.components().await?, before, "the machine that was there all along restarts nothing");

    commit("edited", &["desk"])?;
    shop.converge().await?;
    assert_eq!(server.inside(desk.address(), SAYS).await?, "archived\nedited desk", "an apply releases what the checkout has, on the data that came back");
    Ok(())
}
