use core::{assert_matches, error::Error, future::poll_fn, iter, num::NonZero, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::join_all;
use nonempty_collections::{NEVec, nev};
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::TestRunner;
use proptest::{arbitrary::any, sample::select};
use rstest::rstest;
use tokio::time::timeout;
use zirbana_faults::abandoned;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_service_manager::plan::{Action, Difference};
use zirbana_service_manager::supervision::{Check, Restart, Scope, Start};
use zirbana_service_manager::{Control, ProcessState, Readiness, Service, ServiceError, ServiceId, ServiceManager};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;

use super::fixtures::{HOURLY, PARALLEL, PREFIX, actions, first, manager, sleeper};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(60);

const ENDING: &str = "/usr/bin/true";

const ENDED: &str = r#"manager=$1; shift; for unit do until test "$(systemctl "$manager" show --property=ActiveState --value "$unit")" = inactive; do sleep 0.05; done; done"#;

const MARK: &str = "/tmp/ready";

fn marked() -> Readiness {
    Readiness::Check { check: Check::Command(nev!["sh".to_owned(), "-c".to_owned(), format!("test -e {MARK} && sleep 6")]), within: Duration::from_mins(5), runner: Vec::new() }
}

fn service() -> impl Strategy<Value = Service> {
    let stated = (
        select(vec![("/usr/bin/sleep", "600"), (ENDING, "")]),
        select(Scope::ALL.to_vec()),
        select(vec![Start::Boot, Start::Login, Start::Manual]),
        select(vec![Restart::Never, Restart::OnFailure, Restart::Always]),
        select(vec![None, Some("example.web"), Some("elsewhere.absent")]),
        any::<bool>(),
        any::<bool>(),
    );
    stated.prop_map(|((program, argument), scope, start, restart, after, scheduled, environment)| Service {
        start,
        restart: if scheduled { Restart::Never } else { restart },
        after: after.map(str::to_owned).into_iter().collect(),
        schedule: scheduled.then_some(HOURLY),
        environment: environment.then(|| ("REGION".to_owned(), "west 1".to_owned())).into_iter().collect(),
        program: program.to_owned(),
        arguments: (!argument.is_empty()).then(|| argument.to_owned()).into_iter().collect(),
        ..sleeper("drawn", scope, "600")
    })
}

pub(super) async fn until_started(services: &ServiceManager, id: &ServiceId, changing: impl Future<Output = Result<(), NEVec<ServiceError>>>) -> Result<ProcessState, Box<dyn Error>> {
    let process = async || services.status(id.scope, &id.name).await.map(|status| status.unwrap_or_default().process);
    let former = process().await?;
    let started = async {
        loop {
            let current = process().await?;
            if matches!(current, ProcessState::Running { .. }) && current != former {
                break Ok::<_, ServiceError>(current);
            }
        }
    };
    tokio::select! {
        ended = changing => Err(format!("the change ended before its service was ready: {ended:?}").into()),
        running = timeout(DEADLINE, started) => running?.map_err(Into::into),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn whatever_was_applied_leaves_nothing_to_change() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    let client = Client::open(ClientConfig { max_sessions: NonZero::<usize>::MIN, ..container.options.clone() }).await?;
    let services = manager(Machine::from(client)).await?;
    let mut runner = TestRunner::deterministic();
    let drawn = proptest::collection::vec(service(), 40).new_tree(&mut runner).map_err(|reason| reason.to_string())?.current();
    let web = sleeper("web", Scope::System, "600");
    let wanted = drawn.into_iter().enumerate().map(|(turn, service)| Service { id: ServiceId::new(format!("{PREFIX}drawn-{turn}"), service.id.scope), ..service }).chain([web]).collect::<Vec<_>>();
    services.reconcile(PREFIX, &wanted, PARALLEL).await.map_err(first)?;
    let ending = |scope| {
        wanted
            .iter()
            .filter(move |service| service.id.scope == scope && service.program == ENDING && service.schedule.is_none() && service.restart != Restart::Always && service.start != Start::Manual)
    };
    for (scope, manager) in [(Scope::System, "--system"), (Scope::User, "--user")] {
        let units = iter::once(manager.to_owned()).chain(ending(scope).map(|service| format!("{}.service", service.id.name)));
        timeout(DEADLINE, services.machine.exec(shell(ENDED, units), &[], Privilege::User)).await??;
    }
    let observed = services.observe(PREFIX, &wanted).await.map_err(first)?;
    let planned = services.plan(PREFIX, &wanted, &observed).map_err(first)?;
    let changed = planned.stages().flatten().filter(|change| change.action != Action::Unchanged);
    let changed = changed.map(|change| (wanted.iter().find(|service| service.id == change.service), &change.action)).collect::<Vec<_>>();
    assert!(changed.is_empty(), "{changed:#?}");

    services.reconcile(PREFIX, &[], PARALLEL).await.map_err(first)?;
    let left = services.observe(PREFIX, &[]).await.map_err(first)?;
    let files = left.files.into_keys().filter(|path| path.extension().is_none_or(|kind| kind != "lock")).collect::<Vec<_>>();
    assert_eq!((files, left.services), (Vec::new(), BTreeMap::new()), "withdrawn services leave nothing but the lock of their owner");
    assert_eq!(container.exec(&["ls", "/var/lib/systemd/linger"])?, "", "no login setting changed");
    Ok(())
}

#[tokio::test]
async fn a_change_that_fails_in_both_scopes_is_reverted_over_a_client_of_three_sessions() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    let client = Client::open(ClientConfig { max_sessions: const { NonZero::new(3).unwrap() }, ..container.options.clone() }).await?;
    let services = manager(Machine::from(client)).await?;
    let absent = Scope::ALL.map(|scope| Service { program: "/usr/bin/absent".to_owned(), restart: Restart::Never, ..sleeper(&scope.to_string(), scope, "600") });
    assert_matches!(timeout(DEADLINE, services.reconcile(PREFIX, &absent, PARALLEL)).await?.map_err(first), Err(ServiceError::Job { .. }));
    let left = services.observe(PREFIX, &[]).await.map_err(first)?;
    assert_eq!(left.files.into_keys().filter(|path| path.extension().is_none_or(|kind| kind != "lock")).collect::<Vec<_>>(), Vec::<PathBuf>::new());
    Ok(())
}

#[rstest]
#[case::ready_by_then(true, "/usr/bin/sleep 700\n")]
#[case::never_ready(false, "/usr/bin/sleep 600\n")]
#[tokio::test]
async fn a_cut_change_stays_where_its_service_is_live_and_is_undone_where_it_never_started(#[case] is_ready: bool, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let named = |name, seconds| sleeper(name, Scope::System, seconds);
    let words = async |name: &str| {
        let ProcessState::Running { pid } = services.status(Scope::System, &format!("{PREFIX}{name}")).await?.unwrap_or_default().process else { return Err(format!("{name} runs").into()) };
        Ok::<_, Box<dyn Error>>(services.machine.exec(["ps", "-o", "args=", "-p", &pid.to_string()], &[], Privilege::User).await.map(String::from_utf8_lossy_owned)?)
    };
    let export = Service { program: ENDING.to_owned(), arguments: Vec::new(), restart: Restart::Never, schedule: Some(HOURLY), ..named("export", "") };
    services.reconcile(PREFIX, &[named("api", "600"), named("db", "600"), export.clone(), named("web", "600")], PARALLEL).await.map_err(first)?;
    services.control(&export.id, Control::Start).await?;

    let wanted = [Service { readiness: Some(marked()), ..named("api", "700") }, named("db", "700"), named("export", "700"), named("web", "700")];
    until_started(&services, &wanted[0].id, services.reconcile(PREFIX, &wanted, NonZero::<usize>::MIN)).await?;
    container.exec(&["systemctl", "restart", "example.db.service"])?;
    if is_ready {
        container.exec(&["touch", MARK])?;
    }
    let observed = services.observe(PREFIX, &wanted).await.map_err(first)?;
    let plan = services.plan(PREFIX, &wanted, &observed).map_err(first)?;
    let differing = wanted.iter().map(|service| services.compare(service, &observed).map(|compared| compared.differences.contains(&Difference::Interrupted))).collect::<Result<Vec<_>, _>>()?;
    assert_eq!((actions(&plan), differing), (vec![Action::Unchanged; 4], vec![true; 4]));
    let refused = services.apply(&plan, PARALLEL).await.err().into_iter().flatten();
    let open = refused.filter_map(|failure| if let ServiceError::Interrupted { service } = failure { Some(service) } else { None }).collect::<Vec<_>>();
    assert_eq!(open, [&wanted[0], &wanted[2], &wanted[3]].into_iter().skip(usize::from(is_ready)).map(|service| service.id.clone()).collect::<Vec<_>>());

    services.recover(PREFIX, PARALLEL).await.map_err(first)?;
    assert_eq!([words("api").await?, words("db").await?, words("web").await?], [want, "/usr/bin/sleep 700\n", "/usr/bin/sleep 600\n"]);
    assert!(services.status(Scope::System, &export.id.name).await?.unwrap_or_default().next.is_some(), "the timer is back");
    let left = services.observe(PREFIX, &[]).await.map_err(first)?;
    assert_eq!(services.plan(PREFIX, &[], &left).map_err(first)?.interrupted().count(), 0);
    Ok(())
}

#[tokio::test]
async fn a_cut_move_to_another_scope_returns_the_service_to_its_former_one() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let former = sleeper("web", Scope::User, "600");
    services.reconcile(PREFIX, slice::from_ref(&former), PARALLEL).await.map_err(first)?;
    let update = [sleeper("web", Scope::User, "800")];
    let stale = services.plan(PREFIX, &update, &services.observe(PREFIX, &update).await.map_err(first)?).map_err(first)?.of(|id| *id == former.id);
    let moved = Service { readiness: Some(marked()), ..sleeper("web", Scope::System, "700") };
    let selected = |id: &ServiceId| *id == moved.id;
    let wanted = slice::from_ref(&moved);
    let plan = services.plan(PREFIX, wanted, &services.observe(PREFIX, wanted).await.map_err(first)?).map_err(first)?.of(selected);
    until_started(&services, &moved.id, services.apply(&plan, PARALLEL)).await?;
    assert_matches!(services.status(former.id.scope, &former.id.name).await?.unwrap_or_default().process, ProcessState::NotLoaded);
    assert_matches!(services.apply(&stale, PARALLEL).await.map_err(first), Err(ServiceError::Interrupted { service }) if service.name == moved.id.name);
    services.recover_selected(PREFIX, PARALLEL, selected).await.map_err(first)?;
    let [user, system] = Scope::ALL.map(async |scope| services.status(scope, &former.id.name).await.map(|status| status.unwrap_or_default().process));
    assert_matches!((user.await?, system.await?), (ProcessState::Running { .. }, ProcessState::NotLoaded));
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum Fault {
    NoPlaceForItsFile,
    NeverReady,
}

#[rstest]
#[case::no_place_for_its_file(Fault::NoPlaceForItsFile, "NotLoaded")]
#[case::never_ready(Fault::NeverReady, "/usr/bin/sleep 600\n")]
#[tokio::test]
async fn a_failed_service_holds_back_its_dependents_and_nobody_else(#[case] fault: Fault, #[case] returned: &str) -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let named = |name, seconds| sleeper(name, Scope::System, seconds);
    let running = async |name: &str| services.status(Scope::System, &format!("{PREFIX}{name}")).await.map(|status| status.unwrap_or_default().process);
    let words = async |process| match process {
        ProcessState::Running { pid } => services.machine.exec(["ps", "-o", "args=", "-p", &pid.to_string()], &[], Privilege::User).await.map(String::from_utf8_lossy_owned),
        ended => Ok(format!("{ended:?}")),
    };
    let before = ["api", "web", "db"].map(|name| named(name, "600"));
    let installed = if matches!(fault, Fault::NeverReady) { &before[..] } else { &before[..2] };
    services.reconcile(PREFIX, installed, PARALLEL).await.map_err(first)?;
    let api = running("api").await?;

    let db = match fault {
        Fault::NoPlaceForItsFile => {
            services.machine.exec(["mkdir", "/etc/systemd/system/example.db.service"], &[], Privilege::Root).await?;
            named("db", "600")
        }
        Fault::NeverReady => {
            let readiness = Readiness::Check { check: Check::Tcp(const { NonZero::new(9).unwrap() }), within: Duration::from_secs(1), runner: Vec::new() };
            Service { readiness: Some(readiness), ..named("db", "700") }
        }
    };
    let dependent = Service { after: BTreeSet::from([db.id.name.clone()]), ..named("api", "700") };
    let failures = services.reconcile(PREFIX, &[dependent, db, named("web", "700")], PARALLEL).await;
    let held = failures.as_ref().err().into_iter().flatten().filter_map(|failure| match failure {
        ServiceError::FailedDependencies { service, dependencies } => Some((service.as_str(), dependencies.iter().map(String::as_str).collect::<Vec<_>>())),
        _ => None,
    });
    assert_eq!(held.collect::<Vec<_>>(), [("example.api", vec!["example.db"])], "{failures:?}");
    assert_eq!((running("api").await?, words(running("db").await?).await?.as_str()), (api, returned), "a dependent keeps its process, the failed service returns to what it was");
    assert_eq!(words(running("web").await?).await?, "/usr/bin/sleep 700\n", "the independent service runs its new unit");
    Ok(())
}

#[tokio::test]
async fn a_change_dropped_while_its_program_is_sent_leaves_nothing_to_recover() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let folder = tempfile::TempDir::new()?;
    let source = folder.path().join("program");
    let held = sleeper("web", Scope::System, "600");
    let web = Service { program: "sleep".to_owned(), upload: Some(source.clone()), ..held.clone() };
    let running = async || services.status(Scope::System, &web.id.name).await.map(|status| status.unwrap_or_default().process);
    services.reconcile(PREFIX, slice::from_ref(&held), PARALLEL).await.map_err(first)?;
    let before = running().await?;

    fs_err::write(&source, "#!/bin/sh\nexec sleep 600\n")?;
    let wanted = slice::from_ref(&web);
    let plan = services.plan(PREFIX, wanted, &services.observe(PREFIX, wanted).await.map_err(first)?).map_err(first)?;
    fs_err::remove_file(&source)?;
    rustix::fs::mkfifoat(rustix::fs::CWD, &source, rustix::fs::Mode::RWXU)?;
    let sending = fs_err::OpenOptions::new().read(true).write(true).open(&source)?;
    assert!(timeout(Duration::from_secs(3), services.apply(&plan, PARALLEL)).await.is_err(), "the program never ends");
    drop(sending);

    let observed = services.observe(PREFIX, slice::from_ref(&held)).await.map_err(first)?;
    let left = services.plan(PREFIX, slice::from_ref(&held), &observed).map_err(first)?;
    assert_eq!((left.interrupted().count(), actions(&left), running().await?), (0, vec![Action::Unchanged], before));
    Ok(())
}

