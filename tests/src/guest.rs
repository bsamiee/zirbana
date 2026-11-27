use core::assert_matches;
use core::num::NonZero;
use std::io;
use std::path::Path;

use nonempty_collections::nev;
use proptest::prelude::{prop, prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use zirbana_document::{Docker, DockerStart};
use zirbana_planner::guest::{Guest, Unplanned, agent, file, guest, steps};
use zirbana_planner::supervisor::{OWN, files};
use zirbana_types::{Os, Size};

const MIB: u64 = 1 << 20;

const GIB: u64 = 1 << 30;

const HOME: &str = "/Users/dev";

const SCRIPT: &str = "#!/bin/sh\necho \"install $1 $2\"\n";

fn docker(cpus: Option<u16>, memory: Option<u64>) -> Docker { Docker { cpus: cpus.and_then(NonZero::new), memory: memory.and_then(NonZero::new).map(Size), start: None } }

type Unread = serde_path_to_error::Error<serde_json::Error>;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Written {
    vm_type: String,
    images: Value,
    cpus: u64,
    memory: String,
    containerd: Value,
    param: Value,
    provision: Vec<Provision>,
    host_resolver: Value,
    port_forwards: Value,
}

#[derive(Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Provision {
    mode: String,
    path: Option<String>,
    content: Option<String>,
    permissions: Option<String>,
    script: Option<String>,
    format: Option<String>,
    expression: Option<String>,
}

fn written(docker: &Docker, processors: usize, memory: u64) -> Result<Written, Unread> {
    let text = file(docker, NonZero::new(processors).unwrap_or(NonZero::<usize>::MIN), NonZero::new(memory).unwrap_or(NonZero::<u64>::MIN), SCRIPT);
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&text))
}

fn listed(status: &str, cpus: u16, memory: u64, release: &str) -> Vec<u8> {
    let printed = json!({
        "name": "zirbana",
        "hostname": "lima-zirbana",
        "status": status,
        "dir": "/Users/dev/.zirbana/lima/zirbana",
        "vmType": "vz",
        "arch": "aarch64",
        "cpus": cpus,
        "memory": memory,
        "disk": 107_374_182_400_u64,
        "sshLocalPort": 50_022,
        "protected": false,
        "limaVersion": "2.3.0",
        "param": { "release": release },
        "config": { "vmType": "vz", "cpus": cpus, "memory": memory.to_string(), "param": { "release": release } },
    });
    format!("{printed}\n").into_bytes()
}

// --- [FILE]

#[rstest]
#[case::nothing_stated(Docker::default(), 14, 36 * GIB, 14, 19_327_352_832)]
#[case::memory_in_decimal_units(docker(None, Some(6_000_000_000)), 14, 36 * GIB, 14, 5_999_951_872)]
#[case::started_at_login(Docker { start: Some(DockerStart::Login), ..Docker::default() }, 14, 36 * GIB, 14, 19_327_352_832)]
fn guest_takes_its_stated_size_or_its_macs_in_whole_mebibytes(#[case] docker: Docker, #[case] processors: usize, #[case] bytes: u64, #[case] cpus: u64, #[case] memory: u64) -> Result<(), Unread> {
    let file = written(&docker, processors, bytes)?;
    assert_eq!((file.cpus, file.memory), (cpus, memory.to_string()), "docker: {docker:?}, Mac: {processors} processors, {bytes} bytes");
    Ok(())
}

