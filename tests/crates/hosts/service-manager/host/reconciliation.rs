use core::{assert_matches, error::Error, future::poll_fn, num::NonZero, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::path::PathBuf;

use futures::future::join_all;
use nonempty_collections::nev;
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::TestRunner;
use proptest::{arbitrary::any, sample::select};
use rstest::rstest;
use tokio::time::timeout;
use zirbana_faults::cancel_after;
use zirbana_machine::MachineError;
use zirbana_service_manager::plan::Difference;
use zirbana_service_manager::supervision::{Check, OnChange, Reload, Restart, Scope, ServiceReload};
use zirbana_service_manager::{Activation, Control, File, ProcessState, Readiness, Service, ServiceError, ServiceId, ServiceManager, Trigger};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;

use super::fixtures::{DEADLINE, PARALLEL, apply, changed, checked, command_line, manager, process, sleeper, start, system, unready, until, until_started};
use crate::fixtures::{HOURLY, PREFIX, first};

// --- [FIXTURES] ------------------------------------------------------------------------

const ENDING: &str = "/usr/bin/true";

const WORD: &str = "/etc/shop/word";

const MARK: &str = "/tmp/ready";

const PROBED: &str = "/tmp/probed";

const TAKEN: &str = "/run/shop/taken";

const READER: &str = r#"
    mkdir -p /run/shop
    trap 'cat /etc/shop/word > /run/shop/taken' HUP
    test "$(stat -c %U:%a /etc/shop/word)" = trial:600 && cat /etc/shop/word > /run/shop/taken
    while :; do sleep 0.05; done"#;

fn reader(prefix: &str, text: &str) -> Service {
    let settled = r#"for _ in 1 2 3 4 5 6 7 8 9 10; do sleep 0.1; test "$(cat /run/shop/taken)" != "$(cat /etc/shop/word)" || break; done; test "$(cat /run/shop/taken)" != refused"#;
    let check = Check::Command(nev!["sh".to_owned(), "-c".to_owned(), settled.to_owned()]);
    Service {
        id: ServiceId::new(format!("{prefix}reader"), Scope::System),
        program: "/bin/sh".to_owned(),
        arguments: vec!["-c".to_owned(), READER.to_owned()],
        files: [(WORD.into(), File { owner: "trial".parse().ok(), on_change: OnChange::Reload, ..word(text) })].into(),
        trigger: checked(check, Duration::from_secs(3)),
        ..sleeper("reader", Scope::System, "")
    }
}

fn word(text: &str) -> File { File { bytes: text.into(), .. } }

fn marked() -> Trigger { checked(Check::Command(nev!["sh".to_owned(), "-c".to_owned(), format!("test -e {MARK} && sleep 6")]), Duration::from_mins(5)) }

fn service() -> impl Strategy<Value = Service> {
    let stated = (
        select(vec![("/usr/bin/sleep", "600"), (ENDING, "")]),
        select(Scope::ALL.to_vec()),
        select(vec![Activation::Automatic, Activation::OnRequest]),
        select(vec![Restart::Never, Restart::OnFailure, Restart::Always]),
        select(vec![None, Some("example.web"), Some("elsewhere.absent")]),
        any::<bool>(),
        any::<bool>(),
    );
    stated.prop_map(|((program, argument), scope, start, restart, after, scheduled, environment)| Service {
        start,
        trigger: if scheduled { Trigger::Schedule { schedule: HOURLY, .. } } else { Trigger::Continuous { restart, .. } },
        after: after.map(str::to_owned).into_iter().collect(),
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
    let client = Client::open(ClientConfig { max_sessions: NonZero::<usize>::MIN, ..container.options.clone() }).await?;
    let services = manager(client.into()).await?;
    let drawn = proptest::collection::vec(service(), 40).new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    let web = sleeper("web", Scope::System, "600");
    let wanted = drawn.into_iter().enumerate().map(|(turn, service)| Service { id: ServiceId::new(format!("{PREFIX}drawn-{turn}"), service.id.scope), ..service }).chain([web]).collect::<Vec<_>>();
    apply(&services, &wanted).await?;
    let ends =
        |service: &&Service| service.program == ENDING && service.start == Activation::Automatic && matches!(service.trigger, Trigger::Continuous { restart: Restart::Never | Restart::OnFailure, .. });
    for service in wanted.iter().filter(ends) {
        timeout(DEADLINE, services.wait_until_ended(&service.id)).await??;
    }
    let plan = services.plan(PREFIX, &wanted).await.map_err(first)?;
    assert_eq!(plan.changes().next(), None, "{wanted:#?}");

    apply(&services, &[]).await?;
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
    let services = manager(client.into()).await?;
    let absent = Scope::ALL.map(|scope| Service { program: "/usr/bin/absent".to_owned(), trigger: Trigger::Continuous { .. }, ..sleeper(&scope.to_string(), scope, "600") });
    assert_matches!(timeout(DEADLINE, apply(&services, &absent)).await?, Err(ServiceError::Job { .. }));
    let left = services.observe(PREFIX, &[]).await.map_err(first)?;
    assert_eq!(left.files.into_keys().filter(|path| path.extension().is_none_or(|kind| kind != "lock")).collect::<Vec<_>>(), Vec::<PathBuf>::new());
    Ok(())
}

#[rstest]
#[case::ready_by_then("touch", "/usr/bin/sleep 700\n")]
#[case::never_ready("test ! -e", "/usr/bin/sleep 600\n")]
#[tokio::test]
async fn a_cut_change_stays_where_its_service_is_live_and_is_undone_where_it_never_started(#[case] meanwhile: &str, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let named = |name, seconds| sleeper(name, Scope::System, seconds);
    let export = Service { program: ENDING.to_owned(), arguments: Vec::new(), trigger: Trigger::Schedule { schedule: HOURLY, .. }, ..named("export", "") };
    apply(&services, &[named("api", "600"), named("db", "600"), export.clone(), named("web", "600")]).await?;
    services.control(&export.id, Control::Start).await?;
    let untouched = process(&services, &system("web")).await?;

    let declared = [Service { trigger: marked(), ..named("api", "700") }, named("db", "700"), named("export", "700"), named("web", "700")];
    until_started(&services, &declared[0].id, services.reconcile(PREFIX, &declared, |_| true, NonZero::<usize>::MIN)).await?;
    container.exec(&["systemctl", "restart", "example.db.service"])?;
    container.exec(&["sh", "-c", &format!("{meanwhile} {MARK}")])?;
    let plan = services.plan(PREFIX, &declared).await.map_err(first)?;
    let interrupted = plan.stages().flatten().filter_map(|change| change.comparison.as_ref()).filter(|comparison| comparison.differences.contains(&Difference::Interrupted));
    assert_eq!((interrupted.count(), plan.changes().count(), plan.interrupted().count()), (4, 0, 4), "{plan:?}");

    services.recover(PREFIX, |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!([command_line(&services, "api").await?, command_line(&services, "db").await?, command_line(&services, "web").await?], [want, "/usr/bin/sleep 700\n", "/usr/bin/sleep 600\n"]);
    assert_eq!(process(&services, &system("web")).await?, untouched, "a process the change had not reached goes on");
    assert!(services.status(&export.id).await?.unwrap_or_default().next.is_some(), "the timer is back");
    assert_eq!(services.plan(PREFIX, &declared).await.map_err(first)?.interrupted().count(), 0);
    Ok(())
}

#[tokio::test]
async fn a_cut_move_to_another_scope_returns_the_service_to_its_former_one() -> Result<(), Box<dyn Error>> {
    let (_container, services) = start().await?;
    let former = sleeper("web", Scope::User, "600");
    apply(&services, slice::from_ref(&former)).await?;
    let moved = Service { trigger: marked(), ..sleeper("web", Scope::System, "700") };
    let is_selected = |id: &ServiceId| *id == moved.id;
    until_started(&services, &moved.id, services.reconcile(PREFIX, slice::from_ref(&moved), is_selected, PARALLEL)).await?;
    assert_matches!(process(&services, &former.id).await?, ProcessState::NotLoaded);
    services.recover(PREFIX, is_selected, PARALLEL).await.map_err(first)?;
    let [user, system] = Scope::ALL.map(async |scope| process(&services, &ServiceId::new(former.id.name.clone(), scope)).await);
    assert_matches!((user.await?, system.await?), (ProcessState::Running { .. }, ProcessState::NotLoaded));
    Ok(())
}

#[rstest]
#[case::no_place_for_its_file(&["api", "web"], "mkdir /etc/systemd/system/example.db.service", |cause: &ServiceError| cause.kind() == ErrorKind::IsADirectory, "NotLoaded")]
#[case::masked(&["api", "web"], "systemctl mask example.db.service", |cause: &ServiceError| matches!(cause, ServiceError::Overridden { .. }), "NotLoaded")]
#[case::unfinished_change_nobody_can_read(
    &["api", "db", "web"], "printf '{' >/var/lib/services/example.db.journal", |cause: &ServiceError| matches!(cause, ServiceError::Machine(MachineError::Malformed { .. })), "/usr/bin/sleep 600\n"
)]
#[case::never_ready(&["api", "db", "web"], "true", |cause: &ServiceError| matches!(cause, ServiceError::NotReady { .. }), "/usr/bin/sleep 600\n", unready(Duration::from_secs(1)))]
#[tokio::test]
async fn a_failed_service_holds_back_its_dependents_and_nobody_else(
    #[case] installed: &[&str],
    #[case] obstacle: &str,
    #[case] is_cause: fn(&ServiceError) -> bool,
    #[case] returned: &str,
    #[case(default(Trigger::Continuous { restart: Restart::Always, .. }))] trigger: Trigger,
) -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let named = |name: &str, seconds: &str| sleeper(name, Scope::System, seconds);
    apply(&services, &installed.iter().map(|name| named(name, "600")).collect::<Vec<_>>()).await?;
    let api = process(&services, &system("api")).await?;
    container.exec(&["sh", "-c", obstacle])?;

    let db = Service { trigger, ..named("db", "700") };
    let dependent = Service { after: BTreeSet::from([db.id.name.clone()]), ..named("api", "700") };
    let failures = services.reconcile(PREFIX, &[dependent, db, named("web", "700")], |_| true, PARALLEL).await.map_err(Vec::from);
    assert_matches!(
        failures.as_ref().map_err(Vec::as_slice),
        Err([cause, ServiceError::FailedDependencies { service, dependencies }]) if is_cause(cause) && service == "example.api" && *dependencies == nev!["example.db".to_owned()],
        "the obstacle itself and who waits for it, and no failure besides"
    );
    assert_eq!((process(&services, &system("api")).await?, command_line(&services, "db").await?.as_str()), (api, returned), "a dependent keeps its process, the failed service returns to what it was");
    assert_eq!(command_line(&services, "web").await?, "/usr/bin/sleep 700\n", "the independent service runs its new unit");
    Ok(())
}

#[tokio::test]
async fn a_changed_file_reaches_a_running_program_and_returns_when_the_program_refuses_it() -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let words = || Ok::<_, std::io::Error>([container.exec(&["cat", WORD])?, container.exec(&["cat", TAKEN])?]);
    apply(&services, &[reader(PREFIX, "first")]).await?;
    let id = system("reader");
    let started = process(&services, &id).await?;
    assert_matches!(started, ProcessState::Running { .. });
    assert_eq!(words()?, ["first"; 2], "the file is there, with its owner, before the program starts");

    apply(&services, &[reader(PREFIX, "second")]).await?;
    assert_eq!((process(&services, &id).await?, words()?), (started, ["second".to_owned(), "second".to_owned()]), "the process stays and holds the new content");
    assert_matches!(apply(&services, &[reader(PREFIX, "refused")]).await, Err(ServiceError::NotReady { .. }));
    until(async || Ok(words()? == ["second"; 2])).await?;
    assert_eq!(process(&services, &id).await?, started, "the former file returns without a restart");

    let command = ServiceReload::Program(Reload::Command(nev!["/bin/sh".to_owned(), "-c".to_owned(), format!("test \"$(cat {WORD})\" = third && kill -HUP $MAINPID")]));
    let commanded = |word: &str| Service { trigger: Trigger::Continuous { restart: Restart::Always, reload: command.clone(), .. }, ..reader(PREFIX, word) };
    apply(&services, &[commanded("third")]).await?;
    let restarted = process(&services, &id).await?;
    assert_matches!(apply(&services, &[commanded("fourth")]).await, Err(ServiceError::Job { .. }), "the command reports the file it cannot take");
    assert_eq!((process(&services, &id).await?, container.exec(&["cat", WORD])?.as_str()), (restarted, "third"));
    Ok(())
}

