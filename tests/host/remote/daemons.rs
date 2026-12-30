use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::PathBuf;
use std::process::Output;

use jiff::{SignedDuration, Timestamp, tz::Offset};
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::reference::{Address, Kind};
use zirbana_deployment::changes::comparison::Reading;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::releases::machines::updates::MaintenanceReport;
use zirbana_deployment::state::availability::UpdateOutcome;
use zirbana_docker_tests::Outage;
use zirbana_provisioning::graph::{Action, Interruption, Reason};
use zirbana_service_manager::plan::Difference;

use crate::support::checkout::with;
use crate::support::deployment::{Deployment, WITHIN, answering, app, field, internet};
use crate::support::machines::Machine;
use crate::support::{BUSYBOX, Report, succeeded};

// --- [VALUES] --------------------------------------------------------------------------

const MAINTAIN: [&str; 3] = ["maintain", "--json", "production"];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Review {
    changes: Vec<Planned>,
}

#[derive(Deserialize)]
struct Planned {
    address: Address,
    action: Action,
    reason: Reason,
    interruption: Interruption,
}

#[derive(Deserialize)]
struct Status {
    instances: Vec<Installation>,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Installation {
    machine: Name,
    unit: PathBuf,
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn window(opens: Timestamp, within: &str) -> Value { json!({ "opens": format!("0 {} * * *", Offset::UTC.to_datetime(opens).hour()), "within": within }) }

fn replace_apt(web: &Machine, script: &str) -> io::Result<()> { web.system.exec(&["sh", "-ec", "cat >/usr/local/bin/apt-get && chmod +x /usr/local/bin/apt-get"], script).map(drop) }

async fn maintained(command: &mut Command) -> Result<(ExitCode, MaintenanceReport), Box<dyn Error>> {
    let Output { status, stdout, stderr } = timeout(WITHIN, command.output()).await??;
    let report = read(&stdout).map_err(|error| format!("{error} ({status}) {}", String::from_utf8_lossy(&stderr)))?;
    Ok((ExitCode::try_from(status)?, report))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RELEASES]

#[tokio::test]
async fn a_release_changes_the_daemons_it_can_and_leaves_running_what_it_cannot() -> Result<(), Box<dyn Error>> {
    const SERVE: &str = "load() { cat /etc/shop/tls.pem /etc/shop/tls.key >>/srv/loaded; }; trap load HUP; load; while :; do sleep 1 & wait; done";
    const LOADED: &str = r#"timeout 20 sh -c 'until grep -q "$0" /srv/loaded; do sleep 0.05; done' "$1"; cat /srv/loaded"#;
    let shop = Deployment::start("daemons").await?;
    let [web] = &shop.machines;
    let (data, prefix) = (EngineHome::System.path(Location::Data).display().to_string(), service_prefix(&shop.project));
    web.exec(&["sh", "-ec", r#"mkdir -p "$1" && mount -t tmpfs -o size=256k tmpfs "$1""#, "sh", &data])?;
    let define = |indexer: &str, lines: &str| {
        let renewed = |secret: &str| json!({ "content": { "secret": { "name": secret } }, "change": "reload" });
        let daemons = json!([
            { "id": "daemon:broker", "command": ["sh", "-c", SERVE], "files": { "/etc/shop/tls.pem": renewed("TLS_CERTIFICATE"), "/etc/shop/tls.key": renewed("TLS_KEY") } },
            { "id": "daemon:indexer", "command": [indexer, "-n", lines, "-f", "/dev/null"] },
            { "id": "daemon:reader", "command": ["tail", "-n", lines, "-f", "/dev/null"], "after": ["daemon:indexer"] }
        ]);
        shop.define(&json!([]), &json!({ "daemons": daemons }))
    };
    let apply = async |generation: &str| -> Result<Report, Box<dyn Error>> {
        let mut command = shop.engine(&["apply", "--json", "production"]);
        command.envs(internet()).env("TLS_CERTIFICATE", format!("certificate {generation}\n")).env("TLS_KEY", format!("key {generation}\n"));
        Report::read(&timeout(WITHIN, command.output()).await??)
    };
    let units = ["broker", "indexer", "reader"].map(|daemon| format!("{prefix}{daemon}.service"));
    let processes = || -> Result<[NonZero<u32>; 3], Box<dyn Error>> {
        let shown = web.exec(&["systemctl", "show", "--property=MainPID", "--value", &units[0], &units[1], &units[2]])?;
        let running = shown.split_ascii_whitespace().map(str::parse).collect::<Result<Vec<_>, _>>().map_err(|error| format!("{error} among {shown:?}"))?;
        Ok(<[_; 3]>::try_from(running).map_err(|running| format!("expected three daemons, found {running:?}"))?)
    };
    let loaded = |key: &str| web.exec(&["sh", "-c", LOADED, "sh", key]);

    define("tail", "0")?;
    apply("first").await?.whole()?;
    let installed = processes()?;
    assert_eq!(
        (loaded("key first")?.as_str(), web.exec(&["stat", "--format=%U %a", "/etc/shop/tls.key"])?.as_str()),
        ("certificate first\nkey first", "root 600"),
        "the pair, and who can read its key"
    );

    define("indexer", "1")?;
    web.exec(&["sh", "-c", r#"! dd if=/dev/zero of="$1/filler" bs=4k count=128 2>/dev/null"#, "sh", &data])?;
    let full = apply("second").await?;
    assert!(full.failures.iter().any(|failure| failure.to_ascii_lowercase().contains("no space left on device")), "no failure names the full disk: {full:?}");
    assert_eq!((processes()?, loaded("key first")?.as_str()), (installed, "certificate first\nkey first"), "{full:?}");

    web.exec(&["rm", &format!("{data}/filler")])?;
    let partial = apply("second").await?;
    let needs = partial.withheld.get("daemon:reader").map(|needs| needs.keys().map(String::as_str).collect::<Vec<_>>());
    assert_eq!((partial.status.map(ExitCode::try_from), needs), (Some(Ok(ExitCode::Unavailable)), Some(vec!["daemon:indexer"])), "{partial:?}");
    assert_eq!((processes()?, loaded("key second")?.as_str()), (installed, "certificate first\nkey first\ncertificate second\nkey second"), "the broker takes the whole pair at once: {partial:?}");

    web.exec(&["ln", "-s", "/usr/bin/tail", "/usr/local/bin/indexer"])?;
    apply("second").await?.whole()?;
    let [[broker, former_indexer, former_reader], [kept, indexer, reader]] = [installed, processes()?];
    assert_eq!((kept == broker, indexer == former_indexer, reader == former_reader), (true, false, false), "an apply after the program arrived changes the two that waited for it");

    shop.define(&json!([]), &json!({}))?;
    apply("second").await?.whole()?;
    let left = web.exec(&["sh", "-c", r#"find /etc/shop /etc/systemd/system -name 'tls.*' -o -name "$1*" 2>/dev/null || :"#, "sh", &prefix])?;
    assert_eq!(left, "", "files and units of daemons nobody declares");
    Ok(())
}

// --- [LIVENESS]

#[tokio::test]
async fn programs_that_hang_run_again_without_an_apply_unless_somebody_stops_them() -> Result<(), Box<dyn Error>> {
    const TURNS: &str = r#"rm -f "$0.stuck" "$0.asked"; until [ -e "$0.stuck" ]; do date +%s >"$0.turn"; sleep 1; done; trap 'touch "$0.asked"' TERM; while :; do sleep 1; done"#;
    const TURNED: &str = r#"test $(($(date +%s) - $(cat "$0.turn"))) -lt 3"#;
    const RESTARTED: &str =
        r#"timeout 60 sh -c 'until [ "$(docker inspect --format "{{.State.StartedAt}}" "$0")" != "$1" ] && [ "$(systemctl show --property=MainPID --value "$2")" != "$3" ]; do sleep 0.2; done' "$@""#;
    const STOPPED: &str = r#"docker exec "$0" touch "$1.stuck"; timeout 60 docker exec "$0" sh -c 'until [ -e "$0.asked" ]; do sleep 0.1; done' "$1"; docker stop "$0""#;
    let shop = Deployment::start("hanging").await?;
    let [web] = &shop.machines;
    let program = |state: &str, stop: &Value| {
        let probe = json!({ "exec": ["sh", "-c", TURNED, state] });
        let keep = json!({ "ready": with(probe.clone(), &json!({ "within": "5s" })), "live": with(probe, &json!({ "every": "1s", "failures": 2 })), "stop": stop });
        json!({ "command": ["sh", "-c", TURNS, state], "keep": keep })
    };
    let (killed, asked) = (json!({ "signal": "KILL", "within": "1s" }), json!({ "within": "8s" }));
    let worker = with(program("/tmp/worker", &killed), &json!({ "id": "container:worker", "image": BUSYBOX }));
    let leaving = with(program("/tmp/leaving", &asked), &json!({ "id": "container:leaving", "image": BUSYBOX }));
    let syncer = with(program("/run/syncer", &killed), &json!({ "id": "daemon:syncer" }));
    let define = |start: &str| {
        let indexer = json!({ "id": "daemon:indexer", "command": ["tail", "-f", "/dev/null"], "keep": { "start": start } });
        shop.define(&json!([]), &json!({ "containers": [worker, leaving], "daemons": [syncer, indexer] }))
    };
    let unit = |name: &str| format!("{}{name}.service", service_prefix(&shop.project));
    define("boot")?;
    shop.converge().await?;
    web.supervises(3)?;

    let ([worker, leaving], [syncer, indexer]) = (["worker", "leaving"].map(|name| shop.project.container_name(name)), ["syncer", "indexer"].map(unit));
    web.exec(&["sh", "-ec", STOPPED, &leaving, "/tmp/leaving"])?;
    let started = web.exec(&["docker", "inspect", "--format", "{{.State.StartedAt}}", &worker])?;
    let process = web.exec(&["systemctl", "show", "--property=MainPID", "--value", &syncer])?;
    web.exec(&["sh", "-ec", r#"docker exec "$0" touch /tmp/worker.stuck; touch /run/syncer.stuck"#, &worker])?;
    web.exec(&["sh", "-c", RESTARTED, "sh", &worker, started.trim(), &syncer, process.trim()])?;
    let stopped = web.exec(&["docker", "inspect", "--format", "{{.State.Status}}", &leaving])?;
    assert_eq!(stopped.trim(), "exited", "somebody stopped the container after its machine had asked it to end, and the machine restarted others since");
    web.exec(&["systemctl", "stop", &indexer])?;
    define("manual")?;
    let (daemon, process) = ("daemon:indexer".parse::<Address>()?, Difference::Process.to_string());
    let reported = async || -> Result<_, Box<dyn Error>> {
        let report = shop.drift().await?;
        let compared = field(&report, &daemon, &process).ok_or_else(|| format!("nothing is reported of the process: {report:?}"))?;
        Ok((compared.is_drifted(), compared.declared.clone(), compared.recorded.clone()))
    };
    let (is_drifted, declared, running) = reported().await?;
    assert_eq!((is_drifted, declared), (true, Reading::Unknown), "a daemon that somebody stopped, until its start is theirs");
    shop.converge().await?;
    assert_eq!(web.exec(&["systemctl", "show", "--property=MainPID", "--value", &indexer])?.trim(), "0", "an apply that hands the start to an operator runs a daemon they stopped");
    define("boot")?;
    assert_eq!(reported().await?, (false, running, Reading::Unknown), "nobody changed the machine, and the next apply would start the daemon");
    Ok(())
}

// --- [HOSTS]

#[tokio::test]
async fn an_apply_without_a_record_takes_over_the_daemons_that_run_and_commands_find_them_by_name() -> Result<(), Box<dyn Error>> {
    const OVERRIDE: &str = r#"mkdir "$1" && printf '[Service]\nNice=1\n' >"$1/site.conf" && systemctl daemon-reload"#;
    let shop = Deployment::start("unrecorded").await?;
    let [web] = &shop.machines;
    let define = |names: [&str; 2]| shop.define(&json!([]), &json!({ "daemons": names.map(|name| json!({ "id": format!("daemon:{name}"), "command": ["tail", "-f", "/dev/null"] })) }));
    let unit = |name: &str| format!("{}{name}.service", service_prefix(&shop.project));
    let process = |name: &str| web.exec(&["systemctl", "show", "--property=MainPID", "--value", &unit(name)]);
    let command = async |action: &str, name: &str| timeout(WITHIN, shop.engine(&["daemon", action, &format!("daemon:{name}"), "production", "--json"]).output()).await;
    let status = async |name: &str| -> Result<Vec<Installation>, Box<dyn Error>> { Ok(read::<Status>(succeeded(command("status", name).await??)?.as_bytes())?.instances) };
    define(["agent", "former"])?;
    shop.converge().await?;
    let agent = process("agent")?;

    fs_err::remove_dir_all(EngineHome::User(&shop.path("home")).path(Location::Store))?;
    define(["agent", "importer"])?;
    let Review { changes } = serde_path_to_error::deserialize(shop.plan().await?)?;
    let planned = changes.into_iter().filter(|change| change.address.kind() == Kind::Daemon).map(|change| (change.address.to_string(), (change.action, change.reason, change.interruption)));
    let expected = [
        ("daemon:agent", (Action::Update, Reason::Unrecorded, Interruption::None)),
        ("daemon:former", (Action::Remove, Reason::Undeclared, Interruption::Service)),
        ("daemon:importer", (Action::Create, Reason::Missing, Interruption::None)),
    ];
    assert_eq!(planned.collect::<BTreeMap<_, _>>(), BTreeMap::from(expected.map(|(address, change)| (address.to_owned(), change))));
    shop.converge().await?;
    assert_eq!((process("agent")?, process("former")?), (agent.clone(), "0".to_owned()), "the declared daemon was never interrupted");
    let installed = Installation { machine: literal!(Name, "web"), unit: PathBuf::from("/etc/systemd/system").join(unit("importer")) };
    assert_eq!([status("importer").await?, status("former").await?], [vec![installed], Vec::new()]);

    succeeded(command("restart", "agent").await??)?;
    let restarted = process("agent")?;
    assert_ne!(restarted, agent);
    web.exec(&["sh", "-ec", OVERRIDE, "sh", &format!("/etc/systemd/system/{}.d", unit("agent"))])?;
    let refused = command("restart", "agent").await??;
    assert_eq!((ExitCode::try_from(refused.status), process("agent")?), (Ok(ExitCode::DataErr), restarted), "a unit somebody overrides is left to them: {}", String::from_utf8_lossy(&refused.stderr));
    Ok(())
}

// --- [MAINTENANCE]

#[tokio::test]
async fn an_upgrade_cut_off_by_a_power_loss_is_reported_and_runs_again_in_an_open_window() -> Result<(), Box<dyn Error>> {
    const APT: &str = r#"#!/bin/sh
        for word do
            case $word in
                update) printf x >>/srv/refreshes;;
                upgrade) printf x >>/srv/upgrades; test "$(cat /srv/upgrades)" != x || { echo >/srv/upgrading; exec sleep infinity; };;
            esac
        done"#;
    let shop = Deployment::start("power-loss").await?;
    let [web] = &shop.machines;
    let opens = Timestamp::now() - SignedDuration::from_hours(2);
    let open_for = |within: &str| shop.define(&json!([]), &json!({ "maintenance": window(opens, within) }));
    let runs = || web.exec(&["sh", "-c", "cat /srv/refreshes; printf ' '; cat /srv/upgrades"]);
    replace_apt(web, APT)?;
    web.exec(&["mkfifo", "/srv/upgrading"])?;
    open_for("24h")?;
    shop.converge().await?;
    let (mut maintaining, system) = (shop.engine(&MAINTAIN), web.system.clone());
    let upgrading = spawn_blocking(move || system.exec(&["timeout", "60", "cat", "/srv/upgrading"], ""));
    tokio::select! {
        ended = maintaining.output() => return Err(format!("maintenance ended before its upgrade began: {:?}", ended?).into()),
        began = upgrading => drop(began??),
    }
    web.interrupt(Outage::PowerLoss).await?.end().await?;

    open_for("1h")?;
    let (code, lost) = maintained(&mut shop.elsewhere(&MAINTAIN)).await?;
    assert_eq!(
        (code, lost.window, &lost.pending, lost.deferred.len(), runs()?.as_str()),
        (ExitCode::DataErr, None, &None, 1, "x x"),
        "a closed window brings the host back, reports it and starts nothing: {lost}"
    );

    open_for("24h")?;
    let (code, finished) = maintained(&mut shop.engine(&MAINTAIN)).await?;
    let outcomes = finished.hosts.values().map(|update| &update.outcome).collect::<Vec<_>>();
    assert_eq!((code, outcomes, &finished.pending, runs()?.as_str()), (ExitCode::Ok, vec![&UpdateOutcome::Completed], &None, "xx xx"), "from the refresh on: {finished}");
    Ok(())
}

#[tokio::test]
async fn a_reboot_brings_back_what_ran_and_maintenance_waits_for_what_its_upgrade_broke() -> Result<(), Box<dyn Error>> {
    const APT: &str = r#"#!/bin/sh
        case " $* " in *' upgrade '*) mv /srv/bin /srv/former && touch /run/reboot-required;; esac"#;
    let shop = Deployment::start("reboot").await?;
    let [web] = &shop.machines;
    let (prefix, opens) = (service_prefix(&shop.project), Timestamp::now() - SignedDuration::from_hours(2));
    let unit = |name: &str| format!("{prefix}{name}.service");
    let agent = json!({ "id": "daemon:agent", "command": ["tail", "-f", "/dev/null"] });
    let [importer, exporter] = ["importer", "exporter"].map(|name| json!({ "id": format!("daemon:{name}"), "command": ["/srv/bin/tail", "-f", "/dev/null"], "keep": { "start": "manual" } }));
    let define = |daemons: &[&Value], within: &str| {
        let environment = with(shop.routed("app:web/process:serve"), &json!({ "daemons": daemons, "maintenance": window(opens, within) }));
        shop.define(&json!([app("web", &json!({}), &json!({ "serve": answering("open") }))]), &environment)
    };
    let active = || -> io::Result<BTreeSet<String>> {
        let listed = web.exec(&["systemctl", "list-units", "--plain", "--full", "--no-legend", "--state=active", &format!("{prefix}*.service")])?;
        Ok(listed.lines().filter_map(|line| line.split_ascii_whitespace().next()).map(str::to_owned).collect())
    };
    let boot = || web.exec(&["cat", "/proc/sys/kernel/random/boot_id"]);
    replace_apt(web, APT)?;
    web.exec(&["sh", "-ec", "mkdir /srv/bin && cp /usr/bin/tail /srv/bin"])?;
    define(&[&agent, &importer, &exporter], "24h")?;
    shop.converge().await?;
    let broken = BTreeSet::from([unit("exporter"), unit("importer")]);
    broken.iter().try_for_each(|unit| web.exec(&["systemctl", "start", unit]).map(drop))?;
    let (running, containers, former_boot) = (active()?, web.components().await?, boot()?);
    assert!(broken.is_subset(&running) && running.contains(&unit("agent")), "{running:?}");

    let (code, waiting) = maintained(&mut shop.engine(&MAINTAIN)).await?;
    let reason = waiting.deferred.values().next().ok_or_else(|| waiting.to_string())?;
    assert_eq!((code, boot()? != former_boot), (ExitCode::Unavailable, true), "the host restarted, and the run is not finished: {waiting}");
    assert_eq!((active()?, web.components().await?), (&running - &broken, containers), "what can start is back: {waiting}");
    assert_eq!(web.served("example.org").await?, "open", "visitors get the page although two daemons did not start: {waiting}");
    assert!(waiting.pending.is_some() && ["daemon:exporter", "daemon:importer"].iter().all(|daemon| reason.contains(daemon)), "the report names each daemon that did not return: {waiting}");

    web.exec(&["mv", "/srv/former", "/srv/bin"])?;
    define(&[&agent, &importer], "1h")?;
    shop.converge().await?;
    let (code, returned) = maintained(&mut shop.elsewhere(&MAINTAIN)).await?;
    let outcomes = returned.hosts.values().map(|update| &update.outcome).collect::<Vec<_>>();
    assert_eq!((code, returned.window, outcomes, &returned.pending), (ExitCode::Ok, None, vec![&UpdateOutcome::Restarted], &None), "{returned}");
    let withdrawn = BTreeSet::from([unit("exporter")]);
    assert_eq!((active()?, web.served("example.org").await?.as_str()), (&running - &withdrawn, "open"), "{returned}");
    Ok(())
}
