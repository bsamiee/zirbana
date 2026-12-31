use core::num::NonZero;
use core::{assert_matches, error::Error, iter, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use itertools::Itertools;
use nonempty_collections::{NEVec, nev};
use proptest::collection::{btree_map, vec};
use proptest::sample::select;
use proptest::strategy::{Strategy, ValueTree};
use proptest::{bool::weighted, test_runner::TestRunner};
use zirbana_machine::commands::shell;
use zirbana_service_manager::supervision::{Attempts, Check, Limits, Restart, Scope, Signal, Stop};
use zirbana_service_manager::units::{DropIn, KillMode, Limit, MountUnit, NotifyAccess, ServiceType, ServiceUnit, SliceUnit, Unit, UnitName, UnitOptions, UnitType, Units};
use zirbana_service_manager::{Activation, Readiness, Service, ServiceError, ServiceId, ServiceStatus, Trigger};
use zirbana_ssh::{Client, ClientConfig};
use zirbana_ssh_tests::Container;

use super::fixtures::{Host, manager, pending, settles, sleeper};
use crate::fixtures::{HOURLY, PREFIX, first};

// --- [FIXTURES] ------------------------------------------------------------------------

fn stated() -> impl Strategy<Value = Service> {
    const TEXT: &str = r#"[ahx4é🦀 \t\n\r\x1b\\'"$%;#}{-]{0,8}"#;
    let variables = btree_map(select(vec!["PATH", "lower", "_Under9"]), TEXT, 0..3);
    let texts = ("[a-z]{12}", [r#"[ahé🦀 \\'"$%;#}{-]{0,8}"#, "[ahé🦀 $%;#}{-]{0,8}"], vec(TEXT, 0..5), variables);
    let settings = (
        select(Scope::ALL.to_vec()),
        select(vec![Activation::Automatic, Activation::Automatic, Activation::OnRequest]),
        select(vec![Restart::Never, Restart::OnFailure, Restart::Always]),
        select(vec![None, Some("example.web"), Some("elsewhere.absent")]),
        weighted(0.2),
        weighted(0.2),
    );
    (texts, settings).prop_map(|((name, [folder, program], words, environment), (scope, start, restart, after, is_scheduled, is_over))| {
        let folder = format!("/home/trial/{folder}{name}");
        let runner = vec!["/usr/bin/touch".to_owned(), format!("{folder}/ready")];
        let readiness = Readiness::Check { check: Check::Tcp(NonZero::<u16>::MIN), within: Duration::from_secs(100), runner };
        let (user, attempts) = match scope {
            Scope::User => (None, Attempts::Unlimited),
            Scope::System => (Some("trial".to_owned()), Attempts::Count(const { NonZero::new(5).unwrap() })),
        };
        let trigger = match (is_scheduled, is_over) {
            (true, _) => Trigger::Schedule { schedule: HOURLY, .. },
            (false, true) => Trigger::Continuous { restart, .. },
            (false, false) => Trigger::Continuous { restart, attempts, readiness: Some(readiness), .. },
        };
        let script = if is_over { ":" } else { "while :; do /usr/bin/sleep 600; done" };
        Service {
            id: ServiceId::new(format!("{PREFIX}{name}"), scope),
            program: format!("/home/trial/{program}{name}.sh"),
            arguments: ["-c", script, "sh"].map(str::to_owned).into_iter().chain(words).collect(),
            environment: environment.into_iter().map(|(variable, value)| (variable.to_owned(), value)).collect(),
            working_directory: Some(folder.into()),
            user,
            after: after.map(str::to_owned).into_iter().collect(),
            limits: Limits { memory: NonZero::new(1 << 30), cpus: NonZero::new(2), files: NonZero::new(4096) },
            background: true,
            start,
            trigger,
            stop: Stop { signal: Some(Signal::Hup), within: Duration::ZERO },
            ..
        }
    })
}

fn script(line: &str) -> NEVec<String> { nev!["/bin/sh".to_owned(), "-c".to_owned(), line.to_owned()] }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SERVICES]

#[tokio::test]
async fn services_receive_what_they_state_to_the_byte_return_after_a_reboot_and_leave_nothing_behind() -> Result<(), Box<dyn Error>> {
    const SETTINGS: &str = "Type=exec\nMemoryMax=1073741824\nCPUQuotaPerSecUSec=2s\nLimitNOFILE=4096\nNice=1\nIOSchedulingClass=3\nUnitFileState=enabled
KillSignal=1\nTimeoutStartUSec=1min 50s\nTimeoutStopUSec=1us\nRestartUSec=1s\nRestartSteps=5\nRestartMaxDelayUSec=32s";
    const PLACES: &str = r#"while test $# -gt 0; do mkdir "$1" && ln -s /bin/sh "$2" || exit; shift 2; done"#;
    const RECEIVED: &str = r#"cd "/proc/$1" && test -e cwd/ready && cat cmdline && printf '\1' && cat environ && printf '\1' && readlink -n cwd"#;
    let (container, _) = Container::start().await?;
    let client = Client::open(ClientConfig { max_sessions: NonZero::<usize>::MIN, ..container.options.clone() }).await?;
    let mut host = Host { container, services: manager(client.into()).await? };
    host.services.user.state = host.services.home.join(r"st[a]te* 5%\d");
    let drawn = vec(stated(), 60).new_tree(&mut TestRunner::deterministic()).map_err(|reason| reason.to_string())?.current();
    let places = drawn.iter().flat_map(|service| service.working_directory.clone().into_iter().chain([PathBuf::from(&service.program)]));
    host.services.machine.exec(shell(PLACES).args(places)).await?;
    let wanted = drawn.into_iter().chain([sleeper("web", Scope::System, "600")]).collect::<Vec<_>>();
    host.apply(&wanted).await?;
    settles(&<[Vec<String>; 2]>::default(), async || Ok(pending(host.group(), &wanted).await?)).await?;

    let [user, system] = [host.services.installed(PREFIX, Scope::User).await, host.services.installed(PREFIX, Scope::System).await];
    let installed = iter::chain(user.map_err(first)?, system.map_err(first)?).filter_map(|unit| Some((unit.service, unit.command?))).collect::<BTreeMap<_, _>>();
    let is_running = |service: &&Service| service.start == Activation::Automatic && matches!(service.trigger, Trigger::Continuous { readiness: Some(_), .. });
    for Service { id, program, arguments, environment, working_directory, .. } in wanted.iter().filter(is_running) {
        let (manager, own) = match id.scope {
            Scope::User => ("--user", "StartLimitIntervalUSec=0"),
            Scope::System => ("--system", "User=trial\nStartLimitBurst=5\nStartLimitIntervalUSec=infinity"),
        };
        let shown = host.services.machine.text(["systemctl", manager, "show", &format!("{}.service", id.name)]).await?;
        let shown = shown.lines().collect::<BTreeSet<_>>();
        let absent = iter::chain(SETTINGS.lines(), own.lines()).filter(|line| !shown.contains(line)).collect::<Vec<_>>();
        assert_eq!(absent, [""; 0], "{id} is shown as {shown:#?}");
        let is_online = shown.iter().filter_map(|line| line.strip_prefix("Wants=")).flat_map(|wanted| wanted.split(' ')).any(|unit| unit == "network-online.target");
        assert_eq!(is_online, id.scope == Scope::System, "{id} waits for the network where its manager knows it");
        let pid = shown.iter().find_map(|line| line.strip_prefix("MainPID=")).ok_or("systemd shows the main process")?;
        let received = String::from_utf8(host.services.machine.root().exec(shell(RECEIVED).args([pid])).await?)?;
        let [line, variables, folder] = received.split('\x01').collect_array().ok_or("a command, its variables and its folder")?;
        let received_variables = variables.split_terminator('\0').collect::<BTreeSet<_>>();
        let missing = environment.iter().map(|(name, value)| format!("{name}={value}")).filter(|expected| !received_variables.contains(expected.as_str())).collect::<Vec<_>>();
        let command = iter::once(program).chain(arguments).map(String::as_str).collect::<Vec<_>>();
        assert!(installed.get(id).is_some_and(|words| command.iter().all(|word| words.contains(*word))), "{command:?} of {id} is read back as {:?}", installed.get(id));
        assert_eq!((line.split_terminator('\0').collect::<Vec<_>>(), missing, Some(&PathBuf::from(folder))), (command, Vec::new(), working_directory.as_ref()), "{id}");
    }

    host.services.machine = host.container.reboot().await?.into();
    settles(&<[Vec<String>; 2]>::default(), async || Ok(pending(host.group(), &wanted).await?)).await?;
    host.apply(&[]).await?;
    assert_eq!(host.left().await?, (Vec::new(), Vec::new()), "withdrawn services leave nothing but the lock of their owner");
    assert_eq!(host.sh("ls /var/lib/systemd/linger")?, "", "no login setting changed");
    Ok(())
}

// --- [UNITS]

#[tokio::test]
async fn units_run_as_declared_until_somebody_overrides_them_and_leave_nothing_behind() -> Result<(), Box<dyn Error>> {
    const SETTINGS: &str = "Type=notify\nKillMode=process\nDelegate=yes\nTasksMax=infinity\nSlice=example.slice\nStartLimitIntervalUSec=0\nUnitFileState=enabled";
    const OVERRIDE: &str = r"mkdir -p /etc/systemd/system/service.d && printf '[Service]\nNice=5\n' > /etc/systemd/system/service.d/nice.conf && systemctl daemon-reload";
    let host = Host::start().await?;
    let units = Units::connect(&host.services.machine, Scope::System).await?;
    let mount = Unit { definition: MountUnit { what: "tmpfs".to_owned(), r#where: "/srv/my data-é".into(), r#type: Some("tmpfs".to_owned()), .. }.into(), .. };
    let slice = Unit { definition: SliceUnit { name: "example".to_owned(), memory_max: Some(Limit::At(const { NonZero::new(1 << 30).unwrap() })), .. }.into(), .. };
    let program = ServiceUnit {
        name: "example".to_owned(),
        r#type: ServiceType::Notify,
        exec_start: vec![script(r#"printf %s "$SHARE" > /tmp/share && systemd-notify --ready && exec sleep 600"#).into()],
        notify_access: Some(NotifyAccess::All),
        environment: [("SHARE".to_owned(), r#"50% of "$HOME" \ é"#.to_owned())].into(),
        kill_mode: Some(KillMode::Process),
        delegate: Some(true),
        tasks_max: Some(Limit::Infinity),
        slice: Some(slice.name()),
        ..
    };
    let options = UnitOptions { start_limit_interval: Some(Limit::At(Duration::ZERO)), .. };
    let (name, mounted) = (UnitName::new("example", UnitType::Service), mount.name());
    let declared = [slice, mount, Unit { definition: program.into(), options, wanted_by: [UnitName::new("multi-user", UnitType::Target)].into() }];
    units.install(&declared).await?;
    units.start([&name, &mounted]).await?;
    assert_eq!(host.sh("mountpoint --quiet '/srv/my data-é' && cat /tmp/share")?, r#"50% of "$HOME" \ é"#);
    let shown = host.sh("systemctl show example.service")?;
    let shown = shown.lines().collect::<BTreeSet<_>>();
    assert_eq!(SETTINGS.lines().filter(|line| !shown.contains(line)).collect::<Vec<_>>(), [""; 0], "{shown:#?}");

    host.sh(OVERRIDE)?;
    let running = units.status(&name).await?;
    assert_eq!((units.are_installed(&declared).await?, running.drop_ins), (true, Vec::new()), "settings for every service override none");
    assert_matches!(running.memory_bytes, Some(1..));
    host.sh(&OVERRIDE.replace("service.d", "example.service.d"))?;
    assert!(!units.are_installed(&declared).await?);
    let foreign = Path::new("/etc/systemd/system/example.service.d/nice.conf");
    assert_matches!(units.install(&declared).await, Err(ServiceError::NotLoaded { unit, overrides, .. }) if unit == name.to_string() && overrides == [foreign]);

    host.sh("rm -r /etc/systemd/system/example.service.d; systemctl kill --signal=KILL example.service; until systemctl is-failed --quiet example.service; do sleep 0.1; done")?;
    units.remove(&declared).await?;
    assert_eq!([units.status(&name).await?, units.status(&mounted).await?], [ServiceStatus::default(), ServiceStatus::default()]);
    assert_eq!(host.sh("find /etc/systemd/system -name 'example.*'")?, "");
    Ok(())
}

#[tokio::test]
async fn a_unit_of_a_package_takes_a_disk_it_waits_for_and_restarts_without_what_requires_it() -> Result<(), Box<dyn Error>> {
    const PACKAGED: &str = r"
        cd /usr/lib/systemd/system
        printf '[Service]\nExecStart=/usr/bin/sleep 600\n[Install]\nWantedBy=multi-user.target\n' > base.service
        printf '[Unit]\nRequires=base.service\nAfter=base.service\n[Service]\nExecStart=/usr/bin/sleep 600\n' > server.service
        systemctl daemon-reload";
    const MOUNTS: &str = "busctl --json=short get-property org.freedesktop.systemd1 /org/freedesktop/systemd1/unit/base_2eservice org.freedesktop.systemd1.Unit RequiresMountsFor";
    let host = Host::start().await?;
    let units = Units::connect(&host.services.machine, Scope::System).await?;
    let [base, server] = ["base", "server"].map(|name| UnitName::new(name, UnitType::Service));
    host.sh(PACKAGED)?;
    units.enable([&base]).await?;
    assert_matches!(units.enable([&server]).await, Err(ServiceError::Bus { .. }), "its package says nowhere what starts it");
    let own = DropIn { name: "example".to_owned(), unit: base.clone(), .. };
    let waiting = UnitOptions { requires_mounts_for: ["/srv/a disk".into()].into(), .. };
    units.install([&DropIn { options: waiting, exec_start: Some(nev!["/usr/bin/sleep".to_owned(), "700".to_owned()].into()), ..own.clone() }]).await?;
    units.start([&server]).await?;
    assert_eq!((host.sh(MOUNTS)?.as_str(), units.status(&base).await?.enabled), (r#"{"type":"as","data":["/srv/a disk"]}"#, Some(true)));

    let processes = async || Ok::<_, ServiceError>([units.status(&base).await?.process, units.status(&server).await?.process]);
    let before = processes().await?;
    units.restart_alone(&base).await?;
    let after = processes().await?;
    assert_eq!((before[0] == after[0], before[1] == after[1]), (false, true), "{before:?}, then {after:?}");
    units.install([&own]).await?;
    assert_eq!(host.sh("systemctl show --value --property=DropInPaths base.service")?, "");
    Ok(())
}
