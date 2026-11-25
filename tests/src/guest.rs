//! The pure half of the guest a Mac runs Docker in, under Lima alone: the file Lima makes it from, whether a guest is made, started, left, or
//! restarted for a stated size or the pinned release, the commands of `limactl` that carry each out, the refusal of a home Lima's sockets cannot
//! sit under, the launchd agent of `start: 'login'`, and the row of a pin that names a program's file for an architecture, with no program
//! fetched, no command run, and no variable read.
//!
//! Written from `DESIGN.md` section 07.1, decisions [203], [205] to [210], [256], [396], [413], [415], [416], [426], [427], [429], [440], [515],
//! and [516] of its section 16, the `docker` field of `local` in `SHAPE.md` section 03.4, and `research/lima-alone.md` sections 01, 03, 05, 06,
//! 07, and 10. The interface these tests call, in `zirbana_planner::guest`:
//! - `file(docker: &Docker, processors: NonZero<usize>, memory: NonZero<u64>, script: &str) -> String`: the guest's file as JSON, on a Mac of
//!   `processors` processors and `memory` bytes, holding Docker's install script `script`
//! - `guest(docker: &Docker, home: &Path, listed: Option<&[u8]>, needs: bool) -> Result<Option<Guest>, Unplanned>`: what the guest needs, from
//!   the bytes `limactl list --json zirbana` printed of a guest made or none, for a command that needs Docker or not, on the Mac home `home`
//!   read through its links, and none where the command leaves the guest as it is
//! - `Guest::{Make, Made { running: bool, edits: Option<NEVec<String>> }}`, and `steps(guest: &Guest) -> Vec<Vec<&str>>`: the commands of
//!   `limactl` that carry it out, each the arguments after the program
//! - `agent(home: &Path) -> io::Result<Daemon<Keep, Scope>>`: the daemon of the launchd agent, rendered by `supervisor::files` under `OWN`
//! - `pinned(pin: &str, arch: &str) -> Option<(&str, &str)>`: the URL and the SHA-256 of the file a pin names for an architecture
//!
//! A listing is written as Lima 2.3.0 prints an instance (`pkg/limatype/lima_instance.go:26-51`): sizes in bytes as the guest's file states them,
//! running or stopped (`research/lima-alone.md` section 03), and `param` holding the file's variables.
//!
//! Owed elsewhere, and tested nowhere here: the fetch of `limactl` and of the script at their pins, Lima's home made before the first call, the
//! lock of `lima/start.lock`, the `PATH` holding the engine's `bin/` first, an observation that makes and fetches nothing, and each step run in
//! turn, the driver's, in `live-tests/tests/guest_starts_under_its_home.rs`, and what the file gives a real guest, in
//! `live-tests/tests/lima_alone_runs_docker.rs`.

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
use zirbana_planner::guest::{Guest, Unplanned, agent, file, guest, pinned, steps};
use zirbana_planner::supervisor::{OWN, files};
use zirbana_types::{Os, Size};

/// One MiB in bytes.
const MIB: u64 = 1 << 20;

/// One GiB in bytes.
const GIB: u64 = 1 << 30;

/// A home of ordinary length on a Mac.
const HOME: &str = "/Users/dev";

/// A stand-in for Docker's install script, whose bytes the file holds whole.
const SCRIPT: &str = "#!/bin/sh\necho \"install $1 $2\"\n";

/// `docker` of `local` stating these processors and bytes of memory.
fn docker(cpus: Option<u16>, memory: Option<u64>) -> Docker { Docker { cpus: cpus.and_then(NonZero::new), memory: memory.and_then(NonZero::new).map(Size), start: None } }

/// A decode of the guest's file that failed at its path.
type Unread = serde_path_to_error::Error<serde_json::Error>;

/// The guest's file as Lima reads it: every key the engine writes and no other, so a `mounts`, a `disk`, or a `vmOpts` of Rosetta fails its
/// decode.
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

/// One provision of the guest's file, each key Lima reads of its mode.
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

/// The guest's file of `docker` on a Mac of this many processors and bytes, read back.
fn written(docker: &Docker, processors: usize, memory: u64) -> Result<Written, Unread> {
    let text = file(docker, NonZero::new(processors).unwrap_or(NonZero::<usize>::MIN), NonZero::new(memory).unwrap_or(NonZero::<u64>::MIN), SCRIPT);
    serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&text))
}

