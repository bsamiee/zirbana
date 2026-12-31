use core::error::Error;
use core::time::Duration;
use std::collections::BTreeSet;

use jiff::Timestamp;
use rustix::process::Signal;
use sysexits::ExitCode;
use zirbana::daemon::HostDuty;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::reference::{Address, Kind, Segment};
use zirbana_accounts_tests::Outcome;
use zirbana_backup_tests::ArchiveStore;
use zirbana_declarations::{Binding, Environment, Replicas, ResourceKind, app, backups, environment, image, instance, override_, place, postgres, volume};
use zirbana_deployment::continuity::recovery::data::Restored;
use zirbana_deployment::host::progress::{Phase, Progress};
use zirbana_deployment::requests::machines::{Replacement, SelectedArchive, SelectedSource};
use zirbana_deployment::state::availability::Availability;
use zirbana_deployment::state::work::continuity::{DataChange, Restoration, RestoreScope, RestoreStage};
use zirbana_docker_tests::{Call, Outage, engine_socket, events_during};
use zirbana_faults::Fault;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::{login, sqlstate};
use zirbana_state::Scope;
use zirbana_state_tests::holder;

use super::backups::is_replaced;
use super::continuity::{continuous, recoverable};
use super::lost_machines::{REPLACE, till, until};
use crate::support::deployment::Deployment;
use crate::support::fixtures::eventually;
use crate::support::machines::Machine;
use crate::support::programs::{idle, idle_container, tenant};
use crate::support::services::{database_server, recorded_port};
use crate::support::stores::{Tenant, bucket_of, holding};
use crate::support::suppliers::Incus;
use crate::support::{BUSYBOX, Invocation, WITHIN, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const MARKS: &str = "select string_agg(timeline, ',' order by number) from sale";

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn programs(machine: &Machine) -> Outcome<BTreeSet<Address>> {
    let components = machine.components().await?;
    Ok(components.into_keys().filter(|address| matches!(address.segments(), [Segment::App(_) | Segment::Container(_), ..])).collect())
}

async fn sell<const MACHINES: usize>(shop: &Deployment<MACHINES>, stored: &ArchiveStore, production: Environment) -> Outcome {
    let till = till("insert into sale default values returning number");
    let production = production.instances(instance(ResourceKind::Postgres, "ledger").serves(&till)).backup(continuous(stored));
    shop.deploy(&shop.backend().apps(&till).environments(production)).await
}

async fn back_up<const MACHINES: usize>(shop: &Deployment<MACHINES>, on: &Machine) -> Outcome<BTreeSet<Address>> {
    shop.perform(on, HostDuty::BaseBackup)?;
    recoverable(shop, |interval| interval.is_current).await?;
    programs(on).await
}

async fn mistaken<const MACHINES: usize>(shop: &Deployment<MACHINES>, on: &Machine) -> Outcome<String> {
    const MISTAKE: &str = "insert into sale (timeline) values ('before');
        select to_json(clock_timestamp()) #>> '{}';
        insert into sale (timeline) values ('after');
        create role intruder";
    let instant = on.query("till_db", MISTAKE).await?.parse::<Timestamp>()?;
    on.query("postgres", "select pg_switch_wal()").await?;
    recoverable(shop, |interval| (interval.from..=interval.until).contains(&instant)).await?;
    Ok(instant.to_string())
}

async fn cut<const MACHINES: usize>(shop: &Deployment<MACHINES>, instant: &str) -> Outcome {
    let claim = shop.store.open(&literal!(Name, "production"), Scope::write(["operation/instance:ledger"]), &holder("another command")).await?;
    let mut returning = shop.restore(&["ledger", "--at", instant]).start()?;
    let exchanging = eventually(async || {
        let state = shop.state().await?;
        let mut stages = state.records.values().filter_map(|record| record.open()?.receipt_of::<Restoration>());
        Ok(stages.any(|stage| matches!(stage, RestoreStage::Resuming { .. })).ok_or("the return has not reached its exchange")?)
    });
    returning.until(exchanging).await??;
    returning.signal_worker(Signal::KILL)?;
    returning.ended(WITHIN).await?;
    Ok(claim.release().await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn programs_of_a_lost_machine_wait_for_all_their_data_and_a_second_loss_in_between_loses_nothing_archived() -> Outcome {
    const DRAFTS: &str = "volume:drafts";
    const MARK: &str = "cat /data/mark";
    let (shop, stored) = Deployment::on("recovered", []).await?.with_archives().await?;
    let incus = Incus::serve(&shop).await?;
    let (drafts, pages, desk) = (volume("drafts"), volume("pages"), app("desk", image(BUSYBOX)).resources("db", postgres()).processes("serve", idle()));
    let editor = idle_container("editor").mounts("/data", &drafts);
    let production = environment("production").machines(incus.ordered("web", Incus::IMAGE)).volumes(&drafts).containers(&editor).backup(backups(bucket_of(&stored)));
    let site = tenant("web").processes("publish", idle().mounts("/drafts", &drafts).mounts("/data", &pages));
    let declare = |version: &str| {
        let site = site.clone().env("VERSION", version);
        let (rows, shared) = (instance(ResourceKind::Postgres, "rows").serves([&site, &desk]), override_(&desk).resources("db", Binding::existing("web_db")));
        shop.declare(&shop.backend().apps([&site, &desk]).environments(production.clone().volumes(&pages).instances(rows).overrides(shared)))
    };
    let replaced = async || -> Outcome<(usize, Machine)> {
        incus.lose("web").await?;
        let waiting = shop.answer::<Replacement>(REPLACE).await?.archives.len();
        Ok((waiting, shop.machine(incus.server("web")?)?))
    };

    declare("released")?;
    shop.converge().await?;
    let first = shop.machine(incus.server("web")?)?;
    let data = Tenant::recorded(&shop.state().await?, "web")?.through(&first).await?;
    data.write("archived").await?;
    for program in [editor.address(), site.address()] {
        first.inside(program, "echo archived >/data/mark").await?;
    }
    shop.back_up(&[]).await?;
    data.write("lost").await?;
    first.inside(editor.address(), "echo lost >/data/mark").await?;

    let (waiting, second) = replaced().await?;
    assert_eq!((waiting, programs(&second).await?), (5, BTreeSet::new()), "nothing starts on an empty disk");
    let reviewed = shop.review_restore(&[]).await?;
    assert_eq!((&reviewed.scope, reviewed.entries.len()), (&RestoreScope::MachineRecovery, 5), "a database, keys, a bucket and two volumes: {reviewed:?}");
    shop.restore(&[DRAFTS]).text().await?;
    assert_eq!((programs(&second).await?, second.inside(editor.address(), MARK).await?.as_str()), (BTreeSet::from([editor.address().parse()?]), "archived"), "the app needs more than the drafts");
    second.inside(editor.address(), "echo revised >/data/mark").await?;

    shop.declare(&shop.backend().environments(&production))?;
    let (_, dropped) = second.changes(shop.engine(&["apply", "production"]).refused(ExitCode::DataErr)).await?;
    declare("released")?;
    let (_, overwritten) = second.changes(shop.replay().refused(ExitCode::DataErr)).await?;
    assert_eq!([dropped, overwritten], [Vec::<String>::new(), Vec::new()], "data that waits keeps its declaration, and the first review its age");
    assert_eq!(second.inside(editor.address(), MARK).await?, "revised");
    shop.back_up(&[]).await?;

    let (waiting, third) = replaced().await?;
    assert_eq!((waiting, programs(&third).await?), (1, BTreeSet::new()), "the drafts alone were back, and the other four still wait");
    let (_, overwritten) = third.changes(shop.replay().refused(ExitCode::DataErr)).await?;
    assert_eq!(overwritten, Vec::<String>::new(), "the first review would bring back the drafts from before they were revised");
    declare("edited")?;
    let reviewed = shop.review_restore(&[]).await?;
    let applied = shop.replay().args(["--json", "--progress", "json"]).within(WITHIN).await?;
    let progress = str::from_utf8(&applied.stderr)?.lines().map(|line| read::<Progress>(line.as_bytes())).collect::<Result<Vec<_>, _>>()?;
    succeeded(applied)?;
    let bucket = reviewed.entries.iter().find_map(|entry| if let DataChange::Bucket { restore } = &entry.change { Some((entry.owners.first()?, restore.conditions())) } else { None });
    let [Progress::BucketRestore { address, conditions }, events @ ..] = progress.as_slice() else { return Err(format!("the run states no conditions of its bucket: {progress:?}").into()) };
    assert_eq!(Some((address, conditions)), bucket);
    let events = events.iter().filter_map(|event| if let Progress::RunEvent { event, .. } = event { Some(event) } else { None }).collect::<Vec<_>>();
    let started = |is_chosen: &dyn Fn(&Address) -> bool| events.iter().position(|event| matches!(event.phase, Phase::Started { .. }) && is_chosen(&event.address));
    let completed = |address: &Address| events.iter().position(|event| matches!(event.phase, Phase::Completed) && event.address == *address);
    let (container, drafts) = (editor.address().parse::<Address>()?, DRAFTS.parse::<Address>()?);
    let (process, editing) = (started(&|address| address.kind() == Kind::Process), started(&|address| *address == container));
    let returned = reviewed.entries.iter().filter_map(|entry| entry.owners.first()).map(completed).collect::<Vec<_>>();
    assert!(process.is_some() && returned.iter().all(|returned| returned.is_some() && *returned < process), "an app started before its data was there: {progress:?}");
    assert!(editing.is_some() && completed(&drafts).is_some_and(|returned| Some(returned) < editing), "the container started before its drafts were there: {progress:?}");

    let data = Tenant::recorded(&shop.state().await?, "web")?.through(&third).await?;
    assert_eq!(data.read().await?, holding(["archived"; 3]), "what was archived before the first loss");
    assert_eq!(
        (programs(&third).await?.len(), third.inside(site.address(), "cat /drafts/mark /data/mark && echo $VERSION").await?.as_str()),
        (3, "revised\narchived\nreleased"),
        "the release that ran, although its definition was edited since, with the newest archive of each volume"
    );
    Ok(())
}

#[tokio::test]
async fn a_whole_server_returns_to_the_moment_before_a_mistake_and_after_the_loss_of_its_machine_to_the_last_sale_or_the_moment_asked_for() -> Outcome {
    const LAST: &str = "select to_json(clock_timestamp()) #>> '{}'; insert into sale (timeline) values ('last')";
    let engine = format!("unix://{}", engine_socket()?.display());
    let (shop, stored) = Deployment::on("returned", []).await?.with_credentials([("DOCKER_HOST", engine.as_str())]).with_archives().await?;
    let incus = Incus::serve(&shop).await?;
    sell(&shop, &stored, environment("production").machines(incus.ordered("web", Incus::IMAGE))).await?;
    let first = shop.machine(incus.server("web")?)?;
    let selling = back_up(&shop, &first).await?;

    let at = mistaken(&shop, &first).await?;
    let until = (Timestamp::now() + Duration::from_secs(45)).to_string();
    let Restored { restoration, retained, .. } = shop.engine(&["backup", "restore", "production", "ledger", "--at", &at, "--keep-until", &until, "--apply"]).recorded().await?;
    let [former] = retained.as_slice() else { return Err(format!("one folder with the former data: {retained:?}").into()) };
    let intruders = first.query("postgres", "select count(*) from pg_roles where rolname = 'intruder'").await?;
    assert_eq!(
        (first.query("till_db", MARKS).await?.as_str(), intruders.as_str(), programs(&first).await?),
        ("before", "0", selling.clone()),
        "the server is as it was at {at}, with its roles, and the app sells again"
    );
    let folder = format!("(pg_stat_file('{}', true)).isdir", former.location);
    first.holds("postgres", &format!("{folder} is not null")).await.map_err(|failure| format!("the data from before stays until its time is over: {failure}"))?;
    eventually(async || shop.engine(&["backup", "forget", "production", &restoration.id.to_string(), "--apply"]).text().await).await?;
    first.holds("postgres", &format!("{folder} is null")).await?;

    let last = first.query("till_db", LAST).await?.parse::<Timestamp>()?;
    first.query("postgres", "select pg_switch_wal()").await?;
    recoverable(&shop, |interval| interval.until >= last).await?;
    incus.lose("web").await?;
    let Replacement { archives, .. } = shop.answer(REPLACE).await?;
    let second = shop.machine(incus.server("web")?)?;
    assert_eq!((archives.len(), programs(&second).await?), (1, BTreeSet::new()), "the app waits for its database: {archives:?}");
    shop.restore(&[]).text().await?;
    assert_eq!((second.query("till_db", MARKS).await?.as_str(), programs(&second).await?), ("before,last", selling), "no copy of the database was ever made: {archives:?}");

    let selling = back_up(&shop, &second).await?;
    let at = mistaken(&shop, &second).await?;
    shop.back_up(&[]).await?;
    cut(&shop, &at).await?;
    incus.lose("web").await?;
    let Replacement { archives, .. } = shop.answer(&["machine", "replace", "production", "machine:web"]).await?;
    let previewed = archives.into_iter().map(|SelectedArchive { source, .. }| if let SelectedSource::Continuous { until, .. } = source { until.to_string() } else { source.to_string() });
    assert_eq!(previewed.collect::<Vec<_>>(), [at], "the preview names the instant of the open return and not the archive made after the mistake");
    shop.engine(REPLACE).text().await?;
    shop.restore(&[]).text().await?;
    let third = shop.machine(incus.server("web")?)?;
    assert_eq!((third.query("till_db", MARKS).await?.as_str(), programs(&third).await?), ("before,last,before", selling), "the new server serves that instant");
    Ok(())
}

#[tokio::test]
async fn a_whole_server_serves_its_recovered_data_when_the_command_or_the_machine_dies_before_the_exchange() -> Outcome {
    let (shop, stored) = Deployment::start("exchanged").await?.with_archives().await?;
    let [web] = &shop.machines;
    sell(&shop, &stored, shop.production()).await?;
    let selling = back_up(&shop, web).await?;

    let at = mistaken(&shop, web).await?;
    cut(&shop, &at).await?;
    shop.restore(&["ledger", "--at", &at]).text().await?;
    assert_eq!((web.query("till_db", MARKS).await?.as_str(), programs(web).await?), ("before", selling.clone()), "the repeated command goes on where the first one died");

    let at = mistaken(&shop, web).await?;
    cut(&shop, &at).await?;
    let outage = web.interrupt(Outage::PowerLoss).await?;
    let fenced = shop.engine(&["machine", "fence", "production", "machine:web", "--off"]).within(WITHIN).await?;
    let promised = shop.restore(&["ledger", "--at", &at]).within(WITHIN).await?;
    outage.end().await?;
    eventually(async || shop.engine(&["machine", "return", "production", "machine:web"]).text().await).await?;
    assert_eq!(
        (web.query("till_db", MARKS).await?.as_str(), programs(web).await?),
        ("before,before", selling),
        "the machine came back to other data than was promised: {promised:?}, after {fenced:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_restore_gives_each_copy_a_new_login_and_ends_the_one_of_a_copy_on_a_lost_machine_which_docker_starts_again_at_its_next_boot() -> Outcome {
    let (shop, stored) = Deployment::on("booting", ["north", "south"]).await?.with_archives().await?;
    let [north, south] = &shop.machines;
    let desk = app("desk", image(BUSYBOX)).resources("db", postgres()).processes("write", idle());
    let (rows, write) = (instance(ResourceKind::Postgres, "rows").serves(&desk), desk.select("write").address());
    let places = [place(&rows).on(north), place(&desk).replicas(Replicas::each())];
    shop.deploy(&shop.backend().apps(&desk).environments(shop.production().networks(shop.office()).instances(&rows).place(places).backup(backups(bucket_of(&stored))))).await?;
    north.query("desk_db", "CREATE TABLE kept AS SELECT 'archived' AS word").await?;
    shop.back_up(&[]).await?;
    north.query("desk_db", "INSERT INTO kept VALUES ('later')").await?;

    let copies = async || -> Outcome<[String; 2]> { Ok([north.copy(&write).await?, south.copy(&write).await?]) };
    let [here, there] = copies().await?;
    let (restoring, at_north) = events_during(&north.docker, events_during(&south.docker, shop.restore(&[]).text())).await?;
    let (restored, at_south) = restoring?;
    restored?;
    let [next_here, next_there] = copies().await?;
    assert!(is_replaced(&at_north, &here, &next_here) && is_replaced(&at_south, &there, &next_there), "each machine gives its copy up and gets a new one: {at_north:?}, {at_south:?}");
    let (kept, state) = (north.query("desk_db", "SELECT word FROM kept").await?, shop.state().await?);
    let serving = state.replicas.get(&write.parse::<Address>()?).map(|replicas| replicas.serving().count());
    assert_eq!((kept.as_str(), serving), ("archived", Some(2)), "both copies serve the restored rows, and the state names them: {:?}", state.replicas);

    let held = async |on: &Machine| -> Outcome<[String; 2]> { Ok([on.inside(&write, "printenv ZIRBANA_DB_USER").await?, on.inside(&write, "printenv ZIRBANA_DB_PASSWORD").await?]) };
    let signs_in = async |[user, password]: &[String; 2]| -> Outcome<Option<String>> {
        let port = north.forward(recorded_port(database_server(&shop.state().await?)?, PORT)?).await?;
        Ok(sqlstate(login(port, user, &password.clone().into(), "desk_db").await)?)
    };
    let former = held(south).await?;
    assert_eq!(signs_in(&former).await?, None, "the copy on the machine that is about to fail");
    let outage = south.interrupt(Outage::PowerLoss).await?;
    let fenced = shop.engine(&["machine", "fence", "production", "machine:south", "--off"]).within(WITHIN).await?;
    shop.restore(&[]).text().await?;
    assert_eq!(signs_in(&former).await?.as_deref(), Some("28P01"), "Docker starts the former copy with this login before the engine reaches the machine: {fenced:?}");
    let current = held(north).await?;
    assert_eq!((current == former, signs_in(&current).await?), (false, None), "the copy that the restore started again");

    outage.end().await?;
    eventually(async || shop.engine(&["machine", "return", "production", "machine:south"]).text().await).await?;
    assert_eq!(held(south).await?, current, "a machine in service gets the present login");
    Ok(())
}

#[tokio::test]
async fn a_restore_whose_program_and_machine_died_ends_by_itself_and_writers_elsewhere_run_again() -> Outcome {
    let (shop, stored) = Deployment::on("bereft", ["north", "south", "west"]).await?.with_shared_state().await?.with_archives().await?;
    let ([north, south, west], incus) = (&shop.machines, Incus::serve(&shop).await?);
    let desk = app("desk", image(BUSYBOX)).resources("db", postgres()).processes("write", idle());
    let rows = instance(ResourceKind::Postgres, "rows").serves(&desk);
    let production = environment("production").machines(shop.machines.each_ref().map(|machine| incus.adopted(machine))).networks(shop.office()).instances(&rows);
    let production = production.place([place(&rows).on(north), place(&desk).on(south)]);
    let declare = |production: Environment| shop.declare(&shop.backend().apps(&desk).environments(production));
    declare(production.clone())?;
    shop.converge().await?;
    for machine in [south, west] {
        shop.install_controller(machine).await?;
    }
    declare(production.backup(backups(bucket_of(&stored))))?;
    shop.back_up(&[]).await?;

    south.kill_worker(&mut shop.restore(&[]), &Fault::CrashAfter.at(0), Call::is_stop).await?;
    let writer = async || Ok::<_, Box<dyn Error>>(south.newest(&desk.address()).await?);
    assert_eq!(writer().await?, None, "the writer waits for its database");
    let _slow = incus.hold().await;
    drop(north.interrupt(Outage::PowerLoss).await?);
    shop.expire_claims().await?;
    until(&shop, "north", |status| matches!(status.availability, Availability::Lost { .. })).await?;
    shop.until(WITHIN, writer, Option::is_some).await.map(drop).map_err(|failure| format!("nobody started the writer again: {failure}").into())
}
