use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;

use jiff::{SignedDuration, Timestamp, tz::Offset};
use sysexits::ExitCode;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Daemon, HostFile, Lifecycle, Live, Maintenance, OnChange, ProgramFile, Ready, Signal, Start, Stop, Upkeep, container, daemon, environment, machine, secret, ssh};
use zirbana_deployment::changes::observation::Field;
use zirbana_deployment::machines::daemons::service_prefix;
use zirbana_deployment::plan::drift;
use zirbana_deployment::releases::machines::updates::MaintenanceReport;
use zirbana_deployment::requests::programs::DaemonReport;
use zirbana_deployment::state::availability::UpdateOutcome;
use zirbana_docker_tests::Outage;
use zirbana_provisioning::graph::Interruption;

use crate::support::deployment::{Deployment, HOST};
use crate::support::fixtures::eventually;
use crate::support::programs::{idle_daemon, site};
use crate::support::{BUSYBOX, Invocation, Report, WITHIN};

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DAEMONS]

#[tokio::test]
async fn a_release_changes_the_daemons_it_can_and_leaves_running_what_it_cannot() -> Outcome {
    const SERVE: &str = "load() { cat /etc/shop/tls.pem /etc/shop/tls.key >>/srv/loaded; }; trap load HUP; load; while :; do sleep 1 & wait; done";
    const LOADED: &str = r#"timeout 20 sh -c 'until grep -q "$0" /srv/loaded; do sleep 0.05; done' "$1"; cat /srv/loaded"#;
    let shop = Deployment::start("daemons").await?;
    let [web] = &shop.machines;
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
    let partial = apply("second").await?;
    assert_eq!(
        (ExitCode::try_from(partial.exit), partial.withheld()),
        (Ok(ExitCode::Unavailable), BTreeSet::from(["daemon:reader".to_owned()])),
        "the reader waits for the daemon before it: {partial:?}"
    );
    assert_eq!((processes()?, loaded("key second")?.as_str()), (installed, "certificate first\nkey first\ncertificate second\nkey second"), "the broker takes the whole pair at once: {partial:?}");

    web.exec(&["ln", "-s", "/usr/bin/tail", "/usr/local/bin/indexer"])?;
    apply("second").await?.whole()?;
    let [[broker, former_indexer, former_reader], [kept, indexer, reader]] = [installed, processes()?];
    assert_eq!((kept == broker, indexer == former_indexer, reader == former_reader), (true, false, false), "an apply after the program arrived changes the two that waited for it");
    Ok(())
}

#[tokio::test]
async fn a_daemon_that_hangs_runs_again_without_an_apply_and_a_container_that_hangs_while_somebody_stops_it_does_not() -> Outcome {
    const TURNS: &str = r#"rm -f "$0.stuck" "$0.asked"; until [ -e "$0.stuck" ]; do date +%s >"$0.turn"; sleep 1; done; trap 'touch "$0.asked"' TERM; while :; do sleep 1; done"#;
    const TURNED: &str = r#"test $(($(date +%s) - $(cat "$0.turn"))) -lt 3"#;
    const STOPPED: &str = r#"docker exec "$0" touch /tmp/turns.stuck; timeout 60 docker exec "$0" sh -c 'until [ -e /tmp/turns.asked ]; do sleep 0.1; done'; docker stop "$0""#;
    let shop = Deployment::start("hanging").await?;
    let [web] = &shop.machines;
    let ready = |state: &str| Ready::exec(["sh", "-c", TURNED, state]);
    let live = |state: &str| Live::exec(["sh", "-c", TURNED, state]).every("1s").failures(2);
    let keep = Lifecycle::new().ready(ready("/tmp/turns")).start_timeout("5s").live(live("/tmp/turns")).stop(Stop::new().within("8s"));
    let leaving = container("leaving", BUSYBOX).command(["sh", "-c", TURNS, "/tmp/turns"]).keep(keep);
    let killed = Stop::new().signal(Signal::Kill).within("1s");
    let syncer = daemon("syncer", ["sh", "-c", TURNS, "/run/syncer"]).keep(Lifecycle::new().ready(ready("/run/syncer")).start_timeout("5s").live(live("/run/syncer")).stop(killed));
    shop.deploy(&shop.backend().environments(shop.production().containers(&leaving).daemons(syncer))).await?;
    web.supervises(2)?;

    let process = async || -> Outcome<String> { Ok(web.state_of(&shop.unit("syncer"), "MainPID")?) };
    let (stopped, former) = (web.copy(leaving.address()).await?, process().await?);
    web.exec(&["sh", "-ec", STOPPED, &stopped])?;
    web.exec(&["touch", "/run/syncer.stuck"])?;
    shop.until(WITHIN, process, |now| *now != former && now != "0").await?;
    let state = web.exec(&["docker", "inspect", "--format", "{{.State.Status}}", &stopped])?;
    assert_eq!(state, "exited", "somebody stopped the container after its machine had asked it to end, and the machine restarted the daemon since");
    Ok(())
}

