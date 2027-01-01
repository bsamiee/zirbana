use core::future::poll_fn;
use core::num::NonZero;
use core::time::Duration;
use core::{assert_matches, error::Error, pin::pin};
use std::collections::BTreeMap;
use std::io::ErrorKind;
use std::{env, path::PathBuf};

use futures::{StreamExt, TryStreamExt, stream};
use nonempty_collections::nev;
use rstest::rstest;
use tokio::time::timeout;
use zirbana_faults::cancel_after;
use zirbana_machine::MachineError;
use zirbana_service_manager::supervision::{OnChange, Reload, Restart, Scope, ServiceReload};
use zirbana_service_manager::{File, ProcessState, Readiness, Service, ServiceError, ServiceGroup, ServiceId, Trigger};

use super::fixtures::{DEADLINE, Host, NOTHING, checked, exporting, goes_on, pending, runs, scripted, sleeper, system};
use crate::fixtures::{PREFIX, first};

// --- [VALUES] --------------------------------------------------------------------------

const IN_USE: &str = "test ! -e /run/shop/taken || cmp -s /etc/shop/word /run/shop/taken";
const STARTED: &str = "pgrep --exact --full '/usr/bin/sleep 700'";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn cause(failures: &[ServiceError]) -> Option<&ServiceError> {
    match failures {
        [cause, ServiceError::FailedDependencies { service, dependencies }] if *service == system("api").name && *dependencies == nev![system("db").name] => Some(cause),
        _ => None,
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn word(text: &str) -> BTreeMap<PathBuf, File> {
    const WORD: &str = "/etc/shop/word";
    [(WORD.into(), File { bytes: text.into(), owner: "trial".parse().ok(), on_change: OnChange::Reload, .. })].into()
}

fn reader(prefix: &str, text: &str) -> Service {
    const PROGRAM: &str = r#"
        mkdir -p /run/shop
        trap 'cat /etc/shop/word > /run/shop/taken' HUP
        test "$(stat -c %U:%a /etc/shop/word)" = trial:600 && cat /etc/shop/word > /run/shop/taken
        while :; do sleep 0.05; done"#;
    let trigger = checked("cmp -s /etc/shop/word /run/shop/taken && ! grep -q refused /run/shop/taken", Duration::from_secs(3));
    Service { id: ServiceId::new(format!("{prefix}reader"), Scope::System), files: word(text), trigger, ..scripted("reader", PROGRAM) }
}

fn commanded(text: &str) -> Service {
    let reload = nev!["/bin/sh".to_owned(), "-c".to_owned(), "! grep -q refused /etc/shop/word && kill -HUP $MAINPID".to_owned()];
    Service { trigger: Trigger::Continuous { restart: Restart::Always, reload: ServiceReload::Program(Reload::Command(reload)), .. }, ..reader(PREFIX, text) }
}

fn reloaded(text: &str) -> Service { Service { files: word(text), trigger: checked("sleep 2", Duration::from_secs(10)), ..version("web", "600") } }

fn moving(scope: Scope, seconds: &str) -> Service {
    let files = [("/home/trial/word".into(), File { bytes: seconds.into(), .. })].into();
    Service { files, trigger: checked(&format!("grep -q {seconds} /home/trial/word"), Duration::from_secs(5)), ..sleeper("web", scope, seconds) }
}

fn regional(region: &str) -> Service { Service { environment: [("REGION".to_owned(), region.to_owned())].into(), ..exporting("exec sleep 250") } }
fn version(name: &str, seconds: &str) -> Service { sleeper(name, Scope::System, seconds) }
fn versions(names: &[&str], seconds: &str) -> Vec<Service> { names.iter().map(|name| version(name, seconds)).collect() }
fn unready(service: Service, within: Duration) -> Service { Service { trigger: checked("exit 1", within), ..service } }
fn marked(service: Service) -> Service { Service { trigger: checked("test -e /tmp/ready && sleep 6", Duration::from_mins(5)), ..service } }
fn chained(db: Service) -> Vec<Service> { vec![Service { after: [db.id.name.clone()].into(), ..version("api", "700") }, db, version("web", "700")] }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::no_place_for_its_file(
    versions(&["api", "web"], "600"), "mkdir /etc/systemd/system/example.db.service", chained(version("db", "700")),
    |failures: &[ServiceError]| cause(failures).is_some_and(|cause| cause.kind() == ErrorKind::IsADirectory), vec![goes_on("api"), runs("web", "700")], &["example.web"]
)]
#[case::masked(
    versions(&["api", "web"], "600"), "systemctl mask example.db.service", chained(version("db", "700")),
    |failures: &[ServiceError]| matches!(cause(failures), Some(ServiceError::Overridden { .. })), vec![goes_on("api"), runs("web", "700")], &["example.db", "example.web"]
)]
#[case::unfinished_change_nobody_can_read(
    versions(&["api", "db", "web"], "600"), "printf '{' >/var/lib/services/example.db.journal", chained(version("db", "700")),
    |failures: &[ServiceError]| matches!(cause(failures), Some(ServiceError::Machine(MachineError::Malformed { .. }))), vec![goes_on("api"), goes_on("db"), runs("web", "700")], &["example.web"],
    &["example.db"]
)]
#[case::never_ready(
    versions(&["api", "db", "web"], "600"), "", chained(unready(version("db", "700"), Duration::from_secs(1))),
    |failures: &[ServiceError]| matches!(cause(failures), Some(ServiceError::NotReady { .. })), vec![goes_on("api"), runs("db", "600"), runs("web", "700")], &["example.web"]
)]
#[case::programs_nobody_installed_in_both_scopes(
    vec![], "", Scope::ALL.map(|scope| Service { program: "/usr/bin/absent".to_owned(), trigger: Trigger::Continuous { .. }, ..sleeper(&scope.to_string(), scope, "600") }).into(),
    |failures: &[ServiceError]| matches!(failures, [ServiceError::Job { .. }, ServiceError::Job { .. }]), vec![], &[]
)]
#[case::file_its_program_takes_up(vec![reader(PREFIX, "first")], "", vec![reader(PREFIX, "second")], <[ServiceError]>::is_empty, vec![goes_on("reader")], &["example.reader"])]
#[case::file_its_program_refuses(
    vec![reader(PREFIX, "first")], "", vec![reader(PREFIX, "refused")], |failures: &[ServiceError]| matches!(failures, [ServiceError::NotReady { .. }]), vec![goes_on("reader")], &[]
)]
#[case::file_its_reload_command_refuses(
    vec![commanded("first")], "", vec![commanded("refused")], |failures: &[ServiceError]| matches!(failures, [ServiceError::Job { .. }]), vec![goes_on("reader")], &[]
)]
#[case::program_that_ends_when_it_should_reload(
    vec![reloaded("first")], "", vec![reloaded("second")], |failures: &[ServiceError]| matches!(failures, [ServiceError::ReloadEnded { .. }]), vec![runs("web", "600")], &[]
)]
#[case::file_that_left_and_the_new_program_wrote(
    vec![Service { files: word("first"), ..version("web", "600") }], "", vec![unready(scripted("web", "printf own > /etc/shop/word; exec sleep 700"), Duration::from_secs(2))],
    |failures: &[ServiceError]| matches!(failures, [ServiceError::NotReady { .. }]), vec![runs("web", "600")], &[]
)]
#[case::former_version_that_no_longer_starts(
    vec![Service {
        trigger: Trigger::Continuous { readiness: Some(Readiness::Notify { within: Duration::from_secs(2) }), .. },
        ..scripted("web", "test -e /tmp/forbidden || systemd-notify --ready; exec sleep 600")
    }],
    "touch /tmp/forbidden", vec![unready(version("web", "700"), Duration::from_secs(1))],
    |failures: &[ServiceError]| matches!(failures, [ServiceError::NotReady { .. }, ServiceError::NotRestored { .. }]), vec![], &["example.web"]
)]
#[case::connection_lost_once_it_started(
    versions(&["web"], "600"), r#"systemd-run --quiet sh -c 'until pgrep -xf "/usr/bin/sleep 700"; do sleep 0.1; done; pkill --oldest --full "^sshd-session: trial"'"#,
    vec![unready(version("web", "700"), Duration::from_mins(5))], |failures: &[ServiceError]| !failures.is_empty(), vec![runs("web", "600")], &[]
)]
#[case::command_its_schedule_started(
    vec![regional("west")], r#"systemctl start --no-block example.export.service; until test "$(systemctl show -P MainPID example.export.service)" != 0; do sleep 0.1; done"#,
    vec![regional("east")], <[ServiceError]>::is_empty, vec![goes_on("export")], &["example.export"]
)]
#[case::file_that_follows_its_service_to_the_system(
    vec![moving(Scope::User, "600")], "", vec![moving(Scope::System, "700")], <[ServiceError]>::is_empty, vec![runs("web", "700")], &["example.web"; 2]
)]
#[case::file_that_follows_its_service_to_a_login(
    vec![moving(Scope::System, "600")], "", vec![moving(Scope::User, "700")], <[ServiceError]>::is_empty, vec![(sleeper("web", Scope::User, "").id, Some("700".to_owned()))],
    &["example.web"; 2]
)]
#[case::file_that_comes_back_to_the_system_as_its_service_is_never_ready_at_a_login(
    vec![moving(Scope::System, "600")], "", vec![unready(moving(Scope::User, "700"), Duration::from_secs(1))],
    |failures: &[ServiceError]| matches!(failures, [ServiceError::NotReady { .. }]), vec![runs("web", "600")], &[]
)]
#[case::schedule_in_place_of_a_daemon(versions(&["export"], "600"), "", vec![exporting(":")], <[ServiceError]>::is_empty, vec![runs("export", "timer")], &["example.export"])]
#[case::daemon_in_place_of_a_schedule(vec![exporting(":")], "", versions(&["export"], "600"), <[ServiceError]>::is_empty, vec![runs("export", "600")], &["example.export"])]
#[tokio::test]
async fn a_change_reaches_every_service_it_can_and_returns_the_others_to_what_they_were(
    #[case] installed: Vec<Service>,
    #[case] obstacle: &str,
    #[case] declared: Vec<Service>,
    #[case] is_expected: fn(&[ServiceError]) -> bool,
    #[case] want: Vec<(ServiceId, Option<String>)>,
    #[case] changed: &[&str],
    #[case(default(&[]))] interrupted: &[&str],
) -> Result<(), Box<dyn Error>> {
    let host = Host::start().await?;
    host.apply(&installed).await?;
    host.sh(obstacle)?;
    let former = host.running().await?;
    let failures = timeout(DEADLINE, host.group().reconcile(&declared)).await?.map_or_else(Vec::from, |()| Vec::new());
    assert!(is_expected(&failures), "{failures:?}");
    assert_eq!(host.since(&former).await?, want, "a service without a version goes on in the process it had");
    host.until(IN_USE).await?;
    assert_eq!(pending(host.login().await?.group(PREFIX), &installed).await?, [changed, interrupted], "what differs from before, and what is unfinished");
    Ok(())
}