#[tokio::test]
async fn a_unit_masked_after_the_plan_was_made_stays_masked() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let wanted = [sleeper("web", Scope::System, "600"), sleeper("api", Scope::System, "600")];
    let plan = services.plan(PREFIX, &wanted, &services.observe(PREFIX, &wanted).await.map_err(first)?).map_err(first)?;
    services.machine.exec(["systemctl", "mask", "example.web.service"], &[], Privilege::Root).await?;
    let refused = services.apply(&plan, PARALLEL).await.map_err(Vec::from);
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([ServiceError::Overridden { service, .. }]) if *service == wanted[0].id);
    let [web, api] = [&wanted[0].id, &wanted[1].id].map(async |id| services.status(id.scope, &id.name).await.map(Option::unwrap_or_default));
    let (web, api) = (web.await?, api.await?);
    assert!(web.masked && api.is_active(), "{web:?} beside {api:?}");
    Ok(())
}

#[tokio::test]
async fn a_change_dropped_anywhere_is_finished_by_the_next_run() -> Result<(), Box<dyn Error>> {
    const CUTS: usize = 12;
    const WORKERS: usize = 4;
    let (container, client) = Container::start().await?;
    let first_run = manager(Machine::from(client)).await?;
    let stated = |prefix: &str, seconds: &str| {
        let named = |name: &str| Service { id: ServiceId::new(format!("{prefix}{name}"), Scope::System), ..sleeper(name, Scope::System, seconds) };
        [named("db"), named("web"), Service { after: BTreeSet::from([format!("{prefix}db")]), ..named("api") }]
    };
    let whole = stated("whole.", "600");
    let mut changing = pin!(first_run.reconcile("whole.", &whole, PARALLEL));
    let mut polls = 0_usize;
    poll_fn(|context| {
        polls += 1;
        changing.as_mut().poll(context)
    })
    .await
    .map_err(first)?;

    let cut = async |services: &ServiceManager, turn: usize| {
        let prefix = format!("cut{turn}.");
        let (before, after) = (stated(&prefix, "600"), stated(&prefix, "700"));
        services.reconcile(&prefix, &before, PARALLEL).await.map_err(first)?;
        let is_done = abandoned(polls * turn / CUTS, services.reconcile(&prefix, &after, PARALLEL)).await.is_some();
        services.reconcile(&prefix, &after, PARALLEL).await.map_err(first)?;
        let observed = services.observe(&prefix, &after).await.map_err(first)?;
        let held = observed.files.iter().filter(|(path, _)| path.extension().is_none_or(|kind| kind != "lock")).map(|(path, entry)| (path.clone(), entry.clone())).collect::<BTreeMap<_, _>>();
        let files = after.iter().map(|service| services.files(service)).collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let running = after.iter().filter(|service| observed.services.get(&service.id).is_some_and(|status| matches!(status.process, ProcessState::Running { .. }))).count();
        let left = services.plan(&prefix, &after, &observed).map_err(first)?;
        assert_eq!((held, running, actions(&left)), (files, 3, vec![Action::Unchanged; 3]), "cut {turn} of {CUTS}");
        Ok::<_, ServiceError>(is_done)
    };
    let worker = async |worker: usize| {
        let services = manager(Machine::from(container.connect().await?)).await?;
        let mut done = Vec::new();
        for turn in (worker..CUTS).step_by(WORKERS) {
            done.push(cut(&services, turn).await?);
        }
        Ok::<_, Box<dyn Error>>(done)
    };
    let cuts = timeout(DEADLINE, join_all((0..WORKERS).map(worker))).await?.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    assert!(cuts.iter().filter(|is_done| !**is_done).count() > CUTS / 2, "most cuts fell inside the change: {cuts:?}");
    Ok(())
}
