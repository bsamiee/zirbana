use core::error::Error;
use core::future::poll_fn;
use core::num::NonZero;
use core::pin::pin;
use core::time::Duration;
use core::{assert_matches, iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::join_all;
use proptest::prelude::*;
use proptest::sample::select;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;
use nonempty_collections::NEVec;
use rstest::rstest;
use serde_json::Value;
use tokio::time::timeout;
use zirbana_faults::abandoned;
use zirbana_machine::Machine;
use zirbana_machine::commands::{Privilege, shell};
use zirbana_machine::files::{Content, Placement};
use zirbana_service_manager::plan::Action;
use zirbana_service_manager::supervision::{Check, Restart, Scope, Start};
use zirbana_service_manager::{ProcessState, Readiness, Service, ServiceError, ServiceId, ServiceManager};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;

use super::fixtures::{HOURLY, PARALLEL, PREFIX, actions, first, manager, sleeper};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(60);

const ENDING: &str = "/usr/bin/true";

const ENDED: &str = r#"manager=$1; shift; for unit do until test "$(systemctl "$manager" show --property=ActiveState --value "$unit")" = inactive; do sleep 0.05; done; done"#;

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

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn whatever_was_applied_leaves_nothing_to_change() -> Result<(), Box<dyn Error>> {
    let (container, _) = Container::start().await?;
    let client = Client::open(ClientConfig { max_sessions: Some(NonZero::<usize>::MIN), ..container.options.clone() }).await?;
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
    let client = Client::open(ClientConfig { max_sessions: NonZero::new(3), ..container.options.clone() }).await?;
    let services = manager(Machine::from(client)).await?;
    let absent = Scope::ALL.map(|scope| Service { program: "/usr/bin/absent".to_owned(), restart: Restart::Never, ..sleeper(&scope.to_string(), scope, "600") });
    assert_matches!(timeout(DEADLINE, services.reconcile(PREFIX, &absent, PARALLEL)).await?.map_err(first), Err(ServiceError::Job { .. }));
    let left = services.observe(PREFIX, &[]).await.map_err(first)?;
    assert_eq!(left.files.into_keys().filter(|path| path.extension().is_none_or(|kind| kind != "lock")).collect::<Vec<_>>(), Vec::<PathBuf>::new());
    Ok(())
}

#[rstest]
#[case::live(false, "/usr/bin/sleep 700\n")]
#[case::placed_beside_the_former_process(true, "/usr/bin/sleep 600\n")]
#[tokio::test]
async fn a_change_cut_before_its_journal_went_stays_once_it_is_live_and_is_undone_otherwise(#[case] is_former: bool, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    const KEEP: &str = r#"cp -an "$1" "$1.kept" && cp -an "$2" "$2.kept""#;
    const RETURN: &str = r#"mv "$1.kept" "$1" && mv "$2.kept" "$2""#;
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let state = services.folders(Scope::System).state.clone();
    let paths = ["journal", "backup"].map(|kind| state.join(format!("{PREFIX}web.{kind}")));
    let script = async |script: &str| services.machine.exec(shell(script, &paths), &[], Privilege::Root).await;
    let words = async || {
        let ProcessState::Running { pid } = services.status(Scope::System, &format!("{PREFIX}web")).await?.unwrap_or_default().process else { return Err("the service runs".into()) };
        Ok::<_, Box<dyn Error>>(services.machine.exec(["ps", "-o", "args=", "-p", &pid.to_string()], &[], Privilege::User).await.map(String::from_utf8_lossy_owned)?)
    };
    services.reconcile(PREFIX, &[sleeper("web", Scope::System, "600")], PARALLEL).await.map_err(first)?;
    let keeping = shell(KEEP, &paths).into_iter().map(|word| word.into_string().map_err(|word| format!("{word:?}"))).collect::<Result<Vec<_>, _>>()?;
    let check = Check::Command(NEVec::try_from_vec(keeping).ok_or("a check has words")?);
    let web = Service { readiness: Some(Readiness::Check { check, within: Duration::from_secs(20), runner: Vec::new() }), ..sleeper("web", Scope::System, "700") };
    services.reconcile(PREFIX, slice::from_ref(&web), PARALLEL).await.map_err(first)?;
    script(RETURN).await?;
    if is_former {
        let [journal, _] = &paths;
        let mut unit = serde_json::from_slice::<Value>(&services.machine.read(journal, Privilege::Root).await?.ok_or("the journal is back")?)?;
        unit["since"] = serde_json::to_value(services.status(Scope::System, &web.id.name).await?.unwrap_or_default().since)?;
        let content = Content::File { bytes: serde_json::to_vec(&unit)?, mode: 0o600 };
        services.machine.place(vec![Placement { path: journal.clone(), content }], Privilege::Root).await?;
    }
    let observed = services.observe(PREFIX, slice::from_ref(&web)).await.map_err(first)?;
    let plan = services.plan(PREFIX, slice::from_ref(&web), &observed).map_err(first)?;
    let differences = services.compare(&web, &observed)?.differences;
    assert_eq!((actions(&plan), differences.iter().map(ToString::to_string).collect::<Vec<_>>()), (vec![Action::Unchanged], vec!["interrupted change".to_owned()]));
    let applied = services.apply(&plan, PARALLEL).await.map_err(first);
    assert!(if is_former { matches!(applied, Err(ServiceError::Interrupted { .. })) } else { applied.is_ok() }, "{applied:?}");
    services.recover(PREFIX, PARALLEL).await.map_err(first)?;
    assert_eq!(words().await?, want);
    assert_eq!(services.observe(PREFIX, &[]).await.map_err(first)?.files.keys().filter(|path| path.extension().is_some_and(|kind| kind == "journal")).count(), 0);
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
    const LANES: usize = 4;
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
    let lane = async |lane: usize| {
        let services = manager(Machine::from(container.connect().await?)).await?;
        let mut done = Vec::new();
        for turn in (lane..CUTS).step_by(LANES) {
            done.push(cut(&services, turn).await?);
        }
        Ok::<_, Box<dyn Error>>(done)
    };
    let cuts = timeout(DEADLINE, join_all((0..LANES).map(lane))).await?.into_iter().collect::<Result<Vec<_>, _>>()?.concat();
    assert!(cuts.iter().filter(|is_done| !**is_done).count() > CUTS / 2, "most cuts fell inside the change: {cuts:?}");
    Ok(())
}