#[rstest]
#[case::ready_by_then(
    [versions(&["api", "db", "web"], "600"), vec![exporting(":")]].concat(), "systemctl start example.export.service",
    [vec![marked(version("api", "700"))], versions(&["db", "export", "web"], "700")].concat(), STARTED, "systemctl restart example.db.service; touch /tmp/ready",
    vec![runs("api", "700"), runs("db", "700"), goes_on("export"), goes_on("web")], &["example.api", "example.db"]
)]
#[case::never_ready(
    [versions(&["api", "db", "web"], "600"), vec![exporting(":")]].concat(), "systemctl start example.export.service",
    [vec![marked(version("api", "700"))], versions(&["db", "export", "web"], "700")].concat(), STARTED, "systemctl restart example.db.service",
    vec![runs("api", "600"), runs("db", "700"), goes_on("export"), goes_on("web")], &["example.db"]
)]
#[case::moved_to_another_scope(
    vec![sleeper("web", Scope::User, "600")], "", vec![marked(version("web", "700"))], STARTED, "", vec![(sleeper("web", Scope::User, "").id, Some("600".to_owned()))], &[]
)]
#[case::reloaded_and_answering(
    vec![reader(PREFIX, "first")], "", vec![Service { trigger: checked("touch /tmp/probed; test -e /tmp/ready", Duration::from_mins(5)), ..reader(PREFIX, "second") }],
    "test -e /tmp/probed", "touch /tmp/ready", vec![goes_on("reader")], &["example.reader"]
)]
#[case::reloaded_and_never_answering(
    vec![reader(PREFIX, "first")], "", vec![Service { trigger: checked("touch /tmp/probed; test -e /tmp/ready", Duration::from_mins(5)), ..reader(PREFIX, "second") }],
    "test -e /tmp/probed", "", vec![goes_on("reader")], &[]
)]
#[case::whose_program_is_on_its_way(
    vec![Service { files: word("first"), ..version("web", "600") }], "",
    vec![Service { program: "sleep".to_owned(), upload: env::current_exe().ok(), files: word("second"), ..version("web", "600") }],
    "find /var/lib/programs -type f -size +0 | grep -q .", "", vec![goes_on("web")], &[]
)]
#[tokio::test]
async fn a_cut_change_stays_where_its_service_is_live_and_is_undone_elsewhere(
    #[case] installed: Vec<Service>,
    #[case] before: &str,
    #[case] declared: Vec<Service>,
    #[case] moment: &str,
    #[case] meanwhile: &str,
    #[case] want: Vec<(ServiceId, Option<String>)>,
    #[case] changed: &[&str],
) -> Result<(), Box<dyn Error>> {
    let host = Host::start().await?;
    host.apply(&installed).await?;
    host.sh(before)?;
    let former = host.running().await?;
    let group = ServiceGroup { is_selected: &|id| declared.iter().any(|service| service.id == *id), bound: NonZero::<usize>::MIN, ..host.group() };
    host.cut(group, &declared, moment).await?;
    host.sh(meanwhile)?;
    let beside = ServiceGroup { is_selected: &|id| *id == system("beside"), ..group };
    beside.reconcile(&versions(&["beside"], "600")).await.map_err(first)?;
    assert_matches!(host.process(&system("beside")).await?, ProcessState::Running { .. }, "another service proceeds");
    beside.reconcile(&[]).await.map_err(first)?;
    let [_, interrupted] = pending(host.group(), &declared).await?;
    assert!(declared.iter().all(|service| interrupted.contains(&service.id.name)), "a run over other services leaves these unfinished: {interrupted:?}");
    group.recover().await.map_err(first)?;
    assert_eq!(host.sh("find /var/lib/programs -mindepth 1 2>/dev/null || :")?, "", "a program that came in part leaves");
    assert_eq!(host.since(&former).await?, want, "a service without a version goes on in the process it had");
    host.until(IN_USE).await?;
    assert_eq!(pending(host.group(), &installed).await?, [changed, &[]], "what differs from before, and what is unfinished");
    Ok(())
}