#[test]
fn file_names_debian_13_at_its_digest_the_pinned_release_its_provisions_and_each_host_mapping() -> Result<(), Unread> {
    let file = written(&docker(Some(2), Some(2 * GIB)), 14, 36 * GIB)?;
    let images = json!([
        {
            "location": "https://cloud.debian.org/images/cloud/trixie/20261103-2651/debian-13-genericcloud-amd64-20261103-2651.qcow2",
            "arch": "x86_64",
            "digest": "sha512:d25999de0770d4cde1be72c299ba3ad94eac7ea8fd4d18f8cc86c69df69337e2e8a91d64465a9bfd8f2a78c566fcbcb0842eacc91c09efdef72d719d9f13b535",
        },
        {
            "location": "https://cloud.debian.org/images/cloud/trixie/20261103-2651/debian-13-genericcloud-arm64-20261103-2651.qcow2",
            "arch": "aarch64",
            "digest": "sha512:5d3ecec46fd29605db4084388a1e2eb82fd19a80202898f962840ea73793261de721e505e3877c829ae86c37fdd2f6c205b0b3b1337a89d0d4b98d9081adc0c2",
        },
    ]);
    assert_eq!(file.images, images, "Debian 13 at its digest per architecture");
    assert_eq!(
        (file.vm_type.as_str(), &file.containerd, &file.param, &file.port_forwards, &file.host_resolver),
        (
            "vz",
            &json!({ "system": false, "user": false }),
            &json!({ "release": "29.10.1" }),
            &json!([{ "guestSocket": "/var/run/docker.sock", "hostSocket": "{{.Dir}}/sock/docker.sock" }]),
            &json!({ "hosts": { "host.docker.internal": "host.lima.internal" } })
        ),
        "the `vz` machine, no containerd of Lima's own, the pinned Docker release, its socket forwarded, and `host.docker.internal` mapped"
    );
    let data = Provision {
        mode: "data".to_owned(),
        path: Some("/usr/local/lib/zirbana/install.sh".to_owned()),
        content: Some(SCRIPT.to_owned()),
        permissions: Some("755".to_owned()),
        ..Provision::default()
    };
    let socket = Provision {
        mode: "yq".to_owned(),
        path: Some("/etc/systemd/system/docker.socket.d/override.conf".to_owned()),
        format: Some("ini".to_owned()),
        expression: Some(".Socket.SocketUser=\"{{.User}}\"".to_owned()),
        ..Provision::default()
    };
    let system = file.provision.iter().find(|provision| provision.mode == "system").and_then(|provision| provision.script.as_deref());
    assert_eq!(
        (
            file.provision.contains(&data),
            file.provision.contains(&socket),
            system.is_some_and(|script| script.contains("5:{{.Param.release}}-*) exit 0")),
            system.is_some_and(|script| script.contains("sh /usr/local/lib/zirbana/install.sh --version {{.Param.release}}"))
        ),
        (true, true, true, true),
        "provisions {:?}",
        file.provision
    );
    Ok(())
}

// --- [GUEST]

#[rstest]
#[case::nothing_stated(Docker::default())]
#[case::everything_stated(Docker { start: Some(DockerStart::Login), ..docker(Some(4), Some(8 * GIB)) })]
fn guest_never_made_is_made_from_the_engines_file(#[case] docker: Docker) {
    let needed = guest(&docker, Path::new(HOME), None, true);
    assert_eq!(needed.as_ref().ok().map(|needed| needed.as_ref().map(steps)), Some(Some(vec![vec!["start", "--name", "zirbana", "--tty=false", "-"]])), "{needed:?}");
}

#[rstest]
#[case::broken_at_its_size(docker(Some(2), Some(2 * GIB)), listed("Broken", 2, 2 * GIB, "29.10.1"), Guest::Made { running: false, edits: None })]
#[case::nothing_stated(Docker::default(), listed("Running", 6, 6 * GIB, "29.10.1"), Guest::Made { running: true, edits: None })]
#[case::stopped_with_other_processors(docker(Some(4), None), listed("Stopped", 2, 2 * GIB, "29.10.1"), Guest::Made { running: false, edits: Some(nev![".cpus = 4".to_owned()]) })]
#[case::running_a_mebibyte_short(
    docker(None, Some(6 * GIB)),
    listed("Running", 4, 6 * GIB - MIB, "29.10.1"),
    Guest::Made { running: true, edits: Some(nev![".memory = \"6442450944\"".to_owned()]) }
)]
#[case::another_release(Docker::default(), listed("Running", 4, 4 * GIB, "29.10.0"), Guest::Made { running: true, edits: Some(nev![".param.release = \"29.10.1\"".to_owned()]) })]
#[case::everything_differs(
    docker(Some(1), Some(3 * GIB / 2)),
    listed("Broken", 2, 2 * GIB, "29.9.3"),
    Guest::Made { running: false, edits: Some(nev![".cpus = 1".to_owned(), ".memory = \"1610612736\"".to_owned(), ".param.release = \"29.10.1\"".to_owned()]) }
)]
fn listed_guest_is_left_started_or_edited_for_what_it_lacks(#[case] docker: Docker, #[case] printed: Vec<u8>, #[case] want: Guest) {
    let needed = guest(&docker, Path::new(HOME), Some(&printed), true);
    assert_eq!(needed.ok(), Some(Some(want)), "docker: {docker:?}, listed: {}", String::from_utf8_lossy(&printed));
}

