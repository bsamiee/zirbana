use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::ffi::OsStr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use nonempty_collections::nev;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::machine::Docker;
use zirbana::quantities::Size;
use zirbana_deployment::development::guest::configuration;
use zirbana_deployment::host::paths::{Directory, EngineHome, LIMA_INSTANCE, Location};
use zirbana_lima::{Change, Instance, Lima, LimaError};
use zirbana_machine::docker::RELEASE;

// --- [FIXTURES] ------------------------------------------------------------------------

fn docker(cpus: Option<NonZero<u16>>, memory: Option<NonZero<u64>>) -> Docker { Docker { cpus, memory: memory.map(Size), start: None } }

fn listed(status: &str, cpus: u16, memory: u64, release: &str) -> Value {
    json!({
        "name": "zirbana",
        "status": status,
        "dir": "/Users/dev/.zirbana/lima/zirbana",
        "vmType": "vz",
        "arch": "aarch64",
        "cpus": cpus,
        "memory": memory,
        "disk": 107_374_182_400_u64,
        "param": { "release": release },
    })
}

fn change(stated: &Docker, printed: Option<&Value>) -> Result<Change, Box<dyn core::error::Error>> {
    let held = printed.map(|printed| zirbana::decoding::read::<Instance>(printed.to_string().as_bytes())).transpose()?;
    Ok(configuration(stated).change(LIMA_INSTANCE, held.as_ref())?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::decimal_units_fall_to_a_whole_mebibyte(docker(Some(const { NonZero::new(4).unwrap() }), Some(const { NonZero::new(6_000_000_000).unwrap() })), Some(4), "5999951872")]
#[case::under_a_mebibyte_takes_one(docker(None, Some(const { NonZero::new(1_000).unwrap() })), None, "1048576")]
fn guest_size_is_stated_in_whole_mebibytes(#[case] stated: Docker, #[case] cpus: Option<u64>, #[case] memory: &str) -> Result<(), serde_json::Error> {
    let written = serde_json::to_value(configuration(&stated))?;
    assert_eq!((written.get("cpus").and_then(Value::as_u64), written.get("memory").and_then(Value::as_str)), (cpus, Some(memory)), "stated {stated:?}");
    Ok(())
}

#[rstest]
#[case::never_made(Docker::default(), None, Change::Create, false)]
#[case::nothing_stated_runs_on_at_any_size(Docker::default(), Some(listed("Running", 6, 6_442_450_944, &RELEASE.to_string())), Change::Unchanged, true)]
#[case::decimal_memory_listed_in_whole_mebibytes(
    docker(None, Some(const { NonZero::new(6_000_000_000).unwrap() })),
    Some(listed("Running", 4, 5_999_951_872, &RELEASE.to_string())),
    Change::Unchanged,
    true
)]
#[case::release_that_reads_as_no_version(
    Docker::default(),
    Some(listed("Stopped", 4, 4_294_967_296, "29.10")),
    Change::Edit { running: false, settings: nev![format!(".param.release = \"{RELEASE}\"")] },
    false
)]
#[case::everything_differs(
    docker(Some(const { NonZero::new(1).unwrap() }), Some(const { NonZero::new(1_610_612_736).unwrap() })),
    Some(listed("Broken", 2, 2_147_483_648, "29.9.3")),
    Change::Edit { running: false, settings: nev![".cpus = 1".to_owned(), ".memory = \"1610612736\"".to_owned(), format!(".param.release = \"{RELEASE}\"")] },
    false
)]
#[case::stopped_owing_an_edit(
    docker(Some(const { NonZero::new(2).unwrap() }), None),
    Some(listed("Stopped", 1, 2_147_483_648, &RELEASE.to_string())),
    Change::Edit { running: false, settings: nev![".cpus = 2".to_owned()] },
    false
)]
#[case::running_owing_an_edit(
    docker(Some(const { NonZero::new(2).unwrap() }), None),
    Some(listed("Running", 1, 2_147_483_648, &RELEASE.to_string())),
    Change::Edit { running: true, settings: nev![".cpus = 2".to_owned()] },
    true
)]
fn guest_is_made_started_or_edited_for_what_its_listing_lacks(
    #[case] stated: Docker,
    #[case] printed: Option<Value>,
    #[case] want: Change,
    #[case] keeps_running: bool,
) -> Result<(), Box<dyn core::error::Error>> {
    let planned = change(&stated, printed.as_ref())?;
    assert_eq!((planned.keeps_running(), planned), (keeps_running, want), "stated {stated:?}, listed: {printed:?}");
    Ok(())
}

#[test]
fn a_guest_still_installing_cannot_be_reconfigured_or_started() {
    let printed = listed("Installing", 2, 2_147_483_648, &RELEASE.to_string());
    let refused = change(&Docker::default(), Some(&printed)).map_err(<dyn core::error::Error>::downcast::<LimaError>);
    assert_matches!(refused, Err(Ok(failure)) if matches!(failure.as_ref(), LimaError::Installing { instance } if instance == "zirbana"));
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
    let bin = layout.path(Location::Directory(Directory::Bin));
    let lima = layout.path(Location::Directory(Directory::Lima));
    fs_err::create_dir_all(bin)?;
    fs_err::create_dir_all(&lima)?;
    let runner = layout.path(Location::Limactl);
    fs_err::write(&runner, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> \"$LIMA_HOME/arguments\"\ncase \"$1\" in\n  edit) exit 23 ;;\n  start) exit {restart} ;;\nesac\n"))?;
    fs_err::set_permissions(&runner, std::fs::Permissions::from_mode(0o700))?;
    let declared = docker(Some(NonZero::<u16>::MIN), None);
    let listed = listed("Running", 2, 2_147_483_648, &RELEASE.to_string());
    let planned = change(&declared, Some(&listed))?;
    let machine = Lima::new(runner, lima.clone(), OsStr::new("/usr/bin:/bin"))?;
    let outcome = tokio::time::timeout(Duration::from_secs(10), machine.apply(LIMA_INSTANCE, &configuration(&declared), &planned)).await?;
    match restart {
        0 => assert_matches!(outcome, Err(LimaError::Ended { status, command, .. }) if status.code() == Some(23) && command.contains("\"edit\"")),
        _ => assert_matches!(outcome, Err(LimaError::Restart { failure, restart: refused })
            if matches!(failure.as_ref(), LimaError::Ended { status, command, .. } if status.code() == Some(23) && command.contains("\"edit\""))
                && matches!(refused.as_ref(), LimaError::Ended { status, command, .. } if status.code() == Some(37) && command.contains("\"start\""))),
    }
    assert_eq!(fs_err::read_to_string(lima.join("arguments"))?, "stop\nzirbana\nedit\n--tty=false\n--set\n.cpus = 1\nzirbana\nstart\n--tty=false\nzirbana\n");
    Ok(())
}