#[tokio::test]
async fn a_change_dropped_anywhere_is_finished_by_the_next_run() -> Result<(), Box<dyn Error>> {
    const CUTS: usize = 12;
    let host = Host::start().await?;
    let stated = |prefix: &str, seconds: &str| {
        let relay = Service {
            files: [(format!("/etc/shop/{prefix}relay").into(), File { bytes: seconds.into(), on_change: OnChange::Reload, .. })].into(),
            trigger: Trigger::Continuous { restart: Restart::Always, reload: ServiceReload::Program(Reload::Command(nev!["/usr/bin/true".to_owned()])), .. },
            ..version("relay", "600")
        };
        let api = Service { after: [format!("{prefix}db")].into(), ..version("api", seconds) };
        [version("db", seconds), version("web", seconds), relay, api].map(|service| Service { id: ServiceId::new(service.id.name.replace(PREFIX, prefix), Scope::System), ..service })
    };
    let (whole, group) = (stated("whole.", "600"), host.services.group("whole."));
    let (mut changing, mut polls) = (pin!(group.reconcile(&whole)), 0_usize);
    let counting = poll_fn(|context| {
        polls += 1;
        changing.as_mut().poll(context)
    });
    counting.await.map_err(first)?;

    let cut = async |turn: usize| {
        let (services, prefix) = (host.login().await?, format!("cut{turn}."));
        let (group, after) = (services.group(&prefix), stated(&prefix, "700"));
        group.reconcile(&stated(&prefix, "600")).await.map_err(first)?;
        let is_done = cancel_after(polls * turn / CUTS, group.reconcile(&after)).await.is_some();
        group.reconcile(&after).await.map_err(first)?;
        assert_eq!(pending(group, &after).await?, NOTHING, "cut {turn} of {CUTS}");
        Ok::<_, Box<dyn Error>>(is_done)
    };
    let bounded = async |turn: usize| timeout(DEADLINE, Box::pin(cut(turn))).await.unwrap_or_else(|_| Err(format!("cut {turn} of {CUTS} or the run after it never ended").into()));
    let cuts = stream::iter(0..CUTS).map(bounded).buffer_unordered(4).try_collect::<Vec<_>>().await?;
    assert!(cuts.iter().filter(|is_done| !**is_done).count() > CUTS / 2, "most cuts fell inside the change: {cuts:?}");
    Ok(())
}