#[tokio::test]
async fn an_apply_without_a_record_takes_over_the_daemons_that_run_and_commands_find_them_by_name() -> Outcome {
    const OVERRIDE: &str = r#"mkdir "$1" && printf '[Service]\nNice=1\n' >"$1/site.conf" && systemctl daemon-reload"#;
    const RESTART: &[&str] = &["daemon", "restart", "daemon:agent", "production"];
    let shop = Deployment::start("unrecorded").await?;
    let [web] = &shop.machines;
    let running = |names: [&str; 2]| shop.backend().environments(shop.production().daemons(names.map(idle_daemon)));
    let (process, units) = (|name: &str| web.state_of(&shop.unit(name), "MainPID"), PathBuf::from("/etc/systemd/system"));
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

// --- [UPKEEP]

#[tokio::test]
async fn a_setting_somebody_changed_on_a_machine_is_drift_until_an_apply_puts_it_right() -> Outcome {
    const BANNER: &str = "/etc/banner";
    const EDIT: &str = r#"printf Closed >"$0" && chmod 0644 "$0" && echo 1024 >/proc/sys/net/core/somaxconn"#;
    let shop = Deployment::start("settings").await?;
    let [web] = &shop.machines;
    let kept = |upkeep: Upkeep| shop.backend().environments(environment("production").machines(machine("web", ssh(web.address().to_string())).upkeep(upkeep)));
    let drifted = async || -> Outcome<BTreeSet<String>> {
        let fields = shop.drift().await?.differences.into_values().flatten();
        Ok(fields.filter(Field::is_drifted).map(|field| field.name).collect())
    };
    shop.deploy(&kept(Upkeep::new().files(BANNER, HostFile::new("Welcome").mode("0640")).sysctls("net.core.somaxconn", "2048"))).await?;
    assert_eq!(shop.state().await?.hosts.values().collect::<Vec<_>>(), [&web.host_key], "the key that a login recorded, as the definition states none");
    web.exec(&["sh", "-ec", EDIT, BANNER])?;
    let edited = ["files./etc/banner.content", "files./etc/banner.mode", "sysctls.net.core.somaxconn"].map(|setting| format!("upkeep.{setting}"));
    assert_eq!(drifted().await?, edited.into());
    shop.converge().await?;
    assert_eq!(web.exec(&["sh", "-ec", r#"stat --format=%a "$0" && cat "$0" /proc/sys/net/core/somaxconn"#, BANNER])?, "640\nWelcome2048");

    let profile = web.exec(&["grep", "-rlFx", "net.core.somaxconn = 2048", "/etc/sysctl.d"])?;
    shop.deploy(&kept(Upkeep::new())).await?;
    web.exec(&["sh", "-ec", EDIT, BANNER])?;
    assert_eq!(drifted().await?, BTreeSet::new(), "an apply without the settings lets go of them");
    web.exec(&["mkdir", &profile])?;
    let (exit, unknown) = shop.engine(&["drift", "production"]).answered::<drift::Report>().await?;
    let unread = unknown.unread.iter().filter_map(|unread| Some(unread.address.as_ref()?.to_string())).collect::<Vec<_>>();
    assert_eq!((exit, unknown.is_drifted(), unread), (ExitCode::Unavailable, false, vec!["machine:web/runtime".to_owned()]), "a profile nobody can read is neither there nor gone");
    Ok(())
}

#[tokio::test]
async fn an_upgrade_that_a_power_loss_cut_off_is_reported_and_runs_again_and_maintenance_waits_after_its_reboot_for_what_it_broke() -> Outcome {
    const MAINTAIN: &[&str] = &["maintain", "production"];
    const APT: &str = r#"#!/bin/sh
        for word do
            test "$word" = upgrade || continue
            printf x >>/srv/upgrades
            test "$(cat /srv/upgrades)" != x || exec sleep infinity
            mv /srv/bin /srv/former && touch /run/reboot-required
        done"#;
    let shop = Deployment::start("maintained").await?;
    let [web] = &shop.machines;
    let (page, prefix) = (site("web", "open"), service_prefix(&shop.project));
    let opens = format!("0 {} * * *", Offset::UTC.to_datetime(Timestamp::now() - SignedDuration::from_hours(2)).hour());
    let agent = idle_daemon("agent");
    let [importer, exporter] = ["importer", "exporter"].map(|name| daemon(name, ["/srv/bin/tail", "-f", "/dev/null"]).start(Start::Manual));
    let maintained = |daemons: &[&Daemon], within: &str| {
        let production = shop.serving(&page.select("web"), web).daemons(daemons.iter().copied()).maintenance(Maintenance::new(opens.as_str(), within));
        shop.backend().apps(&page).environments(production)
    };
    let active = || -> io::Result<BTreeSet<String>> {
        let listed = web.exec(&["systemctl", "list-units", "--plain", "--full", "--no-legend", "--state=active", &format!("{prefix}*.service")])?;
        Ok(listed.lines().filter_map(|line| line.split_ascii_whitespace().next()).map(str::to_owned).collect())
    };
    let upgrades = || web.exec(&["cat", "/srv/upgrades"]);
    let boot = || web.exec(&["cat", "/proc/sys/kernel/random/boot_id"]);
    web.system.exec(&["sh", "-ec", "cat >/usr/local/bin/apt-get && chmod +x /usr/local/bin/apt-get && mkdir /srv/bin && cp /usr/bin/tail /srv/bin"], APT)?;
    shop.deploy(&maintained(&[&agent, &importer, &exporter], "24h")).await?;
    let (containers, running) = (web.components().await?, active()?);
    assert!(running.contains(&shop.unit("agent")), "{running:?}");
    assert!(!shop.drift().await?.is_drifted(), "a daemon whose start is left to an operator is no drift while it stands still");

    let mut maintaining = shop.engine(MAINTAIN).start()?;
    maintaining.until(eventually(async || Ok(upgrades()?))).await??;
    drop(maintaining);
    web.interrupt(Outage::PowerLoss).await?.end().await?;
    shop.declare(&maintained(&[&agent, &importer, &exporter], "1h"))?;
    let (exit, lost) = shop.elsewhere(MAINTAIN).answered::<MaintenanceReport>().await?;
    assert_eq!((exit, lost.window, &lost.pending, upgrades()?.as_str()), (ExitCode::DataErr, None, &None, "x"), "a closed window brings the host back, reports it and starts nothing: {lost}");

    shop.until(WITHIN, async || web.components().await, |returned| *returned == containers).await?;
    web.exec(&["systemctl", "start", &shop.unit("exporter"), &shop.unit("importer")])?;
    let former_boot = boot()?;
    shop.declare(&maintained(&[&agent, &importer, &exporter], "24h"))?;
    let (exit, waiting) = shop.engine(MAINTAIN).answered::<MaintenanceReport>().await?;
    let reason = waiting.deferred.values().next().ok_or_else(|| waiting.to_string())?;
    assert_eq!((exit, boot()? != former_boot, upgrades()?.as_str()), (ExitCode::Unavailable, true, "xx"), "the host restarted after its upgrade, and the run is not finished: {waiting}");
    assert_eq!((active()?, web.components().await?), (running.clone(), containers), "what can start is back: {waiting}");
    assert_eq!(web.served(HOST).await?, "open", "visitors get the page although two daemons did not start: {waiting}");
    assert!(waiting.pending.is_some() && ["daemon:exporter", "daemon:importer"].iter().all(|daemon| reason.contains(daemon)), "the report names each daemon that did not return: {waiting}");

    web.exec(&["mv", "/srv/former", "/srv/bin"])?;
    shop.deploy(&maintained(&[&agent, &importer], "1h")).await?;
    let (exit, returned) = shop.elsewhere(MAINTAIN).answered::<MaintenanceReport>().await?;
    let outcomes = returned.hosts.values().map(|update| &update.outcome).collect::<Vec<_>>();
    assert_eq!((exit, returned.window, outcomes, &returned.pending), (ExitCode::Ok, None, vec![&UpdateOutcome::Restarted], &None), "{returned}");
    assert_eq!(active()?, &running | &BTreeSet::from([shop.unit("importer")]), "{returned}");
    Ok(())
}
