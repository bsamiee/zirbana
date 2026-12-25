use core::assert_matches;
use core::num::NonZero;
use std::ffi::OsStr;
use std::path::PathBuf;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::local::Docker;
use zirbana::quantities::Size;
use zirbana_deployment::development::guest::configuration;
use zirbana_deployment::host::paths::{Directory, EngineHome, LIMA_INSTANCE, Location};
use zirbana_lima::instances::Status;
use zirbana_lima::{Change, Instance, Lima, LimaError};
use zirbana_machine::docker::RELEASE;

// --- [FIXTURES] ------------------------------------------------------------------------

fn docker(cpus: Option<NonZero<u16>>, memory: Option<NonZero<u64>>) -> Docker { Docker { cpus, memory: memory.map(Size), start: None } }

fn held(status: Status, stated: &Docker, edited: &[(&str, Value)]) -> Instance {
    let mut template = configuration(stated).template();
    template.extend(edited.iter().map(|(key, value)| ((*key).to_owned(), value.clone())));
    Instance { status, template }
}

fn edited(running: bool, settings: &[(&str, Value)]) -> Change {
    let settings = settings.iter().map(|(key, value)| ((*key).to_owned(), value.clone())).collect();
    match running {
        true => Change::Restart(settings),
        false => Change::Edit(settings),
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::decimal_units_fall_to_a_whole_mebibyte(docker(Some(const { NonZero::new(4).unwrap() }), Some(const { NonZero::new(6_000_000_000).unwrap() })), Some(4), "5999951872")]
#[case::under_a_mebibyte_takes_one(docker(None, Some(const { NonZero::new(1_000).unwrap() })), None, "1048576")]
fn guest_size_is_stated_in_whole_mebibytes(#[case] stated: Docker, #[case] cpus: Option<u64>, #[case] memory: &str) {
    let written = configuration(&stated).template();
    assert_eq!((written.get("cpus").and_then(Value::as_u64), written.get("memory").and_then(Value::as_str)), (cpus, Some(memory)), "stated {stated:?}");
}

#[rstest]
#[case::as_kept(Status::Running, &[], Change::Unchanged)]
#[case::kept_and_stopped(Status::Stopped, &[], Change::Start)]
#[case::other_images_stay(Status::Running, &[("images", json!([]))], Change::Unchanged)]
#[case::another_release(Status::Stopped, &[("param", json!({ "release": "29.10" }))], edited(false, &[("param", json!({ "release": RELEASE.to_string() }))]))]
#[case::another_size(Status::Running, &[("cpus", json!(1))], edited(true, &[("cpus", json!(4))]))]
#[case::another_script(Status::Running, &[("provision", json!([{ "mode": "system", "script": "true" }]))], edited(true, &[("provision", json!([]))]))]
#[case::another_forward(Status::Stopped, &[("hostResolver", json!({}))], edited(false, &[("hostResolver", json!({ "hosts": { "host.docker.internal": "host.lima.internal" } }))]))]
fn guest_is_started_or_edited_for_each_setting_its_template_lacks(#[case] status: Status, #[case] kept: &[(&str, Value)], #[case] want: Change) -> Result<(), Box<dyn core::error::Error>> {
    let stated = docker(Some(const { NonZero::new(4).unwrap() }), Some(const { NonZero::new(6_000_000_000).unwrap() }));
    let planned = configuration(&stated).change(LIMA_INSTANCE, Some(&held(status, &stated, kept)))?;
    assert_eq!(planned, want, "kept {kept:?}");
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
fn a_busy_guest_is_refused_and_an_outdated_one_restarts_without_a_changed_setting() -> Result<(), LimaError> {
    let change = |status| configuration(&Docker::default()).change(LIMA_INSTANCE, Some(&held(status, &Docker::default(), &[])));
    assert_matches!(change(Status::Busy), Err(LimaError::Busy { instance }) if instance == "zirbana");
    assert_eq!(change(Status::Outdated)?, edited(true, &[]));
    Ok(())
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