#[tokio::test]
async fn a_shared_file_keeps_what_one_service_renewed_until_the_last_one_of_any_prefix_leaves() -> Result<(), Box<dyn Error>> {
    let host = Host::start().await?;
    let next = host.login().await?;
    let (group, neighbour) = (host.group(), next.group("neighbour."));
    let own = |text: &str| ["api", "web"].map(|name| Service { id: system(name), ..reader(PREFIX, text) });
    let (shared, other) = (own("shared"), [reader("neighbour.", "shared")]);
    let (first_run, second_run) = tokio::join!(group.reconcile(&shared), neighbour.reconcile(&other));
    first_run.and(second_run).map_err(first)?;
    let alone = async |name: &str, text: &str| ServiceGroup { is_selected: &|id| id.name == name, ..group }.reconcile(&own(text)).await.map_err(first);
    alone("example.api", "renewed").await?;
    assert_matches!(alone("example.web", "shared").await, Err(ServiceError::ContestedFile { services: [_, holder], .. }) if holder.name == "example.api");
    host.apply(&[]).await?;
    assert_eq!(host.sh("cat /etc/shop/word")?, "renewed");
    neighbour.reconcile(&[]).await.map_err(first)?;
    assert_eq!(host.sh("find /etc/shop /var/lib/services/records -type f")?, "", "neither the file nor a record of it is left");
    Ok(())
}
