use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt as _;
use std::path::Path;

use nonempty_collections::nev;
use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use zirbana_document::Docker;
use zirbana_planner::PlanError;
use zirbana_planner::docker::guest::{Guest, agent, file, guest, steps};
use zirbana_types::{Refusal, Restart, Rule, Scope, Size, Start};

// --- [CONSTANTS] -----------------------------------------------------------------------

const HOME: &str = "/Users/dev";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn docker(cpus: Option<NonZero<u16>>, memory: Option<NonZero<u64>>) -> Docker { Docker { cpus, memory: memory.map(Size), start: None } }

fn listed(status: &str, cpus: u16, memory: u64, release: &str) -> Vec<u8> {
    let printed = json!({
        "name": "zirbana",
        "status": status,
        "dir": "/Users/dev/.zirbana/lima/zirbana",
        "vmType": "vz",
        "arch": "aarch64",
        "cpus": cpus,
        "memory": memory,
        "disk": 107_374_182_400_u64,
        "param": { "release": release },
    });
    format!("{printed}\n").into_bytes()
}

// --- [FILE]

#[test]
fn file_holds_lima_s_debian_13_the_pinned_release_its_provisions_and_docker_s_socket() {
    let stated = docker(Some(const { NonZero::new(2).unwrap() }), Some(const { NonZero::new(2_147_483_648).unwrap() }));
    let (processors, mac) = (const { NonZero::new(14).unwrap() }, const { NonZero::new(38_654_705_664).unwrap() });
    let text = file(&stated, processors, mac, "#!/bin/sh\necho \"install $1 $2\"\n");
    insta::with_settings!({ prepend_module_to_snapshot => false }, { insta::assert_snapshot!("guest-file", text) });
}

#[rstest]
#[case::nothing_stated_takes_every_processor_and_half_the_memory(
    Docker::default(),
    const { NonZero::new(14).unwrap() },
    const { NonZero::new(38_654_705_664).unwrap() },
    14,
    "19327352832"
)]
#[case::decimal_units_fall_to_a_whole_mebibyte(
    docker(Some(const { NonZero::new(4).unwrap() }), Some(const { NonZero::new(6_000_000_000).unwrap() })),
    const { NonZero::new(14).unwrap() },
    const { NonZero::new(38_654_705_664).unwrap() },
    4,
    "5999951872"
)]
#[case::under_a_mebibyte_takes_one(
    docker(None, Some(const { NonZero::new(1_000).unwrap() })),
    const { NonZero::new(3).unwrap() },
    const { NonZero::new(38_654_705_664).unwrap() },
    3,
    "1048576"
)]
#[case::half_of_an_odd_count_of_mebibytes_falls(
    Docker::default(),
    const { NonZero::new(3).unwrap() },
    const { NonZero::new(5_369_757_696).unwrap() },
    3,
    "2684354560"
)]
fn guest_size_is_stated_or_drawn_from_the_mac_in_whole_mebibytes(
    #[case] stated: Docker,
    #[case] processors: NonZero<usize>,
    #[case] mac: NonZero<u64>,
    #[case] cpus: u64,
    #[case] memory: &str,
) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    #[derive(Deserialize)]
    struct Sized {
        cpus: u64,
        memory: String,
    }
    let text = file(&stated, processors, mac, "");
    let Sized { cpus: written, memory: bytes } = serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&text))?;
    assert_eq!((written, bytes.as_str()), (cpus, memory), "stated {stated:?}, a Mac of {processors} processors and {mac} bytes");
    Ok(())
}

// --- [GUEST]

#[rstest]
#[case::never_made(Docker::default(), None, true, Some(Guest::Make))]
#[case::broken_at_its_size(
    docker(Some(const { NonZero::new(2).unwrap() }), Some(const { NonZero::new(2_147_483_648).unwrap() })),
    Some(listed("Broken", 2, 2_147_483_648, "29.10.1")),
    true,
    Some(Guest::Made { running: false, edits: None })
)]
#[case::nothing_stated_runs_on_at_any_size(
    Docker::default(),
    Some(listed("Running", 6, 6_442_450_944, "29.10.1")),
    true,
    Some(Guest::Made { running: true, edits: None })
)]
#[case::decimal_memory_listed_in_whole_mebibytes(
    docker(None, Some(const { NonZero::new(6_000_000_000).unwrap() })),
    Some(listed("Running", 4, 5_999_951_872, "29.10.1")),
    true,
    Some(Guest::Made { running: true, edits: None })
)]
#[case::running_a_mebibyte_short(
    docker(None, Some(const { NonZero::new(6_442_450_944).unwrap() })),
    Some(listed("Running", 4, 6_441_402_368, "29.10.1")),
    true,
    Some(Guest::Made { running: true, edits: Some(nev![".memory = \"6442450944\"".to_owned()]) })
)]
#[case::another_release(
    Docker::default(),
    Some(listed("Running", 4, 4_294_967_296, "29.10.0")),
    true,
    Some(Guest::Made { running: true, edits: Some(nev![".param.release = \"29.10.1\"".to_owned()]) })
)]
#[case::release_that_reads_as_no_version(
    Docker::default(),
    Some(listed("Stopped", 4, 4_294_967_296, "29.10")),
    true,
    Some(Guest::Made { running: false, edits: Some(nev![".param.release = \"29.10.1\"".to_owned()]) })
)]
#[case::everything_differs(
    docker(Some(const { NonZero::new(1).unwrap() }), Some(const { NonZero::new(1_610_612_736).unwrap() })),
    Some(listed("Broken", 2, 2_147_483_648, "29.9.3")),
    true,
    Some(Guest::Made {
        running: false,
        edits: Some(nev![".cpus = 1".to_owned(), ".memory = \"1610612736\"".to_owned(), ".param.release = \"29.10.1\"".to_owned()]),
    })
)]
#[case::never_made_and_no_docker_needed(Docker::default(), None, false, None)]
#[case::stopped_owing_an_edit_and_no_docker_needed(
    docker(Some(const { NonZero::new(2).unwrap() }), None),
    Some(listed("Stopped", 1, 2_147_483_648, "29.10.1")),
    false,
    None
)]
#[case::running_owing_an_edit_and_no_docker_needed(
    docker(Some(const { NonZero::new(2).unwrap() }), None),
    Some(listed("Running", 1, 2_147_483_648, "29.10.1")),
    false,
    Some(Guest::Made { running: true, edits: Some(nev![".cpus = 2".to_owned()]) })
)]
fn guest_is_made_started_or_edited_for_what_its_listing_lacks(#[case] stated: Docker, #[case] printed: Option<Vec<u8>>, #[case] needs: bool, #[case] want: Option<Guest>) -> Result<(), PlanError> {
    let planned = guest(&stated, Path::new(HOME), printed.as_deref(), needs)?;
    assert_eq!(planned, want, "stated {stated:?}, needs Docker: {needs}, listed: {:?}", printed.as_deref().map(String::from_utf8_lossy));
    Ok(())
}

