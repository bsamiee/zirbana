use core::iter;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp, tz::Offset};
use sysexits::ExitCode;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Daemon, Lifecycle, Live, Maintenance, OnChange, ProgramFile, Ready, Signal, Start, Stop, Supervision, container, daemon, secret};
use zirbana_deployment::changes::comparison::Reading;
use zirbana_deployment::host::paths::{EngineHome, Location};
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::releases::machines::updates::MaintenanceReport;
use zirbana_deployment::requests::programs::DaemonReport;
use zirbana_deployment::state::availability::UpdateOutcome;
use zirbana_docker_tests::Outage;
use zirbana_provisioning::graph::Interruption;
use zirbana_service_manager::plan::Difference;

use crate::support::deployment::{Deployment, HOST, field};
use crate::support::fixtures::eventually;
use crate::support::programs::{idle_daemon, site};
use crate::support::{BUSYBOX, Invocation, Report, WITHIN};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [RELEASES]

#[tokio::test]
async fn a_release_changes_the_daemons_it_can_and_leaves_running_what_it_cannot() -> Outcome {
    const SERVE: &str = "load() { cat /etc/shop/tls.pem /etc/shop/tls.key >>/srv/loaded; }; trap load HUP; load; while :; do sleep 1 & wait; done";
    const LOADED: &str = r#"timeout 20 sh -c 'until grep -q "$0" /srv/loaded; do sleep 0.05; done' "$1"; cat /srv/loaded"#;
    let shop = Deployment::start("daemons").await?;
    let [web] = &shop.machines;
    let data = EngineHome::System.path(Location::Data).display().to_string();
    web.exec(&["sh", "-ec", r#"mkdir -p "$1" && mount -t tmpfs -o size=256k tmpfs "$1""#, "sh", &data])?;
    let declare = |indexer: &str, lines: &str| {
        let renewed = |name: &str| ProgramFile::new(secret(name)).change(OnChange::Reload);
        let broker = daemon("broker", ["sh", "-c", SERVE]).files("/etc/shop/tls.pem", renewed("TLS_CERTIFICATE")).files("/etc/shop/tls.key", renewed("TLS_KEY"));
        let indexer = daemon("indexer", [indexer, "-n", lines, "-f", "/dev/null"]);
        let reader = daemon("reader", ["tail", "-n", lines, "-f", "/dev/null"]).after(&indexer);
        shop.declare(&shop.backend().environments(shop.production().daemons([broker, indexer, reader])))
    };
    let apply = async |generation: &str| -> Outcome<Report> {
        let mut command = shop.engine(&["apply", "production"]);
        command.env("TLS_CERTIFICATE", format!("certificate {generation}\n")).env("TLS_KEY", format!("key {generation}\n")).report().await
    };
    let units = ["broker", "indexer", "reader"].map(|daemon| shop.unit(daemon));
    let processes = || units.each_ref().try_map(|unit| -> Outcome<NonZero<u32>> { Ok(web.state_of(unit, "MainPID")?.parse()?) });
    let loaded = |key: &str| web.exec(&["sh", "-c", LOADED, "sh", key]);

    declare("tail", "0")?;
    apply("first").await?.whole()?;
    let installed = processes()?;
    assert_eq!(
        (loaded("key first")?.as_str(), web.exec(&["stat", "--format=%U %a", "/etc/shop/tls.key"])?.as_str()),
        ("certificate first\nkey first", "root 600"),
        "the pair, and who can read its key"
    );

    declare("indexer", "1")?;
    web.exec(&["sh", "-c", r#"! dd if=/dev/zero of="$1/filler" bs=4k count=128 2>/dev/null"#, "sh", &data])?;
    let full = apply("second").await?;
    assert!(full.failures().iter().any(|failure| failure.to_ascii_lowercase().contains("no space left on device")), "no failure names the full disk: {full:?}");
    assert_eq!((processes()?, loaded("key first")?.as_str()), (installed, "certificate first\nkey first"), "{full:?}");

    web.exec(&["rm", &format!("{data}/filler")])?;
    let partial = apply("second").await?;
    let needs = partial.outcome.withheld().map(|(address, needs)| (address.to_string(), needs.keys().map(ToString::to_string).collect::<Vec<_>>())).collect::<Vec<_>>();
    assert_eq!((ExitCode::try_from(partial.exit), needs), (Ok(ExitCode::Unavailable), vec![("daemon:reader".to_owned(), vec!["daemon:indexer".to_owned()])]), "{partial:?}");
    assert_eq!((processes()?, loaded("key second")?.as_str()), (installed, "certificate first\nkey first\ncertificate second\nkey second"), "the broker takes the whole pair at once: {partial:?}");

    web.exec(&["ln", "-s", "/usr/bin/tail", "/usr/local/bin/indexer"])?;
    apply("second").await?.whole()?;
    let [[broker, former_indexer, former_reader], [kept, indexer, reader]] = [installed, processes()?];
    assert_eq!((kept == broker, indexer == former_indexer, reader == former_reader), (true, false, false), "an apply after the program arrived changes the two that waited for it");
    Ok(())
}

// --- [LIVENESS]

#[tokio::test]
async fn programs_that_hang_run_again_without_an_apply_unless_somebody_stops_them() -> Outcome {
    const TURNS: &str = r#"rm -f "$0.stuck" "$0.asked"; until [ -e "$0.stuck" ]; do date +%s >"$0.turn"; sleep 1; done; trap 'touch "$0.asked"' TERM; while :; do sleep 1; done"#;
    const TURNED: &str = r#"test $(($(date +%s) - $(cat "$0.turn"))) -lt 3"#;
    const STOPPED: &str = r#"docker exec "$0" touch /tmp/turns.stuck; timeout 60 docker exec "$0" sh -c 'until [ -e /tmp/turns.asked ]; do sleep 0.1; done'; docker stop "$0""#;
    let shop = Deployment::start("hanging").await?;
    let [web] = &shop.machines;
    let ready = |state: &str| Ready::exec(["sh", "-c", TURNED, state]).within("5s");
    let live = |state: &str| Live::exec(["sh", "-c", TURNED, state]).every("1s").failures(2);
    let killed = Stop::new().signal(Signal::Kill).within("1s");
    let [worker, leaving] = [("worker", killed.clone()), ("leaving", Stop::new().within("8s"))].map(|(name, stop)| {
        let keep = Lifecycle::new().ready(ready("/tmp/turns")).live(live("/tmp/turns")).stop(stop);
        container(name, BUSYBOX).command(["sh", "-c", TURNS, "/tmp/turns"]).keep(keep)
    });
    let syncer = daemon("syncer", ["sh", "-c", TURNS, "/run/syncer"]).keep(Supervision::new().ready(ready("/run/syncer")).live(live("/run/syncer")).stop(killed));
    let starting = |start: Start| {
        let indexer = idle_daemon("indexer").keep(Supervision::new().start(start));
        shop.backend().environments(shop.production().containers([&worker, &leaving]).daemons([&syncer, &indexer]))
    };
    shop.deploy(&starting(Start::Automatic)).await?;
    web.supervises(3)?;

    let (hanging, stopped) = (web.copy(worker.address()).await?, web.copy(leaving.address()).await?);
    let inspect = |container: &str, field: &str| web.exec(&["docker", "inspect", "--format", field, container]);
    let started = async || -> Outcome<_> { Ok([inspect(&hanging, "{{.State.StartedAt}}")?, web.state_of(&shop.unit("syncer"), "MainPID")?]) };
    web.exec(&["sh", "-ec", STOPPED, &stopped])?;
    let former = started().await?;
    web.exec(&["sh", "-ec", r#"docker exec "$0" touch /tmp/turns.stuck; touch /run/syncer.stuck"#, &hanging])?;
    shop.until(WITHIN, started, |now| iter::zip(now, &former).all(|(now, former)| now != former)).await?;
    assert_eq!(inspect(&stopped, "{{.State.Status}}")?, "exited", "somebody stopped the container after its machine had asked it to end, and the machine restarted others since");

    web.exec(&["systemctl", "stop", &shop.unit("indexer")])?;
    shop.declare(&starting(Start::Manual))?;
    let (indexer, process) = ("daemon:indexer".parse::<Address>()?, Difference::Process.to_string());
    let reported = async || -> Outcome<_> {
        let report = shop.drift().await?;
        let compared = field(&report, &indexer, &process).ok_or_else(|| format!("nothing is reported of the process: {report:?}"))?;
        Ok((compared.is_drifted(), compared.declared.clone(), compared.recorded.clone()))
    };
    let (is_drifted, declared, running) = reported().await?;
    assert_eq!((is_drifted, declared), (true, Reading::Unknown), "a daemon that somebody stopped, until its start is theirs");
    shop.converge().await?;
    assert_eq!(web.state_of(&shop.unit("indexer"), "MainPID")?, "0", "an apply that hands the start to an operator runs a daemon they stopped");
    shop.declare(&starting(Start::Automatic))?;
    assert_eq!(reported().await?, (false, running, Reading::Unknown), "nobody changed the machine, and the next apply would start the daemon");
    Ok(())
}

// --- [HOSTS]

#[tokio::test]
async fn an_apply_without_a_record_takes_over_the_daemons_that_run_and_commands_find_them_by_name() -> Outcome {
    const OVERRIDE: &str = r#"mkdir "$1" && printf '[Service]\nNice=1\n' >"$1/site.conf" && systemctl daemon-reload"#;
    const RESTART: &[&str] = &["daemon", "restart", "daemon:agent", "production"];
    let shop = Deployment::start("unrecorded").await?;
    let [web] = &shop.machines;
    let units = PathBuf::from("/etc/systemd/system");
    let running = |names: [&str; 2]| shop.backend().environments(shop.production().daemons(names.map(idle_daemon)));
    let process = |name: &str| web.state_of(&shop.unit(name), "MainPID");
    let installed = async |daemon: &str| -> Outcome<Vec<_>> {
        let DaemonReport { instances, .. } = shop.answer(&["daemon", "status", daemon, "production"]).await?;
        Ok(instances.into_iter().map(|instance| (instance.machine, instance.unit)).collect())
    };
    shop.deploy(&running(["agent", "former"])).await?;
    let agent = process("agent")?;

    shop.lose_state()?;
    shop.declare(&running(["agent", "importer"]))?;
    let (plan, daemons) = (shop.review().await?, ["daemon:agent", "daemon:former"].try_map(str::parse::<Address>)?);
    let interruptions = daemons.each_ref().map(|daemon| plan.interruptions().get(&daemon).copied());
    assert_eq!(interruptions, [Some(Interruption::None), Some(Interruption::Service)], "what a person reads before both are found: {plan:?}");
    shop.converge().await?;
    assert_eq!([process("agent")?, process("former")?], [agent.as_str(), "0"], "the declared daemon was never interrupted, and the other one has ended");
    let importer = (Some(literal!(Name, "web")), units.join(shop.unit("importer")));
    assert_eq!([installed("daemon:importer").await?, installed("daemon:former").await?], [vec![importer], Vec::new()]);

    shop.answer::<DaemonReport>(RESTART).await?;
    let restarted = process("agent")?;
    assert_ne!(restarted, agent);
    web.exec(&["sh", "-ec", OVERRIDE, "sh", &units.join(format!("{}.d", shop.unit("agent"))).display().to_string()])?;
    shop.engine(RESTART).refused(ExitCode::DataErr).await?;
    assert_eq!(process("agent")?, restarted, "a unit somebody overrides is left to them");
    Ok(())
}

// --- [MAINTENANCE]

#[tokio::test]
async fn an_upgrade_that_a_power_loss_cut_off_is_reported_and_runs_again_and_maintenance_waits_after_its_reboot_for_what_it_broke() -> Outcome {
    const MAINTAIN: &[&str] = &["maintain", "production"];
    const APT: &str = r#"#!/bin/sh
        for word do
            case $word in
                update) printf x >>/srv/refreshes;;
                upgrade)
                    printf x >>/srv/upgrades
                    test "$(cat /srv/upgrades)" != x || { touch /srv/upgrading; exec sleep infinity; }
                    mv /srv/bin /srv/former && touch /run/reboot-required;;
            esac
        done"#;
    let shop = Deployment::start("maintained").await?;
    let [web] = &shop.machines;
    let (page, prefix) = (site("web", "open"), service_prefix(&shop.project));
    let opens = format!("0 {} * * *", Offset::UTC.to_datetime(Timestamp::now() - SignedDuration::from_hours(2)).hour());
    let agent = idle_daemon("agent");
    let [importer, exporter] = ["importer", "exporter"].map(|name| daemon(name, ["/srv/bin/tail", "-f", "/dev/null"]).keep(Supervision::new().start(Start::Manual)));
    let maintained = |daemons: &[&Daemon], within: &str| {
        let production = shop.serving(&page, web).daemons(daemons.iter().copied()).maintenance(Maintenance::new(opens.as_str(), within));
        shop.backend().apps(&page).environments(production)
    };
    let active = || -> io::Result<BTreeSet<String>> {
        let listed = web.exec(&["systemctl", "list-units", "--plain", "--full", "--no-legend", "--state=active", &format!("{prefix}*.service")])?;
        Ok(listed.lines().filter_map(|line| line.split_ascii_whitespace().next()).map(str::to_owned).collect())
    };
    let runs = || web.exec(&["sh", "-c", "cat /srv/refreshes; printf ' '; cat /srv/upgrades"]);
    let boot = || web.exec(&["cat", "/proc/sys/kernel/random/boot_id"]);
    web.system.exec(&["sh", "-ec", "cat >/usr/local/bin/apt-get && chmod +x /usr/local/bin/apt-get && mkdir /srv/bin && cp /usr/bin/tail /srv/bin"], APT)?;
    shop.deploy(&maintained(&[&agent, &importer, &exporter], "24h")).await?;
    let (containers, running) = (web.components().await?, active()?);
    assert!(running.contains(&shop.unit("agent")), "{running:?}");

    let mut maintaining = shop.engine(MAINTAIN).start()?;
    maintaining.until(eventually(async || Ok(web.exec(&["test", "-e", "/srv/upgrading"])?))).await??;
    drop(maintaining);
    web.interrupt(Outage::PowerLoss).await?.end().await?;
    shop.declare(&maintained(&[&agent, &importer, &exporter], "1h"))?;
    let (exit, lost) = shop.elsewhere(MAINTAIN).answered::<MaintenanceReport>().await?;
    assert_eq!(
        (exit, lost.window, &lost.pending, lost.deferred.len(), runs()?.as_str()),
        (ExitCode::DataErr, None, &None, 1, "x x"),
        "a closed window brings the host back, reports it and starts nothing: {lost}"
    );

    shop.until(WITHIN, async || web.components().await, |returned| *returned == containers).await?;
    web.exec(&["systemctl", "start", &shop.unit("exporter"), &shop.unit("importer")])?;
    let former_boot = boot()?;
    shop.declare(&maintained(&[&agent, &importer, &exporter], "24h"))?;
    let (exit, waiting) = shop.engine(MAINTAIN).answered::<MaintenanceReport>().await?;
    let reason = waiting.deferred.values().next().ok_or_else(|| waiting.to_string())?;
    assert_eq!(
        (exit, boot()? != former_boot, runs()?.as_str()),
        (ExitCode::Unavailable, true, "xx xx"),
        "the upgrade ran from its refresh on, the host restarted, and the run is not finished: {waiting}"
    );
    assert_eq!((active()?, web.components().await?), (running.clone(), containers), "what can start is back: {waiting}");
    assert_eq!(web.served(HOST).await?, "open", "visitors get the page although two daemons did not start: {waiting}");
    assert!(waiting.pending.is_some() && ["daemon:exporter", "daemon:importer"].iter().all(|daemon| reason.contains(daemon)), "the report names each daemon that did not return: {waiting}");

    web.exec(&["mv", "/srv/former", "/srv/bin"])?;
    shop.deploy(&maintained(&[&agent, &importer], "1h")).await?;
    let (exit, returned) = shop.elsewhere(MAINTAIN).answered::<MaintenanceReport>().await?;
    let outcomes = returned.hosts.values().map(|update| &update.outcome).collect::<Vec<_>>();
    assert_eq!((exit, returned.window, outcomes, &returned.pending), (ExitCode::Ok, None, vec![&UpdateOutcome::Restarted], &None), "{returned}");
    let repaired = BTreeSet::from([shop.unit("importer")]);
    assert_eq!((active()?, web.served(HOST).await?.as_str()), (&running | &repaired, "open"), "{returned}");
    Ok(())
}
