use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::path::{Path, PathBuf};

use rstest::rstest;
use zirbana_machine::Machine;
use zirbana_service_manager::{ActiveState, Manager, ProcessState, Scope, ServiceError, ServiceManager, ServiceStatus};
use zirbana_ssh_tests::with_host;

use super::fixtures::{PREFIX, SYNC, home, services};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn answered(manager: Manager, exit: u32, output: &str) -> Result<Result<ServiceStatus, ServiceError>, Box<dyn Error>> {
    let output = output.as_bytes().to_vec();
    with_host(
        move |_| (exit, output.clone()),
        async |host| {
            let services = ServiceManager { machine: Machine::from(host), ..services(manager, Path::new(home(manager))) };
            Ok(services.status(Scope::System, SYNC).await)
        },
    )
    .await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::job_running_beside_a_failed_run(
    Manager::Launchd,
    0,
    "{\n\t\"Label\" = \"example.sync\";\n\t\"LastExitStatus\" = 512;\n\t\"PID\" = 71692;\n};\n",
    ProcessState::Running { pid: const { NonZero::new(71_692).unwrap() } }
)]
#[case::job_exited_three_beside_a_nested_process_id(
    Manager::Launchd,
    0,
    "{\n\t\"_AdditionalProperties\" = {\n\t\t\"PID\" = 999;\n\t};\n\t\"LastExitStatus\" = 768;\n};\n",
    ProcessState::Exited { code: 3 }
)]
#[case::job_aborted_with_a_core_dump(
    Manager::Launchd,
    0,
    "{\n\t\"LastExitStatus\" = 134;\n};\n",
    ProcessState::Signalled { signal: const { NonZero::new(6).unwrap() } }
)]
#[case::job_not_loaded(Manager::Launchd, 113, "Could not find service \"example.sync\" in domain for port\n", ProcessState::NotLoaded)]
#[case::unit_exited_two(Manager::Systemd, 0, "MainPID=0\nExecMainCode=1\nExecMainStatus=2\n", ProcessState::Exited { code: 2 })]
#[case::unit_dumped_by_abort_in_another_order(
    Manager::Systemd,
    0,
    "ExecMainStatus=6\nNeedDaemonReload=no\nExecMainCode=3\nMainPID=0\n",
    ProcessState::Signalled { signal: const { NonZero::new(6).unwrap() } }
)]
#[case::unit_never_loaded(Manager::Systemd, 0, "MainPID=0\nExecMainCode=0\nExecMainStatus=0\n", ProcessState::NotLoaded)]
#[case::unit_not_found(Manager::Systemd, 4, "LoadState=not-found\n", ProcessState::NotLoaded)]
#[tokio::test]
async fn a_status_tells_a_running_exited_signalled_and_unloaded_service_apart(
    #[case] manager: Manager,
    #[case] exit: u32,
    #[case] output: &str,
    #[case] want: ProcessState,
) -> Result<(), Box<dyn Error>> {
    assert_eq!(answered(manager, exit, output).await??, ServiceStatus { process: want, ..ServiceStatus::default() });
    Ok(())
}

#[rstest]
#[case::launchctl_exit_of_neither_list_nor_absence(Manager::Launchd, 5, "{\n\t\"PID\" = 42;\n};")]
#[case::job_stopped_by_a_signal(Manager::Launchd, 0, "{\n\t\"LastExitStatus\" = 4991;\n};")]
#[case::unit_with_no_code(Manager::Systemd, 0, "MainPID=0\nExecMainStatus=0\n")]
#[case::unreadable_reload_state(Manager::Systemd, 0, "MainPID=224\nExecMainCode=0\nExecMainStatus=0\nNeedDaemonReload=unknown\n")]
#[tokio::test]
async fn an_unreadable_status_fails_with_its_service_and_exit(#[case] manager: Manager, #[case] exit: u32, #[case] output: &str) -> Result<(), Box<dyn Error>> {
    assert_matches!(answered(manager, exit, output).await?, Err(ServiceError::Status { manager: by, service, exit: ended, .. }) if by == manager && service == SYNC && ended == exit);
    Ok(())
}

#[tokio::test]
async fn a_unit_status_lists_its_overrides_and_restarts() -> Result<(), Box<dyn Error>> {
    let drop_ins = ["/usr/lib/systemd/system/service.d/10-all.conf", "/etc/systemd/system/example.sync.service.d/20-operator.conf", "/run/systemd/system/example.sync.service.d/30-incident.conf"];
    let native = format!(
        "MainPID=4242\nExecMainCode=1\nExecMainStatus=17\nNeedDaemonReload=yes\nActiveState=active\nUnitFileState=enabled\nNRestarts=3\n\
         FragmentPath=/etc/systemd/system/example.sync.service\nDropInPaths={}\n",
        drop_ins.join(" ")
    );
    assert_eq!(
        answered(Manager::Systemd, 0, &native).await??,
        ServiceStatus {
            process: ProcessState::Running { pid: const { NonZero::new(4_242).unwrap() } },
            needs_reload: true,
            drop_ins: drop_ins.map(PathBuf::from).to_vec(),
            active: Some(ActiveState::Active),
            enabled: Some(true),
            fragment: Some(PathBuf::from("/etc/systemd/system/example.sync.service")),
            masked: false,
            restarts: Some(3),
        }
    );
    Ok(())
}

#[tokio::test]
async fn launchd_observation_keeps_the_loaded_labels_of_its_prefix_and_marks_the_disabled_one() -> Result<(), Box<dyn Error>> {
    let domain = [
        "gui/501 = {",
        "\ttype = login",
        "\tendpoint destination = com.apple.xpc.launchd.domain.user.501",
        "\tservices = {",
        "\t\t   17473      1 \tcom.apple.Finder",
        "\t\t       0      - \texample.sync",
        "\t\t   20474     -1 \texample.idler",
        "\t\t       0      0 \texample.idler-old",
        "\t\t       0      0 \texample.stray",
        "\t\t       0      0 \texamples.sync",
        "\t}",
        "",
        "\texternally-hosted endpoints = {",
        "\t\t0x100263    M   A   example.relay",
        "\t}",
        "",
        "\tdisabled services = {",
        "\t\t\"example.stray\" => enabled",
        "\t\t\"example.idler\" => disabled",
        "\t}",
        "",
        "\tproperties = gui | gui login",
        "}",
    ]
    .join("\n");
    let reply = move |command: &str| match command {
        "id -u" => (0, b"501\n".to_vec()),
        "launchctl print gui/501" => (0, domain.clone().into_bytes()),
        "launchctl print system" => (0, b"system = {\n\tservices = {\n\t}\n}".to_vec()),
        listed if listed.starts_with("launchctl list ") => (0, b"{\n\t\"LastExitStatus\" = 0;\n};\n".to_vec()),
        read if read.starts_with("sh -c ") => (0, Vec::new()),
        other => (127, other.as_bytes().to_vec()),
    };
    with_host(reply, async |host| {
        let services = ServiceManager { machine: Machine::from(host), ..services(Manager::Launchd, Path::new("/Users/dev")) };
        let observed = services.observe(PREFIX, &[], NonZero::<usize>::MIN).await.map_err(|failures| failures.first().to_string())?;
        let enabled = observed.services.into_iter().map(|(id, status)| (id.scope, id.name, status.enabled)).collect::<Vec<_>>();
        assert_eq!(enabled, [("idler", Some(false)), ("idler-old", None), ("stray", None), ("sync", None)].map(|(name, state)| (Scope::User, format!("{PREFIX}{name}"), state)));
        Ok(())
    })
    .await
}