#[rstest]
#[case::installing(r#"{"status":"Installing","cpus":2,"memory":2147483648,"param":{"release":"29.10.1"}}"#, "status")]
#[case::memory_as_text(r#"{"status":"Running","cpus":2,"memory":"2GiB","param":{"release":"29.10.1"}}"#, "memory")]
#[case::no_release(r#"{"status":"Running","cpus":2,"memory":2147483648,"param":{}}"#, "param")]
fn listing_the_planner_cannot_read_is_refused_at_its_path(#[case] printed: &str, #[case] path: &str) {
    let refused = guest(&Docker::default(), Path::new(HOME), Some(printed.as_bytes()), true);
    assert_matches!(refused, Err(PlanError::Listed(error)) if error.path().to_string() == path, "listing {printed}");
}

#[test]
fn mac_home_past_55_bytes_is_refused_where_the_guest_is_acted_on() {
    let home = |length: usize| format!("/Users/{}", "x".repeat(length - "/Users/".len()));
    let (longest, past) = (home(55), home(56));
    assert_matches!(guest(&Docker::default(), Path::new(&longest), None, true), Ok(Some(Guest::Make)), "{longest}");
    assert_matches!(guest(&Docker::default(), Path::new(&past), None, true), Err(PlanError::Home { home: _, bytes: 56, longest: 55 }), "{past}");
    assert_matches!(guest(&Docker::default(), Path::new(&past), None, false), Ok(None), "{past}, with no Docker needed and no guest made");
}

#[rstest]
#[case::never_made(Guest::Make, vec![vec!["start", "--name", "zirbana", "--tty=false", "-"]])]
#[case::running(Guest::Made { running: true, edits: None }, vec![])]
#[case::stopped(Guest::Made { running: false, edits: None }, vec![vec!["start", "--tty=false", "zirbana"]])]
#[case::running_with_edits(
    Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned(), ".memory = \"1610612736\"".to_owned()]) },
    vec![
        vec!["stop", "zirbana"],
        vec!["edit", "--tty=false", "--set", ".cpus = 1", "--set", ".memory = \"1610612736\"", "zirbana"],
        vec!["start", "--tty=false", "zirbana"],
    ]
)]
#[case::stopped_with_edits(
    Guest::Made { running: false, edits: Some(nev![".cpus = 1".to_owned()]) },
    vec![vec!["edit", "--tty=false", "--set", ".cpus = 1", "zirbana"], vec!["start", "--tty=false", "zirbana"]]
)]
fn guest_is_started_left_or_stopped_edited_and_started_by_its_name(#[case] planned: Guest, #[case] want: Vec<Vec<&str>>) {
    assert_eq!(steps(&planned), want, "{planned:?}");
}

// --- [AGENT]

#[test]
fn agent_starts_the_guest_at_login_and_always_again_under_lima_s_home() -> Result<(), PlanError> {
    let daemon = agent(Path::new(HOME))?;
    let env = BTreeMap::from([("LIMA_HOME", "/Users/dev/.zirbana/lima"), ("PATH", "/Users/dev/.zirbana/bin:/usr/bin:/bin:/usr/sbin:/sbin")]);
    let held = daemon.env.iter().map(|(key, value)| (key.as_ref(), value.as_str())).collect::<BTreeMap<_, _>>();
    assert_eq!((daemon.id.name.as_ref(), daemon.command.program.as_ref()), ("lima", "/Users/dev/.zirbana/bin/limactl"), "{daemon:?}");
    assert_eq!(daemon.command.arguments, ["start", "--tty=false", "zirbana"], "no `--foreground`, so a run that finds the guest running exits 0");
    assert_eq!((daemon.scope, daemon.keep.start, daemon.keep.restart, held), (Scope::User, Start::Login, Restart::Always, env), "{daemon:?}");
    Ok(())
}

#[test]
fn agent_refuses_a_home_its_program_cannot_be_named_under() {
    let quoted = agent(Path::new("/Users/o'neil"));
    let want = nev![Refusal::Value { rule: Rule::Program, found: "/Users/o'neil/.zirbana/bin/limactl".to_owned() }];
    assert_matches!(quoted, Err(PlanError::Refused(refusals)) if refusals == want, "a quote, which `Program` refuses");
    let unread = agent(Path::new(OsStr::from_bytes(b"/Users/d\xffv")));
    assert_matches!(unread, Err(PlanError::Path { path }) if path.as_os_str().as_bytes() == b"/Users/d\xffv/.zirbana/bin/limactl");
}