#[rstest]
#[case::never_made(None, None)]
#[case::stopped(Some(listed("Stopped", 2, 2 * GIB, "29.10.1")), None)]
#[case::stopped_at_another_release(Some(listed("Stopped", 2, 2 * GIB, "29.10.0")), None)]
#[case::running(Some(listed("Running", 2, 2 * GIB, "29.10.1")), Some(Guest::Made { running: true, edits: None }))]
#[case::running_at_another_size(Some(listed("Running", 1, 2 * GIB, "29.10.1")), Some(Guest::Made { running: true, edits: Some(nev![".cpus = 2".to_owned()]) }))]
fn command_that_needs_no_docker_leaves_a_guest_that_does_not_run(#[case] printed: Option<Vec<u8>>, #[case] want: Option<Guest>) {
    let needed = guest(&docker(Some(2), Some(2 * GIB)), Path::new(HOME), printed.as_deref(), false);
    assert_eq!(needed.ok(), Some(want), "listed: {:?}", printed.as_deref().map(String::from_utf8_lossy));
}

#[rstest]
#[case::stopped(Guest::Made { running: false, edits: None }, vec![vec!["start", "--tty=false", "zirbana"]])]
#[case::running(Guest::Made { running: true, edits: None }, vec![])]
#[case::running_with_edits(
    Guest::Made { running: true, edits: Some(nev![".cpus = 1".to_owned(), ".memory = \"1610612736\"".to_owned()]) },
    vec![vec!["stop", "zirbana"], vec!["edit", "--tty=false", "--set", ".cpus = 1", "--set", ".memory = \"1610612736\"", "zirbana"], vec!["start", "--tty=false", "zirbana"]]
)]
#[case::stopped_with_edits(
    Guest::Made { running: false, edits: Some(nev![".cpus = 1".to_owned()]) },
    vec![vec!["edit", "--tty=false", "--set", ".cpus = 1", "zirbana"], vec!["start", "--tty=false", "zirbana"]]
)]
fn guest_made_is_started_left_or_restarted_by_its_name(#[case] needed: Guest, #[case] want: Vec<Vec<&str>>) {
    assert_eq!(steps(&needed), want, "{needed:?}");
}

#[rstest]
#[case::no_field("{}", ".")]
#[case::installing(r#"{"status":"Installing","cpus":2,"memory":2147483648,"param":{"release":"29.10.1"}}"#, "status")]
#[case::memory_as_text(r#"{"status":"Running","cpus":2,"memory":"2GiB","param":{"release":"29.10.1"}}"#, "memory")]
#[case::no_release(r#"{"status":"Running","cpus":2,"memory":2147483648,"param":{}}"#, "param")]
#[case::nothing("", ".")]
fn listing_the_planner_cannot_read_fails_at_its_path(#[case] printed: &str, #[case] path: &str) {
    let refused = guest(&docker(Some(2), None), Path::new(HOME), Some(printed.as_bytes()), true);
    assert_matches!(refused, Err(Unplanned::Listed(error)) if error.path().to_string() == path, "listing {printed:?}");
}

// --- [HOME]