/// What `limactl list --json zirbana` printed of a guest in `status` at these processors, bytes, and release.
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
// DESIGN [207] and SHAPE 03.4: with no stated size, every processor and half the memory of the Mac, in bytes.
#[case::nothing_stated(Docker::default(), 14, 36 * GIB, 14, 19_327_352_832)]
#[case::a_mac_of_an_odd_count_of_gibibytes(Docker::default(), 8, 9 * GIB, 8, 4_831_838_208)]
// DESIGN [426]: half of 3 MiB rounds down to one MiB.
#[case::a_mac_of_three_mebibytes(Docker::default(), 1, 3 * MIB, 1, 1_048_576)]
// DESIGN [207]: each of `cpus` and `memory` replaces its own default alone.
#[case::processors_alone(docker(Some(4), None), 14, 36 * GIB, 4, 19_327_352_832)]
#[case::memory_alone(docker(None, Some(8 * GIB)), 14, 36 * GIB, 14, 8_589_934_592)]
// `research/lima-alone.md` section 03: Apple refused 2147483649 bytes, so a byte past 2 GiB is asked as 2 GiB.
#[case::a_byte_past_two_gibibytes(docker(Some(2), Some(2 * GIB + 1)), 14, 36 * GIB, 2, 2_147_483_648)]
// DESIGN [426]: 6e9 bytes are 5722 MiB rounded down, 5999951872 bytes.
#[case::memory_in_decimal_units(docker(None, Some(6_000_000_000)), 14, 36 * GIB, 14, 5_999_951_872)]
// DESIGN [426]: a stated 1 KiB reaches Lima as one MiB, never as 0.
#[case::memory_below_a_mebibyte(docker(None, Some(1024)), 14, 36 * GIB, 14, 1_048_576)]
// DESIGN [427]: a stated size past the Mac's passes as stated.
#[case::past_the_mac(docker(Some(32), Some(64 * GIB)), 4, 8 * GIB, 32, 68_719_476_736)]
// DESIGN [209]: `start: 'login'` changes when the guest starts, never its file.
#[case::started_at_login(Docker { start: Some(DockerStart::Login), ..Docker::default() }, 14, 36 * GIB, 14, 19_327_352_832)]
fn guest_takes_its_stated_size_or_its_macs_in_whole_mebibytes(#[case] docker: Docker, #[case] processors: usize, #[case] bytes: u64, #[case] cpus: u64, #[case] memory: u64) -> Result<(), Unread> {
    let file = written(&docker, processors, bytes)?;
    // Lima reads `memory` as bytes through `units.RAMInBytes` (`pkg/limayaml/validate.go:112-116`), so the file states no GiB text.
    assert_eq!((file.cpus, file.memory), (cpus, memory.to_string()), "docker: {docker:?}, Mac: {processors} processors, {bytes} bytes");
    Ok(())
}

#[test]
fn file_names_debian_13_at_its_digest_the_pinned_release_no_mount_and_the_socket_forward() -> Result<(), Unread> {
    let file = written(&docker(Some(2), Some(2 * GIB)), 14, 36 * GIB)?;
    // DESIGN [207] and `research/lima-alone.md` section 06: Debian 13's `genericcloud` image of 20261103-2651, at the digest Lima's
    // `_images/debian-13` template states, for each architecture.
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
    assert_eq!(file.images, images, "DESIGN [207]: Debian 13 at its digest per architecture");
    // DESIGN [207]: `vz`, no mount since `Written` holds no `mounts`, no containerd; DESIGN [203]: Docker 29.10.1 as the release the provision
    // installs.
    assert_eq!((file.vm_type.as_str(), &file.containerd, &file.param), ("vz", &json!({ "system": false, "user": false }), &json!({ "release": "29.10.1" })), "DESIGN [203], [207]");
    // DESIGN [396]: Docker's socket forwarded to `sock/docker.sock` of the guest's folder (`templates/docker-rootful.yaml:62-64`).
    assert_eq!(file.port_forwards, json!([{ "guestSocket": "/var/run/docker.sock", "hostSocket": "{{.Dir}}/sock/docker.sock" }]), "DESIGN [396]");
    Ok(())
}

