use core::{assert_matches, error::Error, future::poll_fn, iter, num::NonZero, pin::pin, slice, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use futures::future::join_all;
use nonempty_collections::{NEVec, nev};
use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::TestRunner;
use proptest::{arbitrary::any, sample::select};
use rstest::rstest;
use tokio::time::{sleep, timeout};
use zirbana_faults::cancel_after;
use zirbana_machine::commands::shell;
use zirbana_machine::{Machine, MachineError};
use zirbana_service_manager::plan::{Change, Difference};
use zirbana_service_manager::supervision::{Check, OnChange, Reload, Restart, Scope, ServiceReload};
use zirbana_service_manager::{Activation, Control, File, ProcessState, Readiness, Service, ServiceError, ServiceId, ServiceManager, Trigger};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;

use super::fixtures::{HOURLY, PARALLEL, changed, checked, manager, sleeper};
use crate::fixtures::{PREFIX, first};

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(60);

pub(super) const PAUSE: Duration = Duration::from_millis(50);

const ENDING: &str = "/usr/bin/true";

const WORD: &str = "/etc/shop/word";

const ENDED: &str = r#"manager=$1; shift; for unit do until test "$(systemctl "$manager" show --property=ActiveState --value "$unit")" = inactive; do sleep 0.05; done; done"#;

const MARK: &str = "/tmp/ready";

const PROBED: &str = "/tmp/probed";

const TAKEN: &str = "/run/shop/taken";

const READER: &str = r#"
    trap 'cat /etc/shop/word > /run/shop/taken' HUP
    test "$(stat -c %U:%a /etc/shop/word)" = trial:600 && cat /etc/shop/word > /run/shop/taken
    while :; do sleep 0.05; done"#;

fn reader(prefix: &str, word: &str) -> Service {
    let settled = r#"for _ in 1 2 3 4 5 6 7 8 9 10; do sleep 0.1; test "$(cat /run/shop/taken)" != "$(cat /etc/shop/word)" || break; done; test "$(cat /run/shop/taken)" != refused"#;
    let check = Check::Command(nev!["sh".to_owned(), "-c".to_owned(), settled.to_owned()]);
    let owner = "trial".parse().ok();
    Service {
        id: ServiceId::new(format!("{prefix}reader"), Scope::System),
        program: "/bin/sh".to_owned(),
        arguments: vec!["-c".to_owned(), READER.to_owned()],
        files: [(PathBuf::from(WORD), File { bytes: word.as_bytes().to_vec(), owner, on_change: OnChange::Reload, .. })].into(),
        trigger: checked(Readiness::Check { check, within: Duration::from_secs(3), runner: Vec::new() }),
        ..sleeper("reader", Scope::System, "")
    }
}

fn marked() -> Readiness {
    Readiness::Check { check: Check::Command(nev!["sh".to_owned(), "-c".to_owned(), format!("test -e {MARK} && sleep 6")]), within: Duration::from_mins(5), runner: Vec::new() }
}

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

async fn until_taken(container: &Container, word: &str) -> Result<(), Box<dyn Error>> {
    let taking = async {
        while container.exec(&["cat", TAKEN])? != word {
            sleep(PAUSE).await;
        }
        Ok::<_, std::io::Error>(())
    };
    Ok(timeout(Duration::from_secs(10), taking).await??)
}

pub(super) async fn until_started(services: &ServiceManager, id: &ServiceId, changing: impl Future<Output = Result<(), NEVec<ServiceError>>>) -> Result<ProcessState, Box<dyn Error>> {
    let process = async || services.status(id).await.map(|status| status.unwrap_or_default().process);
    let former = process().await?;
    let started = async {
        loop {
            let current = process().await?;
            if matches!(current, ProcessState::Running { .. }) && current != former {
                break Ok::<_, ServiceError>(current);
            }
            sleep(PAUSE).await;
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
    services.reconcile(PREFIX, &wanted, |_| true, PARALLEL).await.map_err(first)?;
    let ending = |scope| {
        wanted.iter().filter(move |service| {
            service.id.scope == scope
                && service.program == ENDING
                && matches!(service.trigger, Trigger::Continuous { restart: Restart::Never | Restart::OnFailure, .. })
                && service.start == Activation::Automatic
        })
    };
    for (scope, manager) in [(Scope::System, "--system"), (Scope::User, "--user")] {
        let units = iter::once(manager.to_owned()).chain(ending(scope).map(|service| format!("{}.service", service.id.name)));
        timeout(DEADLINE, services.machine.exec(shell(ENDED).args(units))).await??;
    }
    let plan = services.plan(PREFIX, &wanted).await.map_err(first)?;
    assert_eq!(plan.changes().next(), None, "{wanted:#?}");

    services.reconcile(PREFIX, &[], |_| true, PARALLEL).await.map_err(first)?;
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
    let absent = Scope::ALL.map(|scope| Service { program: "/usr/bin/absent".to_owned(), trigger: Trigger::Continuous { .. }, ..sleeper(&scope.to_string(), scope, "600") });
    assert_matches!(timeout(DEADLINE, services.reconcile(PREFIX, &absent, |_| true, PARALLEL)).await?.map_err(first), Err(ServiceError::Job { .. }));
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
    let process = async |name: &str| services.status(&ServiceId::new(format!("{PREFIX}{name}"), Scope::System)).await.map(|status| status.unwrap_or_default().process);
    let words = async |name: &str| {
        let ProcessState::Running { pid } = process(name).await? else { return Err(format!("{name} runs").into()) };
        Ok::<_, Box<dyn Error>>(services.machine.exec(["ps", "-o", "args=", "-p", &pid.to_string()]).await.map(String::from_utf8_lossy_owned)?)
    };
    let export = Service { program: ENDING.to_owned(), arguments: Vec::new(), trigger: Trigger::Schedule { schedule: HOURLY, .. }, ..named("export", "") };
    services.reconcile(PREFIX, &[named("api", "600"), named("db", "600"), export.clone(), named("web", "600")], |_| true, PARALLEL).await.map_err(first)?;
    services.control(&export.id, Control::Start).await?;
    let untouched = process("web").await?;

    let declared = [Service { trigger: checked(marked()), ..named("api", "700") }, named("db", "700"), named("export", "700"), named("web", "700")];
    until_started(&services, &declared[0].id, services.reconcile(PREFIX, &declared, |_| true, NonZero::<usize>::MIN)).await?;
    container.exec(&["systemctl", "restart", "example.db.service"])?;
    if is_ready {
        container.exec(&["touch", MARK])?;
    }
    let plan = services.plan(PREFIX, &declared).await.map_err(first)?;
    let interrupted = plan.stages().flatten().filter_map(Change::comparison).filter(|comparison| comparison.differences.contains(&Difference::Interrupted));
    assert_eq!((interrupted.count(), plan.changes().count(), plan.interrupted().count()), (4, 0, 4), "{plan:?}");

    services.recover(PREFIX, |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!([words("api").await?, words("db").await?, words("web").await?], [want, "/usr/bin/sleep 700\n", "/usr/bin/sleep 600\n"]);
    assert_eq!(process("web").await?, untouched, "a process the change had not reached goes on");
    assert!(services.status(&export.id).await?.unwrap_or_default().next.is_some(), "the timer is back");
    assert_eq!(services.plan(PREFIX, &declared).await.map_err(first)?.interrupted().count(), 0);
    Ok(())
}

#[tokio::test]
async fn a_cut_move_to_another_scope_returns_the_service_to_its_former_one() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let former = sleeper("web", Scope::User, "600");
    services.reconcile(PREFIX, slice::from_ref(&former), |_| true, PARALLEL).await.map_err(first)?;
    let moved = Service { trigger: checked(marked()), ..sleeper("web", Scope::System, "700") };
    let is_selected = |id: &ServiceId| *id == moved.id;
    until_started(&services, &moved.id, services.reconcile(PREFIX, slice::from_ref(&moved), is_selected, PARALLEL)).await?;
    assert_matches!(services.status(&former.id).await?.unwrap_or_default().process, ProcessState::NotLoaded);
    services.recover(PREFIX, is_selected, PARALLEL).await.map_err(first)?;
    let [user, system] = Scope::ALL.map(async |scope| services.status(&ServiceId::new(former.id.name.clone(), scope)).await.map(|status| status.unwrap_or_default().process));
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
    let running = async |name: &str| services.status(&ServiceId::new(format!("{PREFIX}{name}"), Scope::System)).await.map(|status| status.unwrap_or_default().process);
    let words = async |process| match process {
        ProcessState::Running { pid } => services.machine.exec(["ps", "-o", "args=", "-p", &pid.to_string()]).await.map(String::from_utf8_lossy_owned),
        ended => Ok(format!("{ended:?}")),
    };
    let before = ["api", "web", "db"].map(|name| named(name, "600"));
    let installed = if matches!(fault, Fault::NeverReady) { &before[..] } else { &before[..2] };
    services.reconcile(PREFIX, installed, |_| true, PARALLEL).await.map_err(first)?;
    let api = running("api").await?;

    let db = match fault {
        Fault::NoPlaceForItsFile => {
            services.machine.root().exec(["mkdir", "/etc/systemd/system/example.db.service"]).await?;
            named("db", "600")
        }
        Fault::NeverReady => {
            let readiness = Readiness::Check { check: Check::Tcp(const { NonZero::new(9).unwrap() }), within: Duration::from_secs(1), runner: Vec::new() };
            Service { trigger: checked(readiness), ..named("db", "700") }
        }
    };
    let dependent = Service { after: BTreeSet::from([db.id.name.clone()]), ..named("api", "700") };
    let failures = services.reconcile(PREFIX, &[dependent, db, named("web", "700")], |_| true, PARALLEL).await;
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
async fn a_changed_file_reaches_a_running_program_and_returns_when_the_program_refuses_it() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    container.exec(&["install", "-d", "-m", "777", "/run/shop"])?;
    let process = async || services.status(&ServiceId::new("example.reader".to_owned(), Scope::System)).await.map(|status| status.unwrap_or_default().process);
    let words = || Ok::<_, std::io::Error>([container.exec(&["cat", WORD])?, container.exec(&["cat", TAKEN])?]);
    services.reconcile(PREFIX, &[reader(PREFIX, "first")], |_| true, PARALLEL).await.map_err(first)?;
    let started = process().await?;
    assert_matches!(started, ProcessState::Running { .. });
    assert_eq!(words()?, ["first"; 2], "the file is there, with its owner, before the program starts");

    services.reconcile(PREFIX, &[reader(PREFIX, "second")], |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!((process().await?, words()?), (started, ["second".to_owned(), "second".to_owned()]), "the process stays and holds the new content");
    let refused = services.reconcile(PREFIX, &[reader(PREFIX, "refused")], |_| true, PARALLEL).await.map_err(first);
    assert_matches!(refused, Err(ServiceError::NotReady { .. }));
    until_taken(&container, "second").await?;
    assert_eq!((process().await?, words()?), (started, ["second".to_owned(), "second".to_owned()]), "the former file returns without a restart");

    let command = ServiceReload::Program(Reload::Command(nev!["/bin/sh".to_owned(), "-c".to_owned(), format!("test \"$(cat {WORD})\" = third && kill -HUP $MAINPID")]));
    let commanded = |word: &str| Service { trigger: Trigger::Continuous { restart: Restart::Always, reload: command.clone(), .. }, ..reader(PREFIX, word) };
    services.reconcile(PREFIX, &[commanded("third")], |_| true, PARALLEL).await.map_err(first)?;
    let restarted = process().await?;
    let failed = services.reconcile(PREFIX, &[commanded("fourth")], |_| true, PARALLEL).await.map_err(first);
    assert_matches!(failed, Err(ServiceError::Job { .. }), "the command reports the file it cannot take");
    assert_eq!((process().await?, container.exec(&["cat", WORD])?.as_str()), (restarted, "third"));
    Ok(())
}

#[rstest]
#[case::answering(true, "second")]
#[case::never_answering(false, "first")]
#[tokio::test]
async fn a_reload_cut_short_stays_where_its_program_answers_and_is_undone_elsewhere(#[case] is_ready: bool, #[case] want: &str) -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    container.exec(&["install", "-d", "-m", "777", "/run/shop"])?;
    let process = async || services.status(&ServiceId::new("example.reader".to_owned(), Scope::System)).await.map(|status| status.unwrap_or_default().process);
    services.reconcile(PREFIX, &[reader(PREFIX, "first")], |_| true, PARALLEL).await.map_err(first)?;
    let started = process().await?;

    let check = Check::Command(nev!["sh".to_owned(), "-c".to_owned(), format!("touch {PROBED}; test -e {MARK}")]);
    let waiting = Service { trigger: checked(Readiness::Check { check, within: Duration::from_mins(5), runner: Vec::new() }), ..reader(PREFIX, "second") };
    let probing = async {
        while container.exec(&["test", "-e", PROBED]).is_err() {
            sleep(PAUSE).await;
        }
    };
    tokio::select! {
        ended = services.reconcile(PREFIX, slice::from_ref(&waiting), |_| true, PARALLEL) => return Err(format!("the change ended before its program answered: {ended:?}").into()),
        probed = timeout(DEADLINE, probing) => probed?,
    }
    if is_ready {
        container.exec(&["touch", MARK])?;
    }
    services.recover(PREFIX, |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!((container.exec(&["cat", WORD])?.as_str(), process().await?), (want, started), "neither way needs another process");
    until_taken(&container, want).await
}

#[tokio::test]
async fn a_change_cut_while_it_waits_for_the_files_of_others_leaves_its_service_running() -> Result<(), Box<dyn Error>> {
    const HOLD: &str = r#"flock "$1" sleep 601 >/dev/null 2>&1 & until ! flock -n "$1" true; do :; done"#;
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = |word: &str| Service { files: [(PathBuf::from(WORD), File { bytes: word.as_bytes().to_vec(), .. })].into(), ..sleeper("web", Scope::System, "600") };
    let process = async || services.status(&ServiceId::new("example.web".to_owned(), Scope::System)).await.map(|status| status.unwrap_or_default().process);
    services.reconcile(PREFIX, &[web("first")], |_| true, PARALLEL).await.map_err(first)?;
    let started = process().await?;

    container.exec(&["sh", "-c", HOLD, "sh", "/var/lib/services/records.lock"])?;
    let changed = [web("second")];
    let waiting = async {
        while container.exec(&["grep", "--quiet", "--regexp=->", "/proc/locks"]).is_err() {
            sleep(PAUSE).await;
        }
    };
    tokio::select! {
        ended = services.reconcile(PREFIX, &changed, |_| true, PARALLEL) => return Err(format!("the change ended while another one held the files: {ended:?}").into()),
        waited = timeout(DEADLINE, waiting) => waited?,
    }
    container.exec(&["pkill", "--full", "sleep 601"])?;
    services.recover(PREFIX, |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!((process().await?, container.exec(&["cat", WORD])?.as_str()), (started, "first"));
    assert_eq!(services.plan(PREFIX, &changed).await.map_err(first)?.interrupted().count(), 0);
    Ok(())
}

#[tokio::test]
async fn a_program_that_ends_when_it_should_reload_gets_its_former_file_back_although_another_process_started() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = |word: &str| {
        let word = File { bytes: word.as_bytes().to_vec(), on_change: OnChange::Reload, .. };
        let readiness = Readiness::Check { check: Check::Command(nev!["sleep".to_owned(), "2".to_owned()]), within: Duration::from_secs(10), runner: Vec::new() };
        Service { files: [(PathBuf::from(WORD), word)].into(), trigger: checked(readiness), ..sleeper("web", Scope::System, "600") }
    };
    services.reconcile(PREFIX, &[web("first")], |_| true, PARALLEL).await.map_err(first)?;
    let refused = services.reconcile(PREFIX, &[web("second")], |_| true, PARALLEL).await.map_err(first);
    assert_matches!(refused, Err(ServiceError::ReloadEnded { .. }));
    assert_eq!(container.exec(&["cat", WORD])?, "first");
    assert_matches!(services.status(&ServiceId::new("example.web".to_owned(), Scope::System)).await?.unwrap_or_default().process, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn a_former_version_that_no_longer_starts_is_reported_once_and_does_not_hold_back_the_next_one() -> Result<(), Box<dyn Error>> {
    const PERMIT: &str = "/tmp/permit";
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = |seconds| sleeper("web", Scope::System, seconds);
    let permitted = Service {
        program: "/bin/sh".to_owned(),
        arguments: vec!["-c".to_owned(), format!("test -e {PERMIT} && systemd-notify --ready; exec sleep 600")],
        trigger: Trigger::Continuous { readiness: Some(Readiness::Notify { within: Duration::from_secs(2) }), .. },
        ..web("")
    };
    container.exec(&["touch", PERMIT])?;
    services.reconcile(PREFIX, &[permitted], |_| true, PARALLEL).await.map_err(first)?;
    container.exec(&["rm", PERMIT])?;

    let readiness = Readiness::Check { check: Check::Tcp(const { NonZero::new(9).unwrap() }), within: Duration::from_secs(1), runner: Vec::new() };
    let failed = services.reconcile(PREFIX, &[Service { trigger: checked(readiness), ..web("700") }], |_| true, PARALLEL).await.map_err(Vec::from);
    assert_matches!(failed.as_ref().map_err(Vec::as_slice), Err([ServiceError::NotReady { .. }, ServiceError::NotRestored { .. }]));
    let next = [web("800")];
    assert_eq!(services.plan(PREFIX, &next).await.map_err(first)?.interrupted().count(), 0, "its files are back, so nothing is left to undo");
    services.reconcile(PREFIX, &next, |_| true, PARALLEL).await.map_err(first)?;
    assert_matches!(services.status(&next[0].id).await?.unwrap_or_default().process, ProcessState::Running { .. });
    Ok(())
}

#[tokio::test]
async fn an_unfinished_change_nobody_can_read_holds_back_its_own_service_and_what_waits_for_it() -> Result<(), Box<dyn Error>> {
    const LEFT: &str = r#"cd /var/lib/services && printf '{' > example.web.journal && printf '"Replacing"' > example.db.journal"#;
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let named = |name, seconds| sleeper(name, Scope::System, seconds);
    let words = async |name: &str| {
        let ProcessState::Running { pid } = services.status(&ServiceId::new(format!("{PREFIX}{name}"), Scope::System)).await?.unwrap_or_default().process else {
            return Err(format!("{name} runs").into());
        };
        Ok::<_, Box<dyn Error>>(services.machine.exec(["ps", "-o", "args=", "-p", &pid.to_string()]).await.map(String::from_utf8_lossy_owned)?)
    };
    services.reconcile(PREFIX, &["api", "db", "web"].map(|name| named(name, "600")), |_| true, PARALLEL).await.map_err(first)?;
    container.exec(&["sh", "-c", LEFT])?;

    let api = Service { after: BTreeSet::from([format!("{PREFIX}web")]), ..named("api", "700") };
    let failed = services.reconcile(PREFIX, &[api, named("db", "700"), named("web", "700")], |_| true, PARALLEL).await.map_err(Vec::from);
    assert_matches!(
        failed.as_ref().map_err(Vec::as_slice),
        Err([ServiceError::Machine(MachineError::Malformed { .. }), ServiceError::FailedDependencies { service, .. }]) if service == "example.api"
    );
    let running = [words("api").await?, words("db").await?, words("web").await?];
    assert_eq!(running, ["600", "700", "600"].map(|seconds| format!("/usr/bin/sleep {seconds}\n")), "a change without its copies was over, as they leave after everything else is done");
    Ok(())
}

#[tokio::test]
async fn a_command_a_schedule_started_outlives_a_change_of_its_service() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let export = |region: Option<&str>| Service {
        environment: region.map(|region| ("REGION".to_owned(), region.to_owned())).into_iter().collect(),
        trigger: Trigger::Schedule { schedule: HOURLY, .. },
        ..sleeper("export", Scope::System, "250")
    };
    let process = async || services.status(&export(None).id).await.map(|status| status.unwrap_or_default().process);
    services.reconcile(PREFIX, &[export(Some("west"))], |_| true, PARALLEL).await.map_err(first)?;
    container.exec(&["systemctl", "start", "--no-block", "example.export.service"])?;
    let started = async {
        loop {
            match process().await? {
                running @ ProcessState::Running { .. } => break Ok::<_, ServiceError>(running),
                ProcessState::NotLoaded | ProcessState::Ended(_) => sleep(PAUSE).await,
            }
        }
    };
    let running = timeout(DEADLINE, started).await??;
    for region in [Some("east"), None] {
        services.reconcile(PREFIX, &[export(region)], |_| true, PARALLEL).await.map_err(first)?;
        assert_eq!(process().await?, running, "after a change to {region:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_file_that_left_with_a_failed_change_returns_over_what_the_new_program_wrote_there() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let web = |script: &str| Service { program: "/bin/sh".to_owned(), arguments: vec!["-c".to_owned(), script.to_owned()], ..sleeper("web", Scope::System, "") };
    let former = Service { files: [(PathBuf::from(WORD), File { bytes: b"first".to_vec(), .. })].into(), ..web("exec sleep 600") };
    services.reconcile(PREFIX, slice::from_ref(&former), |_| true, PARALLEL).await.map_err(first)?;
    let readiness = Readiness::Check { check: Check::Tcp(const { NonZero::new(9).unwrap() }), within: Duration::from_secs(2), runner: Vec::new() };
    let failing = Service { trigger: checked(readiness), ..web(&format!("printf own > {WORD}; exec sleep 700")) };
    assert_matches!(services.reconcile(PREFIX, &[failing], |_| true, PARALLEL).await.map_err(first), Err(ServiceError::NotReady { .. }));
    assert_eq!(container.exec(&["cat", WORD])?, "first");
    assert_eq!(changed(&services, PREFIX, slice::from_ref(&former)).await?, []);
    Ok(())
}

#[tokio::test]
async fn a_file_one_service_renewed_is_not_put_back_by_another_one_of_the_same_owner() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    container.exec(&["install", "-d", "-m", "777", "/run/shop"])?;
    let both = |word: &str| ["api", "web"].map(|name| Service { id: ServiceId::new(format!("{PREFIX}{name}"), Scope::System), ..reader(PREFIX, word) });
    let alone = async |name: &str, word: &str| services.reconcile(PREFIX, &both(word), |id| id.name == name, PARALLEL).await.map_err(first);
    services.reconcile(PREFIX, &both("old"), |_| true, PARALLEL).await.map_err(first)?;
    alone("example.api", "renewed").await?;
    let refused = alone("example.web", "old").await;
    assert_matches!(refused, Err(ServiceError::ContestedFile { services: [_, holder], .. }) if holder.name == "example.api");
    assert_eq!(container.exec(&["cat", WORD])?, "renewed");
    alone("example.web", "renewed").await?;
    Ok(())
}

#[tokio::test]
async fn a_shared_file_stays_until_its_last_service_of_any_prefix_leaves() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    container.exec(&["install", "-d", "-m", "777", "/run/shop"])?;
    let next = manager(Machine::from(container.connect().await?)).await?;
    let (own, other) = ([reader(PREFIX, "shared")], [reader("neighbour.", "shared")]);
    let (first_run, second_run) = tokio::join!(services.reconcile(PREFIX, &own, |_| true, PARALLEL), next.reconcile("neighbour.", &other, |_| true, PARALLEL));
    first_run.and(second_run).map_err(first)?;
    services.reconcile(PREFIX, &[], |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!(container.exec(&["cat", WORD])?, "shared");
    next.reconcile("neighbour.", &[], |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!(container.exec(&["find", "/etc/shop", "/var/lib/services/records", "-type", "f"])?, "", "neither the file nor a record of it is left");
    Ok(())
}

#[tokio::test]
async fn a_change_dropped_while_its_program_is_sent_leaves_its_service_running_and_no_part_of_the_program() -> Result<(), Box<dyn Error>> {
    let (container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let folder = tempfile::TempDir::new()?;
    let source = folder.path().join("program");
    let held = sleeper("web", Scope::System, "600");
    let web = Service { program: "sleep".to_owned(), upload: Some(source.clone()), ..held.clone() };
    let running = async || services.status(&web.id).await.map(|status| status.unwrap_or_default().process);
    services.reconcile(PREFIX, slice::from_ref(&held), |_| true, PARALLEL).await.map_err(first)?;
    let before = running().await?;

    fs_err::write(&source, "#!/bin/sh\nexec sleep 600\n")?;
    fs_err::OpenOptions::new().write(true).open(&source)?.set_len(1 << 28)?;
    let arriving = async {
        while !container.exec(&["find", "/var/lib/programs/.example.web", "-type", "f", "-size", "+0"]).is_ok_and(|found| !found.is_empty()) {
            sleep(Duration::from_millis(1)).await;
        }
    };
    tokio::select! {
        ended = services.reconcile(PREFIX, slice::from_ref(&web), |_| true, PARALLEL) => return Err(format!("the program arrived before the change was dropped: {ended:?}").into()),
        arrived = timeout(DEADLINE, arriving) => arrived?,
    }

    services.reconcile(PREFIX, slice::from_ref(&held), |_| true, PARALLEL).await.map_err(first)?;
    assert_eq!((container.exec(&["find", "/var/lib/programs", "-mindepth", "1"])?.as_str(), running().await?), ("", before));
    Ok(())
}

#[tokio::test]
async fn a_masked_unit_stays_masked_beside_a_service_that_starts() -> Result<(), Box<dyn Error>> {
    let (_container, client) = Container::start().await?;
    let services = manager(Machine::from(client)).await?;
    let wanted = [sleeper("web", Scope::System, "600"), sleeper("api", Scope::System, "600")];
    services.machine.root().exec(["systemctl", "mask", "example.web.service"]).await?;
    let refused = services.reconcile(PREFIX, &wanted, |_| true, PARALLEL).await.map_err(Vec::from);
    assert_matches!(refused.as_ref().map_err(Vec::as_slice), Err([ServiceError::Overridden { service, .. }]) if *service == wanted[0].id);
    let [web, api] = [&wanted[0].id, &wanted[1].id].map(async |id| services.status(id).await.map(Option::unwrap_or_default));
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
        let word = File { bytes: seconds.as_bytes().to_vec(), on_change: OnChange::Reload, .. };
        let reload = ServiceReload::Program(Reload::Command(nev![ENDING.to_owned()]));
        let relay = Service {
            files: [(PathBuf::from(format!("/etc/shop/{prefix}relay")), word)].into(),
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
