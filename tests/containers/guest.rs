use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::machine::Docker;
use zirbana::quantities::Size;
use zirbana_deployment::development::guest::configuration;
use zirbana_deployment::host::paths::{Directory, EngineHome, LIMA_INSTANCE, Location};
use zirbana_lima::instances::Status;
use zirbana_lima::{Change, Instance, Lima, LimaError};
use zirbana_machine::MachineError;
use zirbana_machine::docker::RELEASE;
use zirbana_terminal::process::{CommandError, ExitStatus};

// --- [FIXTURES] ------------------------------------------------------------------------

fn docker(cpus: Option<NonZero<u16>>, memory: Option<NonZero<u64>>) -> Docker { Docker { cpus, memory: memory.map(Size), start: None } }

fn held(status: Status, stated: &Docker, edited: &[(&str, Value)]) -> Instance {
    let mut template = configuration(stated).template();
    template.extend(edited.iter().map(|(key, value)| ((*key).to_owned(), value.clone())));
    Instance { status, errors: Vec::new(), template }
}

fn edited(running: bool, settings: &[(&str, Value)]) -> Change { Change::Edit { running, settings: settings.iter().map(|(key, value)| ((*key).to_owned(), value.clone())).collect() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::decimal_units_fall_to_a_whole_mebibyte(docker(Some(const { NonZero::new(4).unwrap() }), Some(const { NonZero::new(6_000_000_000).unwrap() })), Some(4), "5999951872")]
#[case::under_a_mebibyte_takes_one(docker(None, Some(const { NonZero::new(1_000).unwrap() })), None, "1048576")]
fn guest_size_is_stated_in_whole_mebibytes(#[case] stated: Docker, #[case] cpus: Option<u64>, #[case] memory: &str) {
    let written = configuration(&stated).template();
    assert_eq!((written.get("cpus").and_then(Value::as_u64), written.get("memory").and_then(Value::as_str)), (cpus, Some(memory)), "stated {stated:?}");
}

#[rstest]
#[case::as_kept(Status::Running, &[], Change::Unchanged, true)]
#[case::kept_and_stopped(Status::Stopped, &[], Change::Start, false)]
#[case::other_images_stay(Status::Running, &[("images", json!([]))], Change::Unchanged, true)]
#[case::another_release(Status::Stopped, &[("param", json!({ "release": "29.10" }))], edited(false, &[("param", json!({ "release": RELEASE.to_string() }))]), false)]
#[case::another_size(Status::Running, &[("cpus", json!(1))], edited(true, &[("cpus", json!(4))]), true)]
#[case::another_script(Status::Running, &[("provision", json!([{ "mode": "system", "script": "true" }]))], edited(true, &[("provision", json!([]))]), true)]
#[case::another_forward(Status::Stopped, &[("hostResolver", json!({}))], edited(false, &[("hostResolver", json!({ "hosts": { "host.docker.internal": "host.lima.internal" } }))]), false)]
fn guest_is_started_or_edited_for_each_setting_its_template_lacks(
    #[case] status: Status,
    #[case] kept: &[(&str, Value)],
    #[case] want: Change,
    #[case] keeps_running: bool,
) -> Result<(), Box<dyn core::error::Error>> {
    let stated = docker(Some(const { NonZero::new(4).unwrap() }), Some(const { NonZero::new(6_000_000_000).unwrap() }));
    let planned = configuration(&stated).change(LIMA_INSTANCE, Some(&held(status, &stated, kept)))?;
    assert_eq!((planned.keeps_running(), planned), (keeps_running, want), "kept {kept:?}");
    Ok(())
}

#[test]
fn a_size_that_left_the_definition_returns_to_the_default_of_lima() -> Result<(), Box<dyn core::error::Error>> {
    let kept = held(Status::Running, &docker(Some(const { NonZero::new(6).unwrap() }), None), &[]);
    assert_eq!(configuration(&Docker::default()).change(LIMA_INSTANCE, Some(&kept))?, edited(true, &[("cpus", Value::Null)]));
    assert_eq!(configuration(&Docker::default()).change(LIMA_INSTANCE, None)?, Change::Create);
    Ok(())
}

#[test]
fn a_guest_still_installing_or_broken_is_refused_with_its_reasons() {
    let change = |status, errors: &[&str]| {
        let kept = Instance { errors: errors.iter().map(|&error| error.to_owned()).collect(), ..held(status, &Docker::default(), &[]) };
        configuration(&Docker::default()).change(LIMA_INSTANCE, Some(&kept))
    };
    assert_matches!(change(Status::Installing, &[]), Err(LimaError::Installing { instance }) if instance == "zirbana");
    assert_matches!(change(Status::Broken, &["disk is missing"]), Err(LimaError::Broken { instance, errors }) if instance == "zirbana" && errors == ["disk is missing"]);
}

#[test]
fn a_home_too_deep_for_a_socket_is_refused_where_the_guest_is_acted_on() -> Result<(), LimaError> {
    let room = |home: &str| {
        let lima = EngineHome::User(home.as_ref()).path(Location::Directory(Directory::Lima));
        Lima::new(PathBuf::from("/opt/lima/bin/limactl"), lima, OsStr::new("/usr/bin:/bin"))?.require_socket_room(LIMA_INSTANCE)
    };
    room(&format!("/Users/{}", "é".repeat(24)))?;
    assert_matches!(room(&format!("/Users/{}", "é".repeat(48))), Err(LimaError::SocketPath { instance, .. }) if instance == "zirbana");
    Ok(())
}

#[rstest]
#[case::restart_recovers(0)]
#[case::restart_refused(37)]
#[tokio::test]
async fn an_unsuccessful_lima_edit_restarts_the_predecessor_and_retains_the_edit_error(#[case] restart: i64) -> Result<(), Box<dyn core::error::Error>> {
    let home = tempfile::tempdir()?;
    let layout = EngineHome::User(home.path());
    let lima = layout.path(Location::Directory(Directory::Lima));
    let runner = layout.path(Location::Limactl);
    fs_err::create_dir_all(runner.parent().ok_or("missing Lima binary directory")?)?;
    fs_err::create_dir_all(&lima)?;
    fs_err::write(&runner, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$LIMA_HOME/arguments\"\ncase \"$1\" in\n  edit) exit 23 ;;\n  start) exit {restart} ;;\nesac\n"))?;
    fs_err::set_permissions(&runner, std::fs::Permissions::from_mode(0o700))?;
    let declared = docker(Some(NonZero::<u16>::MIN), None);
    let planned = configuration(&declared).change(LIMA_INSTANCE, Some(&held(Status::Running, &declared, &[("cpus", json!(2))])))?;
    let machine = Lima::new(runner, lima.clone(), OsStr::new("/usr/bin:/bin"))?;
    let outcome = tokio::time::timeout(Duration::from_secs(10), machine.apply(LIMA_INSTANCE, &configuration(&declared), &planned)).await?;
    match restart {
        0 => assert_matches!(outcome, Err(LimaError::Machine(MachineError::Command { source: CommandError { status: ExitStatus::Exited(23), command, .. }, .. })) if command.ends_with("limactl edit")),
        _ => assert_matches!(outcome, Err(LimaError::Restart { failure, restart: refused })
            if matches!(failure.as_ref(), LimaError::Machine(MachineError::Command { source: CommandError { status: ExitStatus::Exited(23), command, .. }, .. }) if command.ends_with("limactl edit"))
                && matches!(refused.as_ref(), LimaError::Machine(MachineError::Command { source: CommandError { status: ExitStatus::Exited(37), command, .. }, .. }) if command.ends_with("limactl start"))),
    }
    assert_eq!(fs_err::read_to_string(lima.join("arguments"))?, "stop\nzirbana\nedit\n--tty=false\n--set\n. += (\"eyJjcHVzIjoxfQ==\" | @base64d | from_json)\nzirbana\nstart\n--tty=false\nzirbana\n");
    Ok(())
}