#[test]
fn file_places_the_script_and_runs_it_at_the_release_its_param_names_on_each_boot() -> Result<(), Unread> {
    let provisions = written(&Docker::default(), 4, 8 * GIB)?.provision;
    // DESIGN [207]: the script placed whole, `docker.socket` owned by the guest's user as `templates/docker-rootful.yaml:35-38` owns it.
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
    let system = provisions.iter().find(|provision| provision.mode == "system").and_then(|provision| provision.script.as_deref());
    // DESIGN [207], [429]: the script runs at `param.release` unless `docker-ce` is at that release already, as Docker's packages version it.
    assert_eq!(
        (
            provisions.contains(&data),
            provisions.contains(&socket),
            system.is_some_and(|script| script.contains("5:{{.Param.release}}-*) exit 0")),
            system.is_some_and(|script| script.contains("sh /usr/local/lib/zirbana/install.sh --version {{.Param.release}}"))
        ),
        (true, true, true, true),
        "provisions {provisions:?}"
    );
    Ok(())
}

#[test]
fn file_resolves_host_docker_internal_to_the_mac_and_leaves_rosetta_off() -> Result<(), Unread> {
    // DESIGN [516]: Rosetta stays off, which `vmOpts.vz.rosetta.enabled` holds by default (`templates/default.yaml:426-433`), so the decode of a
    // file stating no `vmOpts` passes.
    let file = written(&Docker::default(), 4, 8 * GIB)?;
    // DESIGN [256]: `host.docker.internal` mapped to `host.lima.internal` through `hostResolver.hosts` (`templates/docker-rootful.yaml:57-61`).
    assert_eq!(file.host_resolver, json!({ "hosts": { "host.docker.internal": "host.lima.internal" } }), "DESIGN [256]");
    Ok(())
}

// --- [GUEST]

#[rstest]
#[case::nothing_stated(Docker::default())]
#[case::everything_stated(Docker { start: Some(DockerStart::Login), ..docker(Some(4), Some(8 * GIB)) })]
fn guest_never_made_is_made_from_the_engines_file(#[case] docker: Docker) {
    // DESIGN [208]: the first command that needs Docker makes and starts it, the file read from standard input.
    let needed = guest(&docker, Path::new(HOME), None, true);
    assert_eq!(needed.as_ref().ok().map(|needed| needed.as_ref().map(steps)), Some(Some(vec![vec!["start", "--name", "zirbana", "--tty=false", "-"]])), "{needed:?}");
}

