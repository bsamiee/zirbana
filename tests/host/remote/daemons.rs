use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Output;

use axum::http::{StatusCode, Uri};
use axum::response::IntoResponse;
use axum::{Json, Router};
use jiff::{SignedDuration, Timestamp, tz::Offset};
use russh::keys::ssh_key::LineEnding;
use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, json};
use sysexits::ExitCode;
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio::process::Command;
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana::daemon::BACKUP;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::Project;
use zirbana::reference::{Address, Id, Kind};
use zirbana_deployment::changes::comparison::Reading;
use zirbana_deployment::controller::upkeep::MaintenanceReport;
use zirbana_deployment::host::paths::RESOURCE_PREFIX;
use zirbana_deployment::host::{SYSTEM, ownership};
use zirbana_deployment::machines::daemons::{manager, service, service_prefix};
use zirbana_machine::Machine;
use zirbana_machine::commands::Privilege;
use zirbana_machine::files::Content;
use zirbana_machine::maintenance::PackageCommand;
use zirbana_placement::resources::resolved;
use zirbana_placement::services::NativeNames;
use zirbana_provisioning::graph::{Action, Change, Interruption, Reason};
use zirbana_provisioning::record::Record;
use zirbana_service_manager::plan::Difference;
use zirbana_service_manager::supervision::{Period, Scope, Start};
use zirbana_service_manager::{ProcessState, Schedule, Service, ServiceId, Timing};
use zirbana_ssh::authentication::Auth;
use zirbana_ssh_tests::Container;

use crate::support::{ENGINE, Report, home, machine, succeeded, unique};

// --- [VALUES] --------------------------------------------------------------------------

