use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use nonempty_collections::nev;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use zirbana_docker::access::RELEASE;
use zirbana_docker::endpoint::endpoint;
use zirbana_docker::error::DockerError;
use zirbana_docker::guest::{Guest, agent, file, guest, steps};
use zirbana_document::host::Scope;
use zirbana_document::host::Os;
use zirbana_document::local::Docker;
use zirbana_document::measure::Size;
use zirbana_document::process::{Restart, Start};
use zirbana_plan::folder::EngineHome;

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
fn file_connects_the_pinned_docker_guest_to_its_own_unix_socket() -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    #[derive(Deserialize, Debug, PartialEq, Eq)]
    #[serde(rename_all = "camelCase")]
    struct Forward {
        guest_socket: String,
        host_socket: String,
    }
    #[derive(Deserialize)]
    struct Configuration {
        base: String,
        param: BTreeMap<String, String>,
        provision: Vec<Value>,
        #[serde(rename = "portForwards")]
        port_forwards: Vec<Forward>,
    }
    let installer = "#!/bin/sh\necho \"install $1 $2\"\n";
    let Configuration { base, param, provision, port_forwards } = zirbana_document::wire::read(file(&Docker::default(), installer).as_bytes())?;
    assert_eq!(
        (base.as_str(), param, port_forwards.as_slice()),
        (
            "template:_images/debian-13",
            BTreeMap::from([("release".into(), RELEASE.to_string())]),
            &[Forward { guest_socket: "/var/run/docker.sock".into(), host_socket: "{{.Dir}}/sock/docker.sock".into() }][..],
        )
    );
    let [forward] = &port_forwards[..] else { panic!("one forward for Docker") };
    let rendered = forward.host_socket.replace("{{.Dir}}", "/Users/dev/.zirbana/lima/zirbana");
    assert_eq!(Path::new(&rendered), endpoint(Os::Macos, EngineHome::User(Path::new(HOME))));
    assert_matches!(provision.as_slice(), [install, setup, socket]
        if install == &json!({"content":installer,"mode":"data","path":"/usr/local/lib/zirbana/install.sh","permissions":"755"})
            && setup.get("mode").and_then(Value::as_str) == Some("system")
            && socket == &json!({
                "mode":"yq","path":"/etc/systemd/system/docker.socket.d/override.conf","format":"ini","expression":".Socket.SocketUser=\"{{.User}}\""
            }), "installer, system setup, and Docker socket ownership provision");
    Ok(())
}

#[rstest]
#[case::nothing_stated_leaves_both_to_lima(Docker::default(), None, None)]
#[case::only_processors(docker(Some(NonZero::<u16>::MIN), None), Some(1), None)]
#[case::decimal_units_fall_to_a_whole_mebibyte(docker(Some(const { NonZero::new(4).unwrap() }), Some(const { NonZero::new(6_000_000_000).unwrap() })), Some(4), Some("5999951872"))]
#[case::under_a_mebibyte_takes_one(docker(None, Some(const { NonZero::new(1_000).unwrap() })), None, Some("1048576"))]
fn guest_size_is_stated_in_whole_mebibytes_or_left_to_lima(
    #[case] stated: Docker,
    #[case] cpus: Option<u64>,
    #[case] memory: Option<&str>,
) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    #[derive(Deserialize)]
    struct Sized {
        #[serde(default, with = "serde_with::rust::unwrap_or_skip")]
        cpus: Option<u64>,
        #[serde(default, with = "serde_with::rust::unwrap_or_skip")]
        memory: Option<String>,
    }
    let Sized { cpus: written, memory: bytes } = zirbana_document::wire::read(file(&stated, "").as_bytes())?;
    assert_eq!((written, bytes.as_deref()), (cpus, memory), "stated {stated:?}");
    Ok(())
}

// --- [GUEST]