#[rstest]
// DESIGN [210]: Lima lists a stopped guest's size, so one at its stated size and release is started.
#[case::stopped_at_its_size(docker(Some(2), Some(2 * GIB)), listed("Stopped", 2, 2 * GIB, "29.10.1"), Guest::Made { running: false, edits: None })]
#[case::running_at_its_size(docker(Some(2), Some(2 * GIB)), listed("Running", 2, 2 * GIB, "29.10.1"), Guest::Made { running: true, edits: None })]
// `cmd/limactl/start.go:595-621`: Lima lists a guest an unclean end of its host agent left as broken, which `limactl start` recovers and starts.
#[case::broken_at_its_size(docker(Some(2), Some(2 * GIB)), listed("Broken", 2, 2 * GIB, "29.10.1"), Guest::Made { running: false, edits: None })]
// Decision [210] compares a stated size alone, so a guest unlike the defaults of its Mac runs on.
#[case::nothing_stated(Docker::default(), listed("Running", 6, 6 * GIB, "29.10.1"), Guest::Made { running: true, edits: None })]
// DESIGN [426]: 6e9 bytes ran as 5999951872, so a guest listing those runs on.
#[case::memory_in_decimal_units_as_lima_ran_it(docker(None, Some(6_000_000_000)), listed("Running", 4, 5_999_951_872, "29.10.1"), Guest::Made { running: true, edits: None })]
#[case::memory_below_a_mebibyte(docker(None, Some(1024)), listed("Running", 4, MIB, "29.10.1"), Guest::Made { running: true, edits: None })]
// DESIGN [210]: a stopped guest of another `cpus` is edited and started with no stop.
#[case::stopped_with_other_processors(docker(Some(4), None), listed("Stopped", 2, 2 * GIB, "29.10.1"), Guest::Made { running: false, edits: Some(nev![".cpus = 4".to_owned()]) })]
// Bytes, never GiB rounded: a guest a MiB off 6 GiB differs.
#[case::running_a_mebibyte_short(
    docker(None, Some(6 * GIB)),
    listed("Running", 4, 6 * GIB - MIB, "29.10.1"),
    Guest::Made { running: true, edits: Some(nev![".memory = \"6442450944\"".to_owned()]) }
)]
// DESIGN [429]: a guest whose file names another release is raised in place by a restart, whatever its size.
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
// DESIGN [208]: nothing makes or starts the guest but a command that needs Docker, an edit of a stopped one included.
#[case::never_made(None, None)]
#[case::stopped(Some(listed("Stopped", 2, 2 * GIB, "29.10.1")), None)]
#[case::stopped_at_another_release(Some(listed("Stopped", 2, 2 * GIB, "29.10.0")), None)]
#[case::broken(Some(listed("Broken", 2, 2 * GIB, "29.10.1")), None)]
// A running guest is read for what the backend holds on its Docker, and a stated size it lacks restarts it (DESIGN [210]).
#[case::running(Some(listed("Running", 2, 2 * GIB, "29.10.1")), Some(Guest::Made { running: true, edits: None }))]
#[case::running_at_another_size(Some(listed("Running", 1, 2 * GIB, "29.10.1")), Some(Guest::Made { running: true, edits: Some(nev![".cpus = 2".to_owned()]) }))]
fn command_that_needs_no_docker_leaves_a_guest_that_does_not_run(#[case] printed: Option<Vec<u8>>, #[case] want: Option<Guest>) {
    let needed = guest(&docker(Some(2), Some(2 * GIB)), Path::new(HOME), printed.as_deref(), false);
    assert_eq!(needed.ok(), Some(want), "listed: {:?}", printed.as_deref().map(String::from_utf8_lossy));
}

#[rstest]
// DESIGN [440]: `limactl edit` refuses a running guest, so a restart stops it first, edits its file, and starts it.
#[case::running(true, vec![vec!["stop", "zirbana"], vec!["edit", "--tty=false", "--set", ".cpus = 1", "--set", ".memory = \"1610612736\"", "zirbana"], vec!["start", "--tty=false", "zirbana"]])]
// `limactl stop` refuses a stopped guest (`pkg/instance/stop.go`), so a stopped one is edited and started.
#[case::stopped(false, vec![vec!["edit", "--tty=false", "--set", ".cpus = 1", "--set", ".memory = \"1610612736\"", "zirbana"], vec!["start", "--tty=false", "zirbana"]])]
fn restart_stops_a_running_guest_edits_its_file_and_starts_it(#[case] running: bool, #[case] want: Vec<Vec<&str>>) {
    let restart = Guest::Made { running, edits: Some(nev![".cpus = 1".to_owned(), ".memory = \"1610612736\"".to_owned()]) };
    assert_eq!(steps(&restart), want, "{restart:?}");
}

#[rstest]
#[case::stopped(false, vec![vec!["start", "--tty=false", "zirbana"]])]
#[case::running(true, vec![])]
fn guest_made_at_its_file_is_started_or_left_by_its_name(#[case] running: bool, #[case] want: Vec<Vec<&str>>) {
    let needed = Guest::Made { running, edits: None };
    assert_eq!(steps(&needed), want, "{needed:?}");
}

#[rstest]
// `research/lima-alone.md` section 03: a listing missing a field fails at the record that lacks it, and a guest Lima lists as being made or a
// size of another form at its own path.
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
// DESIGN [205]: a home of 55 bytes was created under `.zirbana/lima` with the guest `zirbana`, and one of 56 refused (`research/lima-alone.md`
// section 07).
#[case::fifty_five_bytes(55, None)]
#[case::forty_one_bytes(41, None)]
#[case::fifty_six_bytes(56, Some("is 56 bytes, past the 55 bytes Lima's guest sockets under `~/.zirbana/lima` allow"))]
#[case::a_hundred_bytes(100, Some("is 100 bytes, past the 55 bytes Lima's guest sockets under `~/.zirbana/lima` allow"))]
fn mac_home_past_55_bytes_is_refused_at_planning(#[case] length: usize, #[case] refusal: Option<&str>) {
    let home = format!("/Users/{}", "x".repeat(length - "/Users/".len()));
    let needed = guest(&Docker::default(), Path::new(&home), None, true);
    let want = refusal.map(|tail| format!("home `{home}` {tail}"));
    assert_eq!(needed.as_ref().err().map(ToString::to_string), want, "a home of {length} bytes: {needed:?}");
}