const MAINTAIN: [&str; 3] = ["maintain", "--json", "production"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Review {
    changes: Vec<Change<Address, IgnoredAny>>,
}

impl Review {
    fn change(&self, address: &str) -> Result<&Change<Address, IgnoredAny>, Box<dyn Error>> {
        let address = address.parse::<Address>()?;
        self.changes.iter().find(|change| change.address == address).ok_or_else(|| format!("missing change for {address}").into())
    }
}

#[derive(Deserialize)]
struct Status {
    instances: Vec<Installation>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Installation {
    machine: Name,
    scope: Scope,
    unit: PathBuf,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn window(host: &machine::Machine, opens: Timestamp, within: &str, daemons: &[Value]) -> std::io::Result<()> {
    let hour = Offset::UTC.to_datetime(opens).hour();
    host.define(&json!([]), &json!({ "maintenance": { "opens": format!("0 {hour} * * *"), "within": within }, "daemons": daemons }))
}

async fn isolate(host: &machine::Machine) -> Result<(), Box<dyn Error>> {
    let (info, version, bridge) = tokio::join!(host.docker.api().info(), host.docker.api().version(), host.docker.network("bridge"));
    let (info, version, bridge) = (Json(info?), Json(version?), Json(bridge?));
    let engine = Router::new().fallback(async move |asked: Uri| match asked.path().rsplit('/').next() {
        Some("info") => info.into_response(),
        Some("version") => version.into_response(),
        Some("bridge") => bridge.into_response(),
        Some("json") if asked.path().ends_with("/containers/json") => Json(json!([])).into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    });
    host.relayed(|socket, _| Ok(AbortOnDropHandle::new(tokio::spawn(axum::serve(UnixListener::bind(socket)?, engine).into_future()))))?;
    Ok(())
}

async fn maintenance_host(upgrade: &str, daemons: &[Value]) -> Result<machine::Machine, Box<dyn Error>> {
    let host = machine::Machine::with_engine("upkeep").await?;
    window(&host, Timestamp::now() - SignedDuration::from_hours(2), "24h", daemons)?;
    host.converge().await?;
    isolate(&host).await?;
    let apt = format!(
        r#"cat > /usr/bin/apt-get <<'EOF'
#!/bin/sh
set -eu
for action do
    case $action in
        update) printf x >> /run/update;;
        upgrade) printf '%s\n' "$INVOCATION_ID" >> /run/upgrade; {upgrade};;
    esac
done
EOF"#
    );
    host.exec(&["sh", "-c", &apt])?;
    Ok(host)
}

async fn deferred(command: &mut Command) -> Result<MaintenanceReport, Box<dyn Error>> {
    let Output { status, stdout, stderr } = timeout(machine::WITHIN, command.output()).await??;
    let diagnostic = String::from_utf8_lossy(&stderr);
    let failed: MaintenanceReport = read(&stdout).map_err(|error| format!("{error} ({status}) {diagnostic}"))?;
    let pending = failed.pending.as_ref().ok_or_else(|| format!("{failed} {diagnostic}"))?;
    assert_eq!(ExitCode::try_from(status), Ok(ExitCode::DataErr), "{failed} {diagnostic}");
    assert!(failed.deferred.keys().eq([pending.name()]), "{failed} {diagnostic}");
    Ok(failed)
}

async fn resume(command: &mut Command) -> Result<MaintenanceReport, Box<dyn Error>> {
    let report = succeeded(timeout(machine::WITHIN, command.output()).await??)?;
    Ok(read(report.as_bytes())?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [MAINTENANCE]

#[tokio::test]
async fn maintenance_resumes_the_failed_upgrade_in_the_next_window_without_repeating_the_update() -> Result<(), Box<dyn Error>> {
    let host = maintenance_host("test -f /run/repaired", &[]).await?;
    let failed = deferred(&mut host.engine(&MAINTAIN)).await?;
    let first = failed.window.ok_or_else(|| failed.to_string())?;
    let attempts = || host.exec(&["cat", "/run/upgrade"]).map(|log| log.lines().count());
    let interrupted = attempts()?;
    assert_eq!((failed.uncertain, interrupted), (None, 1), "{failed}");

    host.exec(&["touch", "/run/repaired"])?;
    window(&host, first.opens, "1h", &[])?;
    let waiting = resume(&mut host.elsewhere(&MAINTAIN)).await?;
    assert!(!waiting.open && waiting.hosts.is_empty(), "{waiting}");
    assert_eq!((&waiting.pending, attempts()?), (&failed.pending, interrupted), "{waiting}");

    window(&host, first.opens + SignedDuration::from_hours(1), "24h", &[])?;
    let resumed = resume(&mut host.engine(&MAINTAIN)).await?;
    let [completed] = resumed.hosts.as_array().ok_or_else(|| resumed.to_string())?;
    assert!(resumed.open && resumed.window.is_some_and(|later| later.opens > first.opens) && resumed.pending.is_none(), "{resumed}");
    assert_eq!(Some(&completed.machine), failed.pending.as_ref(), "{resumed}");
    assert_eq!(host.exec(&["cat", "/run/update"])?.len(), 1, "a successful index refresh ran again");
    assert_eq!(attempts()?, interrupted + 1, "{resumed}");
    Ok(())
}

#[tokio::test]
async fn retrying_a_lost_exit_cannot_replay_a_later_invocation_of_the_same_upgrade() -> Result<(), Box<dyn Error>> {
    let host = maintenance_host(r#"kill -KILL "$PPID""#, &[]).await?;
    let original = host.exec(&["cat", "/etc/machine-id"])?.parse::<Uuid>()?;
    let lost = deferred(&mut host.engine(&MAINTAIN)).await?;
    let first = lost.uncertain.ok_or_else(|| lost.to_string())?;
    assert_eq!((first.attempt.host, first.command), (original, PackageCommand::Security));

    let opened = lost.window.ok_or_else(|| lost.to_string())?.opens;
    window(&host, opened, "1h", &[])?;
    let waiting = deferred(&mut host.elsewhere(&MAINTAIN)).await?;
    assert_eq!((waiting.open, &waiting.pending, waiting.uncertain), (false, &lost.pending, Some(first)), "{waiting}");

    window(&host, opened, "24h", &[])?;
    let mut retry = host.elsewhere(&MAINTAIN);
    retry.args(["--retry", &first.invocation.to_string()]);
    let identify = |id: Uuid| host.exec(&["sh", "-c", r#"printf '%s\n' "$1" > /etc/machine-id"#, "sh", &id.simple().to_string()]);
    identify(Uuid::new_v4())?;
    let replaced = deferred(&mut retry).await;
    identify(original)?;
    let replaced = replaced?;
    assert_eq!((&replaced.pending, replaced.uncertain), (&lost.pending, None), "{replaced}");

    let retried = deferred(&mut retry).await?;
    let second = retried.uncertain.ok_or_else(|| retried.to_string())?;
    assert_eq!((second.attempt, second.command), (first.attempt, first.command));
    assert_ne!(second.invocation, first.invocation);
    let stale = deferred(&mut retry).await?;
    assert_eq!(stale.uncertain, Some(second));

    let resolved = resume(host.engine(&MAINTAIN).args(["--completed", &second.invocation.to_string()])).await?;
    let [completed] = resolved.hosts.as_array().ok_or_else(|| resolved.to_string())?;
    assert_eq!(Some(&completed.machine), lost.pending.as_ref());
    assert!(resolved.pending.is_none() && resolved.uncertain.is_none(), "{resolved}");
    let upgrades = host.exec(&["cat", "/run/upgrade"])?.lines().map(Uuid::parse_str).collect::<Result<Vec<_>, _>>()?;
    assert_eq!(upgrades, [first.invocation, second.invocation]);
    Ok(())
}

#[tokio::test]
async fn an_independent_reboot_after_a_release_restores_each_surviving_daemon_that_can_start() -> Result<(), Box<dyn Error>> {
    let blocker = format!("{RESOURCE_PREFIX}other.service");
    let upgrade = format!("touch /run/reboot-required && systemd-run --unit={blocker} --service-type=exec -- tail -f /dev/null");
    let names = [literal!(Name, "overridden"), literal!(Name, "retained"), literal!(Name, "withdrawn")];
    let daemons = names.each_ref().map(|name| json!({ "id": format!("daemon:{name}"), "command": ["tail", "-f", "/dev/null"] }));
    let host = maintenance_host(&upgrade, &daemons).await?;
    let prefix = service_prefix(&host.project);
    let active = || -> Result<BTreeSet<Name>, Box<dyn Error>> {
        let units = host.exec(&["systemctl", "list-units", "--plain", "--full", "--no-legend", "--state=active", &format!("{prefix}*.service")])?;
        units
            .lines()
            .map(|line| {
                let unit = line.split_ascii_whitespace().next().and_then(|unit| unit.strip_prefix(&prefix)?.strip_suffix(".service"));
                Ok(unit.ok_or_else(|| format!("unexpected service in {line}"))?.parse()?)
            })
            .collect()
    };
    assert_eq!(active()?, BTreeSet::from(names.clone()));
    let waiting = deferred(&mut host.engine(&MAINTAIN)).await?;
    let opens = waiting.window.ok_or_else(|| waiting.to_string())?.opens;
    let second_deferral = deferred(&mut host.elsewhere(&MAINTAIN)).await?;
    assert_eq!(second_deferral.pending, waiting.pending, "{second_deferral}");

    host.exec(&["systemctl", "stop", &blocker])?;
    host.reconnect()?;
    let [first, second, _] = daemons;
    let [overridden, retained, _] = names;
    let survivors = [first, second];
    window(&host, opens, "24h", &survivors)?;
    host.converge().await?;
    window(&host, opens, "1h", &survivors)?;
    isolate(&host).await?;
    let settings = format!("/etc/systemd/system/{prefix}{overridden}.service.d");
    let units = [&overridden, &retained].map(|name| format!("{prefix}{name}.service"));
    host.exec(&["sh", "-c", r#"systemctl stop "$2" "$3" && mkdir "$1" && printf '[Service]\nNice=1\n' > "$1/nice.conf" && systemctl daemon-reload"#, "sh", &settings, &units[0], &units[1]])?;
    assert!(active()?.is_empty());
    host.exec(&["sh", "-c", "cat /proc/sys/kernel/random/uuid > /run/boot-id && mount --bind /run/boot-id /proc/sys/kernel/random/boot_id"])?;

    let incomplete = deferred(&mut host.elsewhere(&MAINTAIN)).await?;
    assert_eq!((&incomplete.pending, active()?), (&waiting.pending, BTreeSet::from([retained.clone()])), "{incomplete}");

    host.exec(&["sh", "-c", r#"rm -r "$1" && systemctl daemon-reload"#, "sh", &settings])?;
    let restored = resume(&mut host.elsewhere(&MAINTAIN)).await?;
    let [completed] = restored.hosts.as_array().ok_or_else(|| restored.to_string())?;
    assert_eq!((restored.open, completed.rebooted, &restored.pending), (false, true, &None), "{restored}");
    assert_eq!(active()?, BTreeSet::from([overridden, retained]));
    Ok(())
}

// --- [SUPERVISION]

#[tokio::test]
async fn a_stopped_daemon_drifts_until_manual_start_has_been_applied() -> Result<(), Box<dyn Error>> {
    let host = machine::Machine::with_engine("startup").await?;
    let agent = Id::<{ Kind::Daemon }>::parse_name("agent")?;
    let address = Address::from(&agent);
    let process = Difference::Process.to_string();
    let declare = |start: Start| host.define(&json!([]), &json!({ "daemons": [{ "id": agent, "command": ["tail", "-f", "/dev/null"], "keep": { "start": start } }] }));
    declare(Start::Boot)?;
    host.converge().await?;
    let unit = format!("{}{}.service", service_prefix(&host.project), agent.name());
    host.exec(&["systemctl", "stop", &unit])?;
    declare(Start::Manual)?;
    let stopped = host.drift().await?;
    let automatic = machine::field(&stopped, &address, &process).ok_or("the stopped boot daemon lost its process comparison")?;
    assert_eq!((automatic.is_drifted(), &automatic.declared), (true, &Reading::Unknown), "{automatic}");

    host.converge().await?;
    declare(Start::Boot)?;
    let edited = host.drift().await?;
    let manual = machine::field(&edited, &address, &process).ok_or("the pending boot requirement has no process comparison")?;
    assert_eq!((manual.is_drifted(), &manual.recorded, &manual.declared), (false, &Reading::Unknown, &automatic.recorded));
    Ok(())
}

#[tokio::test]
async fn a_daemon_takes_a_renewed_certificate_while_it_runs_and_leaves_no_copy_behind() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "load() { cat /etc/shop/tls.pem /etc/shop/tls.key > /run/loaded.next; mv /run/loaded.next /run/loaded; }; trap load HUP; load; while :; do sleep 1 & wait; done";
    let host = machine::Machine::with_engine("certificate").await?;
    let declare = |setting: Option<&str>| {
        let renewed = |name: &str| json!({ "content": { "secret": { "name": name } }, "change": "reload" });
        let files = json!({ "/etc/shop/broker.conf": setting, "/etc/shop/tls.pem": renewed("TLS_CERTIFICATE"), "/etc/shop/tls.key": renewed("TLS_KEY") });
        let daemon = setting.map(|_| json!({ "id": "daemon:broker", "command": ["sh", "-c", SERVE], "files": files }));
        host.define(&json!([]), &json!({ "daemons": daemon.as_slice() }))
    };
    let apply = async |generation: &str| {
        let mut command = host.engine(&["apply", "--json", "production"]);
        command.envs(machine::internet()).env("TLS_CERTIFICATE", format!("certificate {generation}\n")).env("TLS_KEY", format!("key {generation}\n"));
        Report::read(&timeout(machine::WITHIN, command.output()).await??)?.whole()
    };
    let unit = format!("{}broker.service", service_prefix(&host.project));
    let running = || host.exec(&["systemctl", "show", "--property=MainPID", "--value", &unit]);
    let loaded = |generation: &str| host.exec(&["timeout", "20", "sh", "-c", "until grep -q \"key $1\" /run/loaded; do sleep 0.1; done; cat /run/loaded", "sh", generation]);

    declare(Some("one"))?;
    apply("first").await?;
    let started = running()?;
    assert_eq!(loaded("first")?, "certificate first\nkey first");
    assert_eq!(host.exec(&["stat", "-c", "%n %U %a", "/etc/shop/broker.conf", "/etc/shop/tls.key"])?, "/etc/shop/broker.conf root 644\n/etc/shop/tls.key root 600");
    apply("second").await?;
    assert_eq!((loaded("second")?.as_str(), running()?), ("certificate second\nkey second", started.clone()), "the daemon goes on with the renewed pair");
    declare(Some("two"))?;
    apply("second").await?;
    assert_ne!(running()?, started, "a file without a `change` restarts it");
    declare(None)?;
    apply("second").await?;
    assert_eq!(host.exec(&["sh", "-c", "find /etc/shop -type f 2>/dev/null || :"])?, "", "files that nothing declares");
    Ok(())
}

#[tokio::test]
async fn a_missing_host_program_withholds_its_dependent_but_releases_an_independent_daemon() -> Result<(), Box<dyn Error>> {
    let host = machine::Machine::with_engine("unavailable").await?;
    let daemon = Id::<{ Kind::Daemon }>::parse_name;
    let (source, dependent, neighbor) = (daemon("source")?, daemon("reader")?, daemon("exporter")?);
    let declare = |program: &str, lines: &str| {
        let command = |executable: &str| json!([executable, "-n", lines, "-f", "/dev/null"]);
        let tail = command("tail");
        let daemons = json!([
            { "id": source, "command": command(program) },
            { "id": dependent, "command": tail, "after": [source] },
            { "id": neighbor, "command": tail }
        ]);
        host.define(&json!([]), &json!({ "daemons": daemons }))
    };
    let prefix = service_prefix(&host.project);
    let installed = async || {
        let state = host.state().await?;
        let running = |id: &Id<{ Kind::Daemon }>| -> Result<_, Box<dyn Error>> {
            let unit = format!("{prefix}{}.service", id.name());
            let pid = host.exec(&["systemctl", "show", "--property=MainPID", "--value", &unit])?.parse::<NonZero<u32>>()?;
            let request = state.record(&Address::from(id)).and_then(Record::basis).ok_or_else(|| format!("no standing request for {id}"))?;
            Ok((pid, request))
        };
        Ok::<_, Box<dyn Error>>([running(&source)?, running(&dependent)?, running(&neighbor)?])
    };
    declare("tail", "0")?;
    host.converge().await?;
    let [original, reader, (pid, request)] = installed().await?;
    declare(&unique("missing"), "1")?;
    let partial = host.apply().await?;
    let [retained, waiting, (new_pid, updated)] = installed().await?;
    assert_eq!([retained, waiting], [original, reader], "{partial:?}");
    assert_ne!(new_pid, pid, "{partial:?}");
    assert_ne!(updated, request, "{partial:?}");
    let waiting_for = partial.withheld.get(&dependent.to_string()).map(|needs| needs.keys().cloned().collect::<Vec<_>>());
    assert_eq!((partial.status.map(ExitCode::try_from), waiting_for), (Some(Ok(ExitCode::Unavailable)), Some(vec![source.to_string()])), "{partial:?}");
    Ok(())
}

#[tokio::test]
async fn a_host_edit_matching_the_pending_daemon_environment_still_differs_from_the_installed_settings() -> Result<(), Box<dyn Error>> {
    let host = machine::Machine::with_engine("variables").await?;
    let (daemon, key) = ("agent", "REGION");
    let address = format!("daemon:{daemon}").parse::<Address>()?;
    let field = Difference::Variable(key.to_owned()).to_string();
    let declare = |region: &str| {
        let command = ["tail", "-f", "/dev/null"];
        let prerequisite = "daemon:network";
        let daemons = json!([
            { "id": prerequisite, "command": command },
            { "id": address, "command": command, "env": { (key): region }, "after": [prerequisite] }
        ]);
        host.define(&json!([]), &json!({ "daemons": daemons }))
    };
    declare("east")?;
    host.converge().await?;
    let requested = "west";
    declare(requested)?;
    let edited = host.drift().await?;
    let prior = machine::field(&edited, &address, &field).ok_or("no daemon variable comparison after editing the definition")?;

    let unit = format!("{}{daemon}.service", service_prefix(&host.project));
    let files = host.exec(&["systemctl", "show", "--property=EnvironmentFiles", "--value", &unit])?;
    let file = files.split_ascii_whitespace().next().ok_or("no daemon environment file")?;
    host.exec(&["sed", "-i", &format!(r#"s/^{key}=.*/{key}="{requested}"/"#), file])?;
    let changed = host.drift().await?;
    let outside = machine::field(&changed, &address, &field).ok_or("no daemon variable comparison after editing its environment file")?;
    assert_eq!((prior.is_drifted(), &prior.observed, outside.is_drifted(), &outside.observed), (false, &prior.recorded, true, &prior.declared));
    assert_eq!((&outside.recorded, &outside.declared), (&prior.recorded, &prior.declared));
    host.converge().await?;
    assert_eq!(machine::field(&host.drift().await?, &address, &field), None);
    Ok(())
}

#[tokio::test]
async fn a_review_and_a_status_read_the_units_of_a_host_by_the_names_an_apply_gives_them() -> Result<(), Box<dyn Error>> {
    let ((container, client), folder, checkout) = (Container::start().await?, home()?, TempDir::new_in(env!("CARGO_MANIFEST_DIR"))?);
    let Auth::Key(login) = &container.options.auth else { return Err("the container takes a key".into()) };
    let login = login.to_openssh(LineEnding::LF)?;
    let (backend, environment, web) = (Name::try_new(unique("daemons"))?, Name::try_new("production")?, Name::try_new("web")?);
    let daemon = |name: &str, seconds: &str| json!({ "id": format!("daemon:{name}"), "command": ["sleep", seconds], "scope": "system" });
    let capacity = json!({ "ssh": { "host": container.options.host.as_ref(), "port": container.options.port, "user": container.options.user.as_ref() } });
    let target = json!({ "id": format!("machine:{web}"), "capacity": capacity, "connection": { "host": { "hostKey": container.host_key.to_openssh()? } } });
    let run = async |arguments: &[&str]| -> Result<Output, Box<dyn Error>> {
        let mut command = Command::new(ENGINE);
        command.env_clear().envs(std::env::var_os("PATH").map(|path| ("PATH", path))).env("HOME", folder.path());
        command.env("ZIRBANA_MACHINE_WEB_KEY", login.as_str()).current_dir(checkout.path()).kill_on_drop(true);
        Ok(timeout(machine::WITHIN, command.args(arguments).args([environment.as_ref(), "--json"]).output()).await??)
    };
    let planned = async |daemons: &[Value]| -> Result<Review, Box<dyn Error>> {
        let environments = json!([{ "id": format!("environment:{environment}"), "machines": [target], "daemons": daemons }]);
        let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "environments": environments });
        fs_err::write(checkout.path().join("backend.ts"), format!("export default {document};\n"))?;
        let Output { stdout, status, stderr } = run(&["plan"]).await?;
        Ok(read(&stdout).map_err(|error| format!("{error} ({status}) {}", String::from_utf8_lossy(&stderr)))?)
    };

    let absent = planned(&[daemon("agent", "600")]).await?;
    assert_matches!(absent.change("daemon:agent")?, Change { action: Action::Create, reason: Reason::Missing, interruption: Interruption::None, .. });

    let machine = Machine::from(client);
    let home = machine.home().await?;
    let services = manager(machine, &home);
    let prefix = service_prefix(&ownership::project(&backend, &environment));
    let document = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "local": { "daemons": [daemon("agent", "600"), daemon("former", "600")] } });
    let project = Project::from_json(&serde_json::to_vec(&document)?)?;
    let installed = resolved(project.document(), SYSTEM, &NativeNames::default()).map_err(|refusals| refusals.first().to_string())?.daemons;
    let installed = installed.iter().map(|stated| Service { program: "/usr/bin/sleep".to_owned(), ..service(&prefix, stated, &services.home, Path::new("/")) });
    let daily = Schedule { timing: Timing::Interval(Period::from_mins(24 * 60).ok_or("a day has slots")?), within: Duration::from_mins(5) };
    let archive = Service { id: ServiceId::new(format!("{prefix}{BACKUP}"), Scope::System), program: "/usr/bin/true".to_owned(), schedule: Some(daily), .. };
    let installed = installed.chain([archive]).collect::<Vec<_>>();
    services.reconcile(&prefix, &installed, NonZero::<usize>::MIN).await.map_err(|failures| failures.first().to_string())?;

    let changed = planned(&[daemon("agent", "700"), daemon("former", "600")]).await?;
    let edited = changed.change("daemon:agent")?;
    assert_matches!(edited, Change { action: Action::Update, reason: Reason::Unrecorded, interruption: Interruption::Service, .. });
    let digest = container.exec(&["sha256sum", "/usr/bin/sleep"])?;
    let binary = digest.split_ascii_whitespace().next().ok_or("missing digest")?;
    assert_eq!(edited.observed, Some(json!({ "differs": ["ExecStart"], "process": "running", "installed": binary })));

    let held = planned(&[daemon("agent", "600")]).await?;
    assert_matches!(held.change("daemon:agent")?, Change { action: Action::Update, reason: Reason::Unrecorded, interruption: Interruption::None, observed: None, .. });
    assert_matches!(held.change("daemon:former")?, Change { action: Action::Remove, reason: Reason::Undeclared, interruption: Interruption::Service, .. });
    assert_matches!(held.change(&format!("machine:{web}/daemon:{BACKUP}"))?, Change { action: Action::Remove, reason: Reason::Undeclared, .. });

    let restart = ["daemon", "restart", "daemon:agent"];
    let agent = format!("{prefix}agent");
    let status = async || services.status(Scope::System, &agent).await?.ok_or_else(|| Box::<dyn Error>::from("missing agent"));
    let original = status().await?.process;
    succeeded(run(&restart).await?)?;
    let running = status().await?;
    assert_matches!((original, running.process), (ProcessState::Running { pid: before }, ProcessState::Running { pid: after }) if before != after);
    let override_file = running.fragment.ok_or("no loaded unit")?.with_added_extension("d").join("site.conf");
    services.machine.place([(override_file.as_path(), Content::file(b"[Service]\nEnvironment=REGION=west\n", 0o644))], Privilege::Root).await?;
    container.exec(&["systemctl", "daemon-reload"])?;
    assert!(status().await?.drop_ins.contains(&override_file));
    for name in ["agent", BACKUP, "absent"] {
        let output = succeeded(run(&["daemon", "status", &format!("daemon:{name}")]).await?)?;
        let Status { instances } = read(output.as_bytes())?;
        let unit = format!("{prefix}{name}");
        let expected = installed.iter().filter(|service| service.id.name == unit).map(|service| Installation {
            machine: web.clone(),
            scope: service.id.scope,
            unit: services.unit_path(&service.id, service.start),
        });
        assert_eq!(instances, expected.collect::<Vec<_>>(), "{name}");
    }

    let refused = run(&restart).await?;
    assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "{}", String::from_utf8_lossy(&refused.stderr));
    assert_eq!(status().await?.process, running.process);
    Ok(())
}