#[rstest]
#[case::answering("touch", "second")]
#[case::never_answering("test ! -e", "first")]
#[tokio::test]
async fn a_reload_cut_short_stays_where_its_program_answers_and_is_undone_elsewhere(#[case] meanwhile: &str, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    apply(&services, &[reader(PREFIX, "first")]).await?;
    let id = system("reader");
    let started = process(&services, &id).await?;

    let check = Check::Command(nev!["sh".to_owned(), "-c".to_owned(), format!("touch {PROBED}; test -e {MARK}")]);
    let waiting = Service { trigger: checked(check, Duration::from_mins(5)), ..reader(PREFIX, "second") };
    tokio::select! {
        ended = apply(&services, slice::from_ref(&waiting)) => return Err(format!("the change ended before its program answered: {ended:?}").into()),
        probed = until(async || Ok(container.exec(&["test", "-e", PROBED]).is_ok())) => probed?,
    }
    container.exec(&["sh", "-c", &format!("{meanwhile} {MARK}")])?;
    services.recover(PREFIX, |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!((container.exec(&["cat", WORD])?.as_str(), process(&services, &id).await?), (want, started), "neither way needs another process");
    until(async || Ok(container.exec(&["cat", TAKEN])? == want)).await
}

#[tokio::test]
async fn a_program_that_ends_when_it_should_reload_gets_its_former_file_back_although_another_process_started() -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let web = |text: &str| {
        let trigger = checked(Check::Command(nev!["sleep".to_owned(), "2".to_owned()]), Duration::from_secs(10));
        Service { files: [(WORD.into(), File { on_change: OnChange::Reload, ..word(text) })].into(), trigger, ..sleeper("web", Scope::System, "600") }
    };
    apply(&services, &[web("first")]).await?;
    assert_matches!(apply(&services, &[web("second")]).await, Err(ServiceError::ReloadEnded { .. }));
    assert_eq!(container.exec(&["cat", WORD])?, "first");
    assert_matches!(process(&services, &system("web")).await?, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn a_former_version_that_no_longer_starts_is_reported_once_and_does_not_hold_back_the_next_one() -> Result<(), Box<dyn Error>> {
    const PERMIT: &str = "/tmp/permit";
    let (container, services) = start().await?;
    let web = |seconds| sleeper("web", Scope::System, seconds);
    let permitted = Service {
        program: "/bin/sh".to_owned(),
        arguments: vec!["-c".to_owned(), format!("test -e {PERMIT} && systemd-notify --ready; exec sleep 600")],
        trigger: Trigger::Continuous { readiness: Some(Readiness::Notify { within: Duration::from_secs(2) }), .. },
        ..web("")
    };
    container.exec(&["touch", PERMIT])?;
    apply(&services, &[permitted]).await?;
    container.exec(&["rm", PERMIT])?;

    let failed = services.reconcile(PREFIX, &[Service { trigger: unready(Duration::from_secs(1)), ..web("700") }], |_| true, PARALLEL).await.map_err(Vec::from);
    assert_matches!(failed.as_ref().map_err(Vec::as_slice), Err([ServiceError::NotReady { .. }, ServiceError::NotRestored { .. }]));
    let next = [web("800")];
    assert_eq!(services.plan(PREFIX, &next).await.map_err(first)?.interrupted().count(), 0, "its files are back, so nothing is left to undo");
    apply(&services, &next).await?;
    assert_matches!(process(&services, &next[0].id).await?, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn a_command_a_schedule_started_outlives_a_change_of_its_service() -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let export = |region: Option<&str>| Service {
        environment: region.map(|region| ("REGION".to_owned(), region.to_owned())).into_iter().collect(),
        trigger: Trigger::Schedule { schedule: HOURLY, .. },
        ..sleeper("export", Scope::System, "250")
    };
    let id = system("export");
    apply(&services, &[export(Some("west"))]).await?;
    container.exec(&["systemctl", "start", "--no-block", "example.export.service"])?;
    until(async || Ok(process(&services, &id).await?.pid().is_some())).await?;
    let running = process(&services, &id).await?;
    for region in [Some("east"), None] {
        apply(&services, &[export(region)]).await?;
        assert_eq!(process(&services, &id).await?, running, "after a change to {region:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_file_that_left_with_a_failed_change_returns_over_what_the_new_program_wrote_there() -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let web = |script: &str| Service { program: "/bin/sh".to_owned(), arguments: vec!["-c".to_owned(), script.to_owned()], ..sleeper("web", Scope::System, "") };
    let former = Service { files: [(WORD.into(), word("first"))].into(), ..web("exec sleep 600") };
    apply(&services, slice::from_ref(&former)).await?;
    let failing = Service { trigger: unready(Duration::from_secs(2)), ..web(&format!("printf own > {WORD}; exec sleep 700")) };
    assert_matches!(apply(&services, &[failing]).await, Err(ServiceError::NotReady { .. }));
    assert_eq!(container.exec(&["cat", WORD])?, "first");
    assert_eq!(changed(&services, PREFIX, slice::from_ref(&former)).await?, []);
    Ok(())
}

#[tokio::test]
async fn a_shared_file_keeps_what_one_service_renewed_until_the_last_one_of_any_prefix_leaves() -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let next = manager(container.connect().await?.into()).await?;
    let own = |text: &str| ["api", "web"].map(|name| Service { id: system(name), ..reader(PREFIX, text) });
    let (shared, other) = (own("shared"), [reader("neighbour.", "shared")]);
    let (first_run, second_run) = tokio::join!(services.reconcile(PREFIX, &shared, |_| true, PARALLEL), next.reconcile("neighbour.", &other, |_| true, PARALLEL));
    first_run.and(second_run).map_err(first)?;
    let alone = async |name: &str, text: &str| services.reconcile(PREFIX, &own(text), |id| id.name == name, PARALLEL).await.map_err(first);
    alone("example.api", "renewed").await?;
    assert_matches!(alone("example.web", "shared").await, Err(ServiceError::ContestedFile { services: [_, holder], .. }) if holder.name == "example.api");
    apply(&services, &[]).await?;
    assert_eq!(container.exec(&["cat", WORD])?, "renewed");
    next.reconcile("neighbour.", &[], |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!(container.exec(&["find", "/etc/shop", "/var/lib/services/records", "-type", "f"])?, "", "neither the file nor a record of it is left");
    Ok(())
}

#[tokio::test]
async fn a_change_dropped_while_its_program_is_sent_leaves_its_service_as_it_was() -> Result<(), Box<dyn Error>> {
    let (container, services) = start().await?;
    let folder = tempfile::TempDir::new()?;
    let source = folder.path().join("program");
    let former = Service { files: [(WORD.into(), word("first"))].into(), ..sleeper("web", Scope::System, "600") };
    let web = Service { program: "sleep".to_owned(), upload: Some(source.clone()), files: [(WORD.into(), word("second"))].into(), ..former.clone() };
    apply(&services, slice::from_ref(&former)).await?;
    let before = process(&services, &web.id).await?;

    fs_err::write(&source, "#!/bin/sh\nexec sleep 600\n")?;
    fs_err::OpenOptions::new().write(true).open(&source)?.set_len(1 << 28)?;
    let is_arriving = || container.exec(&["find", "/var/lib/programs", "-type", "f", "-size", "+0"]).is_ok_and(|found| !found.is_empty());
    tokio::select! {
        ended = apply(&services, slice::from_ref(&web)) => return Err(format!("the program arrived before the change was dropped: {ended:?}").into()),
        arrived = until(async || Ok(is_arriving())) => arrived?,
    }

    apply(&services, slice::from_ref(&former)).await?;
    let left = [container.exec(&["find", "/var/lib/programs", "-mindepth", "1"])?, container.exec(&["cat", WORD])?];
    assert_eq!((left, process(&services, &web.id).await?), ([String::new(), "first".to_owned()], before));
    Ok(())
}

#[tokio::test]
async fn a_change_dropped_anywhere_is_finished_by_the_next_run() -> Result<(), Box<dyn Error>> {
    const CUTS: usize = 12;
    const WORKERS: usize = 4;
    let (container, first_run) = start().await?;
    let stated = |prefix: &str, seconds: &str| {
        let named = |name: &str| Service { id: ServiceId::new(format!("{prefix}{name}"), Scope::System), ..sleeper(name, Scope::System, seconds) };
        let file = File { on_change: OnChange::Reload, ..word(seconds) };
        let reload = ServiceReload::Program(Reload::Command(nev![ENDING.to_owned()]));
        let relay = Service {
            files: [(format!("/etc/shop/{prefix}relay").into(), file)].into(),
            trigger: Trigger::Continuous { restart: Restart::Always, reload, .. },
            ..sleeper("relay", Scope::System, "600")
        };
        let relay = Service { id: ServiceId::new(format!("{prefix}relay"), Scope::System), ..relay };
        [named("db"), named("web"), relay, Service { after: BTreeSet::from([format!("{prefix}db")]), ..named("api") }]
    };
    let whole = stated("whole.", "600");
    let mut changing = pin!(first_run.reconcile("whole.", &whole, |_| true, PARALLEL));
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
        services.reconcile(&prefix, &before, |_| true, PARALLEL).await.map_err(first)?;
        let is_done = cancel_after(polls * turn / CUTS, services.reconcile(&prefix, &after, |_| true, PARALLEL)).await.is_some();
        services.reconcile(&prefix, &after, |_| true, PARALLEL).await.map_err(first)?;
        let observed = services.observe(&prefix, &after).await.map_err(first)?;
        let held = observed.files.iter().filter(|(path, _)| path.extension().is_none_or(|kind| kind != "lock")).map(|(path, entry)| (path.clone(), entry.clone())).collect::<BTreeMap<_, _>>();
        let files = after.iter().map(|service| services.files(service)).collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect::<BTreeMap<_, _>>();
        let running = after.iter().filter(|service| observed.services.get(&service.id).is_some_and(|status| matches!(status.process, ProcessState::Running { .. }))).count();
        assert_eq!((held, running, changed(services, &prefix, &after).await?), (files, 4, Vec::new()), "cut {turn} of {CUTS}");
        Ok::<_, ServiceError>(is_done)
    };
    let worker = async |worker: usize| {
        let services = manager(container.connect().await?.into()).await?;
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