#[rstest]
#[case::never_made(Docker::default(), None, true, Some(Guest::Make))]
#[case::broken_at_its_size(
    docker(Some(const { NonZero::new(2).unwrap() }), Some(const { NonZero::new(2_147_483_648).unwrap() })),
    Some(listed("Broken", 2, 2_147_483_648, "29.10.2")),
    true,
    Some(Guest::Made { running: false, edits: None })
)]
#[case::nothing_stated_runs_on_at_any_size(
    Docker::default(),
    Some(listed("Running", 6, 6_442_450_944, "29.10.2")),
    true,
    Some(Guest::Made { running: true, edits: None })
)]
#[case::decimal_memory_listed_in_whole_mebibytes(
    docker(None, Some(const { NonZero::new(6_000_000_000).unwrap() })),
    Some(listed("Running", 4, 5_999_951_872, "29.10.2")),
    true,
    Some(Guest::Made { running: true, edits: None })
)]
#[case::running_a_mebibyte_short(
    docker(None, Some(const { NonZero::new(6_442_450_944).unwrap() })),
    Some(listed("Running", 4, 6_441_402_368, "29.10.2")),
    true,
    Some(Guest::Made { running: true, edits: Some(nev![".memory = \"6442450944\"".to_owned()]) })
)]
#[case::release_that_reads_as_no_version(
    Docker::default(),
    Some(listed("Stopped", 4, 4_294_967_296, "29.10")),
    true,
    Some(Guest::Made { running: false, edits: Some(nev![".param.release = \"29.10.2\"".to_owned()]) })
)]
#[case::everything_differs(
    docker(Some(const { NonZero::new(1).unwrap() }), Some(const { NonZero::new(1_610_612_736).unwrap() })),
    Some(listed("Broken", 2, 2_147_483_648, "29.9.3")),
    true,
    Some(Guest::Made {
        running: false,
        edits: Some(nev![".cpus = 1".to_owned(), ".memory = \"1610612736\"".to_owned(), ".param.release = \"29.10.2\"".to_owned()]),
    })
)]
#[case::never_made_and_no_docker_needed(Docker::default(), None, false, None)]
#[case::stopped_owing_an_edit_and_no_docker_needed(
    docker(Some(const { NonZero::new(2).unwrap() }), None),
    Some(listed("Stopped", 1, 2_147_483_648, "29.10.2")),
    false,
    None
)]
#[case::running_owing_an_edit_and_no_docker_needed(
    docker(Some(const { NonZero::new(2).unwrap() }), None),
    Some(listed("Running", 1, 2_147_483_648, "29.10.2")),
    false,
    Some(Guest::Made { running: true, edits: Some(nev![".cpus = 2".to_owned()]) })
)]
fn guest_is_made_started_or_edited_for_what_its_listing_lacks(#[case] stated: Docker, #[case] printed: Option<Vec<u8>>, #[case] needs: bool, #[case] want: Option<Guest>) -> Result<(), DockerError> {
    let planned = guest(&stated, Path::new(HOME), printed.as_deref(), needs)?;
    assert_eq!(planned, want, "stated {stated:?}, needs Docker: {needs}, listed: {:?}", printed.as_deref().map(String::from_utf8_lossy));
    Ok(())
}

#[rstest]
#[case::installing(r#"{"status":"Installing","cpus":2,"memory":2147483648,"param":{"release":"29.10.2"}}"#, "status")]
#[case::memory_as_text(r#"{"status":"Running","cpus":2,"memory":"2GiB","param":{"release":"29.10.2"}}"#, "memory")]
#[case::no_release(r#"{"status":"Running","cpus":2,"memory":2147483648,"param":{}}"#, "param")]
fn listing_the_planner_cannot_read_is_refused_at_its_path(#[case] printed: &str, #[case] path: &str) {
    let refused = guest(&Docker::default(), Path::new(HOME), Some(printed.as_bytes()), true);
    assert_matches!(refused, Err(DockerError::Listed(error)) if error.path().to_string() == path, "listing {printed}");
}

#[test]
fn mac_home_past_55_bytes_is_refused_where_the_guest_is_acted_on() {
    let home = |length: usize| format!("/Users/{}", "x".repeat(length - "/Users/".len()));
    let (longest, past) = (home(55), home(56));
    assert_matches!(guest(&Docker::default(), Path::new(&longest), None, true), Ok(Some(Guest::Make)), "{longest}");
    assert_matches!(guest(&Docker::default(), Path::new(&past), None, true), Err(DockerError::Home { home, bytes: 56, longest: 55 }) if home == Path::new(&past), "{past}");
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
fn agent_starts_the_guest_at_login_and_always_again_under_lima_s_home() -> Result<(), DockerError> {
    let daemon = agent(Path::new(HOME))?;
    let env = BTreeMap::from([("LIMA_HOME", "/Users/dev/.zirbana/lima"), ("PATH", "/Users/dev/.zirbana/bin:/usr/bin:/bin:/usr/sbin:/sbin")]);
    let held = daemon.env.iter().map(|(key, value)| (key.as_ref(), value.as_str())).collect::<BTreeMap<_, _>>();
    assert_eq!((daemon.id.name().as_ref(), daemon.command.program.as_ref()), ("lima", "/usr/bin/lockf"), "{daemon:?}");
    assert_eq!(
        daemon.command.arguments,
        ["-k", "/Users/dev/.zirbana/lima/start.lock", "/Users/dev/.zirbana/bin/limactl", "start", "--tty=false", "zirbana"],
        "under the engine's own start lock, kept for its next holder, and no `--foreground`, so a run that finds the guest running exits 0"
    );
    assert_eq!((daemon.scope, daemon.keep.start, daemon.keep.restart, held), (Scope::User, Start::Login, Restart::Always, env), "{daemon:?}");
    Ok(())
}

#[test]
fn agent_refuses_a_home_that_reads_as_no_utf_8() {
    let unread = agent(Path::new(OsStr::from_bytes(b"/Users/d\xffv")));
    assert_matches!(unread, Err(DockerError::NonUtf8Path { path }) if path.as_os_str().as_bytes() == b"/Users/d\xffv/.zirbana/bin/limactl");
}