#[rstest]
#[case::fifty_five_bytes(55, None)]
#[case::fifty_six_bytes(56, Some("is 56 bytes, past the 55 bytes Lima's guest sockets under `~/.zirbana/lima` allow"))]
fn mac_home_past_55_bytes_is_refused_at_planning(#[case] length: usize, #[case] refusal: Option<&str>) {
    let home = format!("/Users/{}", "x".repeat(length - "/Users/".len()));
    let needed = guest(&Docker::default(), Path::new(&home), None, true);
    let want = refusal.map(|tail| format!("home `{home}` {tail}"));
    assert_eq!(needed.as_ref().err().map(ToString::to_string), want, "a home of {length} bytes: {needed:?}");
}

#[test]
fn mac_home_past_55_bytes_plans_a_command_that_needs_no_docker() {
    let home = format!("/Users/{}", "x".repeat(100 - "/Users/".len()));
    assert_matches!(guest(&Docker::default(), Path::new(&home), None, false), Ok(None), "a home of 100 bytes and no guest needed");
}

// --- [AGENT]

#[test]
fn agent_runs_plain_starts_of_the_guest_kept_alive_under_lima_s_home() -> io::Result<()> {
    let daemon = agent(Path::new(HOME))?;
    let rendered = files(Os::Macos, OWN, &daemon, Path::new(HOME))?;
    let [(path, bytes)] = <[_; 1]>::try_from(rendered.into_iter().collect::<Vec<_>>()).map_err(|rendered| io::Error::other(format!("{} files", rendered.len())))?;
    let text = String::from_utf8(bytes).map_err(io::Error::other)?;
    let fragments = [
        "<key>Label</key>\n\t<string>zirbana.lima</string>",
        concat!(
            "<key>ProgramArguments</key>\n\t<array>\n\t\t<string>/Users/dev/.zirbana/bin/limactl</string>\n",
            "\t\t<string>start</string>\n\t\t<string>--tty=false</string>\n\t\t<string>zirbana</string>\n\t</array>",
        ),
        "<key>KeepAlive</key>\n\t<true/>",
        "<key>RunAtLoad</key>\n\t<true/>",
        "<key>LIMA_HOME</key>\n\t\t<string>/Users/dev/.zirbana/lima</string>",
        "<key>PATH</key>\n\t\t<string>/Users/dev/.zirbana/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>",
        "<key>StandardOutPath</key>\n\t<string>/Users/dev/.zirbana/logs/zirbana.lima.log</string>",
    ];
    assert_eq!(
        (path.as_path(), fragments.map(|fragment| text.contains(fragment)), text.contains("--foreground"), text.contains("ProcessType")),
        (Path::new("/Users/dev/Library/LaunchAgents/zirbana.lima.plist"), [true; 7], false, false),
        "\n{text}"
    );
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    #[test]
    fn every_file_states_each_size_in_whole_mebibytes(
        cpus in prop::option::of(1_u16..),
        memory in prop::option::of(prop_oneof![1_u64..4 * MIB, 1_u64..]),
        processors in 1_usize..4096,
        mac in prop_oneof![1_u64..8 * MIB, 1_u64..],
    ) {
        let file = written(&docker(cpus, memory), processors, mac)?;
        let asked = memory.unwrap_or(mac / 2);
        let bytes = file.memory.parse::<u64>()?;
        prop_assert_eq!(file.cpus, u64::try_from(cpus.map_or(processors, usize::from))?);
        prop_assert_eq!((bytes % MIB, bytes >= MIB, bytes <= asked.max(MIB), asked - bytes.min(asked) < MIB), (0, true, true, true), "asked {} bytes, file states {}", asked, bytes);
    }

    #[test]
    fn every_guest_listing_what_its_file_states_runs_on(cpus in 1_u16.., memory in prop_oneof![1_u64..4 * MIB, 1_u64..], running: bool) {
        let stated = docker(Some(cpus), Some(memory));
        let bytes = written(&stated, 1, 1)?.memory.parse::<u64>()?;
        let needed = guest(&stated, Path::new(HOME), Some(&listed(if running { "Running" } else { "Stopped" }, cpus, bytes, "29.10.1")), true);
        prop_assert_eq!(needed.ok(), Some(Some(Guest::Made { running, edits: None })));
    }
}