#[test]
fn mac_home_past_55_bytes_plans_a_command_that_needs_no_docker() {
    // DESIGN [205] and [208]: the refusal guards a guest Lima would make, and a command of no container makes none.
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
    // DESIGN [209]: `zirbana.lima` in `~/Library/LaunchAgents`, `limactl start --tty=false zirbana` with no `--foreground`, `RunAtLoad`,
    // `KeepAlive` true, `LIMA_HOME` and `PATH` of the engine's folder (decision [206]), and no `ProcessType`.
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
        "DESIGN [209]:\n{text}"
    );
    Ok(())
}

// --- [PINS]

/// A pin of two rows, the second architecture's file named first, each hash distinct, and a third row of four words.
const PIN: &str = concat!(
    "x86_64 https://example.com/v1.2.3/tool-x86_64 1111111111111111111111111111111111111111111111111111111111111111\n",
    "aarch64 https://example.com/v1.2.3/tool-arm64 2222222222222222222222222222222222222222222222222222222222222222\n",
    "arm64 https://example.com/v1.2.3/tool-arm64 3333333333333333333333333333333333333333333333333333333333333333 signed\n",
);

#[rstest]
#[case::first_row("x86_64", Some(("https://example.com/v1.2.3/tool-x86_64", "1111111111111111111111111111111111111111111111111111111111111111")))]
#[case::second_row("aarch64", Some(("https://example.com/v1.2.3/tool-arm64", "2222222222222222222222222222222222222222222222222222222222222222")))]
#[case::unlisted("riscv64", None)]
#[case::prefix_of_a_listed_one("x86", None)]
// A row of the architecture holding a word past its hash is no row of a pin.
#[case::row_of_four_words("arm64", None)]
fn pin_names_the_file_of_each_architecture_it_lists(#[case] arch: &str, #[case] want: Option<(&str, &str)>) {
    assert_eq!(pinned(PIN, arch), want, "{arch}");
}

#[rstest]
// DESIGN [413]: `lima` 2.3.0 from its GitHub release, with the SHA-256 its `SHA256SUMS` states.
#[case::on_apple_silicon("aarch64", "https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-arm64.tar.gz", "b7af444bd8f91d3c307477e562f2cf3bd7595d62b9429185e4fa841563578cfc")]
#[case::on_intel("x86_64", "https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-x86_64.tar.gz", "d58bc7d6b8158d638720d8c8fdb17eb58527dfead6a29a5b60f48a35ee4a65a6")]
fn limactl_is_pinned_at_its_release_for_each_mac(#[case] arch: &str, #[case] url: &str, #[case] sha256: &str) {
    assert_eq!(pinned(include_str!("../../crates/drivers/src/docker/lima.pin"), arch), Some((url, sha256)), "{arch}");
}

// --- [PROPERTIES]

proptest! {
    /// Every stated size, or the Mac's processors and half its memory where none is stated, reaches the file whatever the Mac holds, the memory as
    /// a multiple of one MiB no larger than asked and never below one, half the draws asking under a few MiB (DESIGN [207], [426], [427]).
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

    /// A guest listing the bytes and processors its file was written with, at the pinned release, runs on (DESIGN [210], [426]).
    #[test]
    fn every_guest_listing_what_its_file_states_runs_on(cpus in 1_u16.., memory in 1_u64.., running: bool) {
        let stated = docker(Some(cpus), Some(memory));
        let bytes = written(&stated, 1, 1)?.memory.parse::<u64>()?;
        let needed = guest(&stated, Path::new(HOME), Some(&listed(if running { "Running" } else { "Stopped" }, cpus, bytes, "29.10.1")), true);
        prop_assert_eq!(needed.ok(), Some(Some(Guest::Made { running, edits: None })));
    }
}
