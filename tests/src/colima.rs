//! The pure half of Colima on a Mac: the arguments and the folders of the `colima start` that runs the engine's guest, whether a guest is left,
//! restarted for a stated size, replaced, or started, the commands that carry each out, and the row of a pin that names a program's file for an
//! architecture, with no program fetched, no command run, and no variable read.
//!
//! Written from `DESIGN.md` section 07.1, decisions [125], [205] to [208], [210], [413], [426], [427], [429], and [440] of its section 16, the
//! `docker` field of `local` in `SHAPE.md` section 03.4, `research/this-computer.md` section 05, and the picks of `research/phase-05-plan.md`
//! sections 03 and 04.4, with the probe of its section 05.2 row [08]. The interface these tests call, in `zirbana_planner::colima`:
//! - `start(docker: &zirbana_document::Docker, processors: NonZero<usize>, memory: NonZero<u64>, home: &Path) -> Invocation`: the `colima start`
//!   of the guest `docker` of `local` sizes, on a Mac of `processors` processors and `memory` bytes whose user's home is `home`, as
//!   `thread::available_parallelism` and `sysinfo`'s `total_memory` give them to the driver
//! - `Invocation { arguments: Vec<String>, environment: [(&'static str, PathBuf); 2] }`, deriving `Debug`: the arguments after the program, `start`
//!   first, and the two variables the engine's folder gives the command
//! - `Observed::{Stopped, Running(Vec<u8>), Outdated}`: what the driver saw of the guest, no running guest, the bytes `colima status --json
//!   --profile zirbana` printed of a running one, or a running one whose Docker refused the engine's API version as too new
//! - `guest(docker: &zirbana_document::Docker, observed: &Observed) -> Result<Guest, serde_path_to_error::Error<serde_json::Error>>`: what the
//!   guest needs, decoding `cpu` and `memory` of the one object a running guest's status prints
//! - `Guest::{Start, Unchanged, Restart, Replace}`, fieldless, deriving `Debug`, `PartialEq`, and `Eq`
//! - `steps(guest: Guest, start: Vec<String>) -> Vec<Vec<String>>`: the commands of `colima` that carry out what the guest needs, in order, each
//!   the arguments after the program, `start` being the arguments `start` gave
//! - `pinned(pin: &str, arch: &str) -> Option<(&str, &str)>`: the URL and the SHA-256 of the file a pin names for an architecture, a pin being one
//!   row per architecture of the architecture as Rust's `std::env::consts::ARCH` names it, the URL, and the SHA-256 in hex
//! - `STATUS: [&str; 4]`: the arguments of `colima` that print the status of the engine's guest
//!
//! Arguments are compared whole as Colima reads them: `start`, then each flag with the value after it in one order, since no line orders a command's
//! flags, and `--activate=false` one argument since a boolean flag reads no value after it. A memory reaches `--memory` as its bytes rounded down to
//! a whole MiB and never below one, in GiB with every digit that needs and no more, and a status is compared with those rounded bytes (decision
//! [426]), which Colima reads as a float of GiB (`colima cmd/start.go:189`).
//!
//! The driver reads a guest that is not running from the status command itself: on this Mac under Colima 0.10.3, `colima status --json` of a
//! profile with no running guest exited 1 and wrote `level=fatal msg="colima [profile=<profile>] is not running"` to standard error, which the driver
//! passes as `Observed::Stopped`.
//!
//! Owed elsewhere, and tested nowhere here:
//! - The agent `zirbana.colima` of `start: 'login'` (decision [209]), a property list of `planner::supervisor` whose `ProgramArguments` are
//!   `<home>/.zirbana/bin/colima`, the `arguments` of `start`, and `--foreground`, and its reload in place of a planned restart (decision [440])
//! - The fetch of `colima`, `lima`, and `docker` at their pins and again once a pin changes, the folders created before the first call, the lock of
//!   `colima/start.lock`, the `PATH` holding the engine's `bin/` first, an observation that makes and fetches nothing, and the refusal the driver
//!   observes as `Outdated` (decision [206], section 04.4 rows [01], [02], [05]): the driver's, in `live-tests/tests/colima_starts_under_its_home.rs`

use core::num::NonZero;
use core::{assert_matches, iter};
use std::path::{Path, PathBuf};

use proptest::prelude::{any, prop, prop_assert_eq, prop_assume, proptest};
use rstest::rstest;
use serde_json::error::Category;
use zirbana_document::{Docker, DockerStart};
use zirbana_planner::colima::{Guest, Observed, STATUS, guest, pinned, start, steps};
use zirbana_types::Size;

/// One MiB in bytes.
const MIB: u64 = 1 << 20;

/// One GiB in bytes.
const GIB: u64 = 1 << 30;

/// What `colima status --json` printed on a Mac, its home path written as a neutral one, under Colima 0.10.3 for its running `default` profile of 4 processors, 6 GiB, and
/// Colima's 100 GiB disk, its final newline included (`phase-05-plan.md` section 03, open row [149]).
const PRINTED: &str = concat!(
    r#"{"display_name":"colima","driver":"macOS Virtualization.Framework","arch":"aarch64","runtime":"docker","mount_type":"virtiofs","#,
    r#""docker_socket":"unix:///Users/dev/.config/colima/default/docker.sock","#,
    r#""containerd_socket":"unix:///Users/dev/.config/colima/default/containerd.sock","#,
    r#""kubernetes":false,"cpu":4,"memory":6442450944,"disk":107374182400}"#,
    "\n",
);

/// `docker` of `local` stating these processors and bytes of memory.
fn docker(cpus: Option<u16>, memory: Option<u64>) -> Docker { Docker { cpus: cpus.and_then(NonZero::new), memory: memory.and_then(NonZero::new).map(Size), start: None } }

/// The `colima start` of `docker` on a Mac of this many processors and bytes whose user's home is `/Users/dev`.
fn started(docker: &Docker, processors: usize, memory: u64) -> Option<Vec<String>> { Some(start(docker, NonZero::new(processors)?, NonZero::new(memory)?, Path::new("/Users/dev")).arguments) }

/// Arguments as Colima reads them: the first, then each flag with the value after it, a value being an argument that starts with no `-`.
fn read(arguments: &[String]) -> Option<(&str, Vec<(&str, Option<&str>)>)> {
    let (first, rest) = arguments.split_first()?;
    let mut tokens = rest.iter().map(String::as_str).peekable();
    let mut flags = iter::from_fn(|| tokens.next().map(|flag| (flag, tokens.next_if(|next| !next.starts_with('-'))))).collect::<Vec<_>>();
    flags.sort_unstable();
    Some((first, flags))
}

/// The arguments of a start of the guest at these processors and GiB, read as Colima reads them (decisions [206] and [207], `phase-05-plan.md`
/// 04.4[03]): profile `zirbana`, no Docker context made current, Colima's 100 GiB disk, the `vz` type, the `docker` runtime, and no mount.
fn sized<'size>(cpus: &'size str, gib: &'size str) -> (&'static str, Vec<(&'size str, Option<&'size str>)>) {
    let mut flags = vec![
        ("--profile", Some("zirbana")),
        ("--activate=false", None),
        ("--cpus", Some(cpus)),
        ("--memory", Some(gib)),
        ("--disk", Some("100")),
        ("--vm-type", Some("vz")),
        ("--runtime", Some("docker")),
        ("--mount", Some("none")),
    ];
    flags.sort_unstable();
    ("start", flags)
}

/// `PRINTED` with these processors and bytes of memory, as `colima status --json` prints a guest of the engine's profile.
fn status(cpu: u16, memory: u64) -> String {
    format!(
        concat!(
            r#"{{"display_name":"colima [profile=zirbana]","driver":"macOS Virtualization.Framework","arch":"aarch64","runtime":"docker","#,
            r#""mount_type":"virtiofs","docker_socket":"unix:///Users/dev/.zirbana/colima/zirbana/docker.sock","#,
            r#""containerd_socket":"unix:///Users/dev/.zirbana/colima/zirbana/containerd.sock","kubernetes":false,"#,
            r#""cpu":{},"memory":{},"disk":107374182400}}"#,
            "\n",
        ),
        cpu, memory,
    )
}

/// A running guest whose status printed this text.
fn running(printed: &str) -> Observed { Observed::Running(printed.as_bytes().to_vec()) }

// --- [START]

#[rstest]
// DESIGN [207] and SHAPE 03.4: with no stated size, every processor and half the memory of the Mac.
#[case::nothing_stated(Docker::default(), 14, 36 * GIB, "14", "18")]
#[case::a_mac_of_an_odd_count_of_gibibytes(Docker::default(), 8, 9 * GIB, "8", "4.5")]
#[case::a_mac_of_128_gibibytes(Docker::default(), 16, 128 * GIB, "16", "64")]
// DESIGN [426]: half of 3 MiB rounds down to 1 MiB, 1/1024 GiB, with all ten digits.
#[case::a_mac_of_three_mebibytes(Docker::default(), 1, 3 * MIB, "1", "0.0009765625")]
// DESIGN [207]: each of `cpus` and `memory` replaces its own default alone.
#[case::processors_alone(docker(Some(4), None), 14, 36 * GIB, "4", "18")]
#[case::one_processor(docker(Some(1), None), 14, 36 * GIB, "1", "18")]
#[case::memory_alone(docker(None, Some(8 * GIB)), 14, 36 * GIB, "14", "8")]
#[case::both(docker(Some(4), Some(8 * GIB)), 14, 36 * GIB, "4", "8")]
// DESIGN [426]: 6e9 bytes are 5722 MiB rounded down, 5722/1024 GiB.
#[case::memory_in_decimal_units(docker(None, Some(6_000_000_000)), 14, 36 * GIB, "14", "5.587890625")]
// DESIGN [426]: 6 GiB and 56 bytes round down to 6144 MiB.
#[case::memory_of_a_fraction_of_a_mebibyte(docker(None, Some(6 * GIB + 56)), 14, 36 * GIB, "14", "6")]
// DESIGN [426]: 1025 MiB are 1 + 1/1024 GiB, the tenth digit not 0.
#[case::memory_of_an_odd_count_of_mebibytes(docker(None, Some(1025 * MIB)), 14, 36 * GIB, "14", "1.0009765625")]
// DESIGN [426], as `phase-05-plan.md` section 03 states it: a stated 1 KiB reaches Colima as one MiB, never as 0.
#[case::memory_below_a_mebibyte(docker(None, Some(1024)), 14, 36 * GIB, "14", "0.0009765625")]
// DESIGN [427]: a stated size past the Mac's passes as stated.
#[case::past_the_mac(docker(Some(32), Some(64 * GIB)), 4, 8 * GIB, "32", "64")]
// DESIGN [209]: `start: 'login'` changes when the guest starts, never its arguments.
#[case::started_at_login(Docker { start: Some(DockerStart::Login), ..Docker::default() }, 14, 36 * GIB, "14", "18")]
fn guest_takes_its_stated_size_or_its_macs(#[case] docker: Docker, #[case] processors: usize, #[case] bytes: u64, #[case] cpus: &str, #[case] gib: &str) {
    let arguments = started(&docker, processors, bytes);
    assert_eq!(arguments.as_deref().and_then(read), Some(sized(cpus, gib)), "docker: {docker:?}, Mac: {processors} processors, {bytes} bytes");
}

#[rstest]
#[case::dev("/Users/dev", "/Users/dev/.zirbana/colima", "/Users/dev/.zirbana/docker")]
#[case::ops("/Users/ops", "/Users/ops/.zirbana/colima", "/Users/ops/.zirbana/docker")]
fn colima_keeps_its_home_and_docker_its_configuration_under_the_engines_folder(#[case] home: &str, #[case] colima: &str, #[case] config: &str) {
    let invocation = start(&Docker::default(), NonZero::<usize>::MIN, NonZero::<u64>::MIN, Path::new(home));
    // DESIGN [205]: `~/.zirbana` for user scope; DESIGN [206]: `COLIMA_HOME` at `colima/` and `DOCKER_CONFIG` at `docker/` of it, and no other.
    assert_eq!(invocation.environment, [("COLIMA_HOME", PathBuf::from(colima)), ("DOCKER_CONFIG", PathBuf::from(config))], "home {home}");
}

// --- [GUEST]

#[rstest]
#[case::nothing_stated(Docker::default())]
#[case::everything_stated(Docker { start: Some(DockerStart::Login), ..docker(Some(4), Some(8 * GIB)) })]
fn guest_that_does_not_run_is_started(#[case] docker: Docker) {
    // DESIGN [208]: the first command of each boot that needs Docker starts it.
    assert_matches!(guest(&docker, &Observed::Stopped), Ok(Guest::Start), "docker: {docker:?}");
}

#[rstest]
#[case::nothing_stated(Docker::default())]
#[case::everything_stated(Docker { start: Some(DockerStart::Login), ..docker(Some(4), Some(8 * GIB)) })]
fn guest_whose_docker_refuses_the_engines_version_is_replaced(#[case] docker: Docker) {
    // DESIGN [429]: a guest keeps the Docker of the Colima release that made it, so one whose Docker is older than the engine names is replaced,
    // whatever its size.
    assert_matches!(guest(&docker, &Observed::Outdated), Ok(Guest::Replace), "docker: {docker:?}");
}

#[rstest]
// Decision [210] compares a stated size alone, so a guest unlike the defaults of its Mac runs on.
#[case::nothing_stated(docker(None, None), &status(4, 6 * GIB), Guest::Unchanged)]
// The probe of `phase-05-plan.md` 05.2[08] printed `memory` 6442450944 for 6 GiB.
#[case::both_as_stated(docker(Some(4), Some(6 * GIB)), &status(4, 6_442_450_944), Guest::Unchanged)]
#[case::memory_as_stated_alone(docker(None, Some(6 * GIB)), &status(12, 6_442_450_944), Guest::Unchanged)]
#[case::processors_as_stated_alone(docker(Some(4), None), &status(4, 2 * GIB), Guest::Unchanged)]
// `phase-05-plan.md` section 03: the bytes Colima printed, its final newline included.
#[case::as_colima_printed_it(docker(Some(4), Some(6 * GIB)), PRINTED, Guest::Unchanged)]
// No field states a disk, so no disk restarts a guest.
#[case::disk_other_than_colimas(docker(Some(4), Some(6 * GIB)), r#"{"cpu":4,"memory":6442450944,"disk":64424509440}"#, Guest::Unchanged)]
#[case::more_processors_stated(docker(Some(6), Some(6 * GIB)), &status(4, 6 * GIB), Guest::Restart)]
#[case::fewer_processors_stated(docker(Some(4), Some(6 * GIB)), &status(8, 6 * GIB), Guest::Restart)]
#[case::processors_stated_alone_differ(docker(Some(6), None), &status(4, 6 * GIB), Guest::Restart)]
#[case::more_memory_stated(docker(Some(4), Some(8 * GIB)), &status(4, 6 * GIB), Guest::Restart)]
#[case::less_memory_stated(docker(Some(4), Some(4 * GIB)), &status(4, 6 * GIB), Guest::Restart)]
// Bytes, never GiB rounded (`phase-05-plan.md` 04.4[04]): a guest a byte off 6 GiB differs either way.
#[case::memory_a_byte_short(docker(None, Some(6 * GIB)), &status(4, 6 * GIB - 1), Guest::Restart)]
#[case::memory_a_byte_over(docker(None, Some(6 * GIB)), &status(4, 6 * GIB + 1), Guest::Restart)]
#[case::memory_within_the_same_gibibyte(docker(None, Some(6 * GIB + 512 * MIB)), &status(4, 6 * GIB), Guest::Restart)]
// DESIGN [426]: Colima ran `'6GB'` as 5722 MiB and reported 5999951872 bytes (`research/this-computer.md` 05[21]), never the bytes stated.
#[case::memory_in_decimal_units_as_colima_ran_it(docker(None, Some(6_000_000_000)), &status(4, 5_999_951_872), Guest::Unchanged)]
#[case::memory_in_decimal_units_as_stated(docker(None, Some(6_000_000_000)), &status(4, 6_000_000_000), Guest::Restart)]
// `--memory 6.5` reported 6979321856 bytes (`research/this-computer.md` 05[21]).
#[case::half_a_gibibyte(docker(None, Some(6 * GIB + 512 * MIB)), &status(4, 6_979_321_856), Guest::Unchanged)]
// DESIGN [426]: a stated 1 KiB ran as one MiB, so a guest reporting 1048576 bytes runs on.
#[case::memory_below_a_mebibyte(docker(None, Some(1024)), &status(4, 1_048_576), Guest::Unchanged)]
fn running_guest_is_restarted_for_each_stated_size_it_lacks(#[case] docker: Docker, #[case] printed: &str, #[case] want: Guest) {
    // DESIGN [210]: a stated `cpus` or `memory` that differs from what `colima status --json` reports is a restart.
    assert_matches!(guest(&docker, &running(printed)), Ok(got) if got == want, "docker: {docker:?}, status: {printed}");
}

#[rstest]
// `phase-05-plan.md` 04.4[12]: a status missing `cpu` or `memory`, or no JSON, fails at its path as `serde_json` decodes it.
#[case::no_field("{}", ".", Category::Data)]
#[case::processors_missing(r#"{"memory":6442450944,"disk":107374182400}"#, ".", Category::Data)]
#[case::memory_missing(r#"{"cpu":4,"disk":107374182400}"#, ".", Category::Data)]
#[case::processors_as_text(r#"{"cpu":"4","memory":6442450944}"#, "cpu", Category::Data)]
#[case::memory_below_zero(r#"{"cpu":4,"memory":-1}"#, "memory", Category::Data)]
#[case::other_text(r#"level=fatal msg="colima [profile=zirbana] is not running""#, ".", Category::Syntax)]
#[case::nothing("", ".", Category::Eof)]
// `phase-05-plan.md` section 03: Colima prints one object, so text after it, a second object, and a list in its place are refused at the root.
#[case::text_after_the_object(&format!("{PRINTED}colima"), ".", Category::Syntax)]
#[case::a_second_object(&format!("{PRINTED}{}", status(8, 8 * GIB)), ".", Category::Syntax)]
#[case::a_list("[4,6442450944]", ".", Category::Data)]
fn status_the_planner_cannot_read_fails_at_its_path(#[case] printed: &str, #[case] path: &str, #[case] category: Category) {
    let refused = &guest(&docker(Some(4), Some(6 * GIB)), &running(printed));
    assert!(matches!(refused, Err(error) if error.path().to_string() == path && error.inner().classify() == category), "status: {printed}, refused: {refused:?}");
}

// --- [STEPS]

#[rstest]
// DESIGN [208]: a guest that does not run takes the engine's start alone.
#[case::started(Guest::Start, vec![])]
// DESIGN [440]: Colima ignores a size given to a running guest and a restart starts from its saved settings, so the guest is stopped and takes the
// engine's start with the stated size.
#[case::restarted(Guest::Restart, vec![("stop", vec![("--profile", Some("zirbana"))])])]
// DESIGN [429]: `colima delete` without `--data` keeps the disk that holds `/var/lib/docker`, and `--force` asks nothing, where Colima prompts on its
// standard input otherwise (`colima cmd/delete.go:29`, `app/app.go:230-243` at v0.10.3).
#[case::replaced(Guest::Replace, vec![("delete", vec![("--force", None), ("--profile", Some("zirbana"))])])]
fn each_guest_is_carried_out_by_its_steps_then_the_engines_start(#[case] guest: Guest, #[case] before: Vec<(&str, Vec<(&str, Option<&str>)>)>) {
    let start = started(&docker(Some(3), Some(5 * GIB)), 14, 36 * GIB).unwrap_or_default();
    let carried = steps(guest, start.clone());
    let want = before.into_iter().map(|(first, mut flags)| {
        flags.sort_unstable();
        (first, flags)
    });
    assert_eq!(carried.iter().map(|step| read(step)).collect::<Vec<_>>(), want.map(Some).chain([read(&start)]).collect::<Vec<_>>(), "steps of {start:?}");
}

#[test]
fn status_is_read_as_one_json_object_of_the_engines_profile() {
    // `research/this-computer.md` 05[14]: `colima status --json` prints one JSON object; DESIGN [206]: of profile `zirbana`.
    assert_eq!(read(&STATUS.map(str::to_owned)), Some(("status", vec![("--json", None), ("--profile", Some("zirbana"))])), "{STATUS:?}");
}

#[test]
fn guest_that_runs_at_its_size_takes_no_step() {
    // DESIGN [210]: a running guest at its stated size is left as it runs.
    let start = started(&docker(Some(3), Some(5 * GIB)), 14, 36 * GIB).unwrap_or_default();
    assert_eq!(steps(Guest::Unchanged, start), Vec::<Vec<String>>::new());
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
    // `phase-05-plan.md` 04.4[01]: one pin per program, holding its file for each Mac architecture.
    assert_eq!(pinned(PIN, arch), want, "{arch}");
}

#[rstest]
// DESIGN [413]: `colima` 0.10.3 from its GitHub release, whose assets name the Mac's architecture `arm64` or `x86_64`.
#[case::colima_on_apple_silicon(include_str!("../../crates/drivers/src/docker/colima.pin"), "aarch64", "https://github.com/abiosoft/colima/releases/download/v0.10.3/colima-Darwin-arm64")]
#[case::colima_on_intel(include_str!("../../crates/drivers/src/docker/colima.pin"), "x86_64", "https://github.com/abiosoft/colima/releases/download/v0.10.3/colima-Darwin-x86_64")]
// DESIGN [413]: `lima` 2.3.0 from its GitHub release.
#[case::lima_on_apple_silicon(include_str!("../../crates/drivers/src/docker/lima.pin"), "aarch64", "https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-arm64.tar.gz")]
#[case::lima_on_intel(include_str!("../../crates/drivers/src/docker/lima.pin"), "x86_64", "https://github.com/lima-vm/lima/releases/download/v2.3.0/lima-2.3.0-Darwin-x86_64.tar.gz")]
// DESIGN [413]: the `docker` client 29.10.0 from Docker's static builds, which name the architecture `aarch64` or `x86_64`.
#[case::docker_on_apple_silicon(include_str!("../../crates/drivers/src/docker/docker.pin"), "aarch64", "https://download.docker.com/mac/static/stable/aarch64/docker-29.10.0.tgz")]
#[case::docker_on_intel(include_str!("../../crates/drivers/src/docker/docker.pin"), "x86_64", "https://download.docker.com/mac/static/stable/x86_64/docker-29.10.0.tgz")]
fn each_program_is_pinned_at_its_release_for_each_mac(#[case] pin: &str, #[case] arch: &str, #[case] file: &str) {
    let found = pinned(pin, arch);
    let hashed = found.is_some_and(|(_, sha256)| sha256.len() == 64 && sha256.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_eq!((found.map(|(url, _)| url), hashed), (Some(file), true), "{arch} of {pin}: the release's file and a SHA-256 in lowercase hex");
}

// --- [PROPERTIES]

proptest! {
    /// Every stated size, or the Mac's processors and half its memory where none is stated, reaches the guest whatever the Mac holds, the memory as
    /// its whole MiB and never below one, in GiB written out by long division (DESIGN [207], [426], [427]).
    #[test]
    fn every_guest_takes_each_stated_size_or_its_macs(
        cpus in prop::option::of(1_u16..),
        memory in prop::option::of(1_u64..),
        processors in 1_usize..,
        mac in 1_u64..,
    ) {
        let mebibytes = (memory.unwrap_or(mac / 2) / MIB).max(1);
        let fraction = iter::successors(Some(mebibytes % 1024 * 10), |rest| Some(rest % 1024 * 10))
            .take_while(|rest| *rest != 0)
            .map(|rest| u32::try_from(rest / 1024).ok().and_then(|digit| char::from_digit(digit, 10)))
            .collect::<Option<String>>();
        let gib = fraction.map(|fraction| if fraction.is_empty() { (mebibytes / 1024).to_string() } else { format!("{}.{fraction}", mebibytes / 1024) });
        let want = cpus.map_or(processors, usize::from).to_string();
        let arguments = started(&docker(cpus, memory), processors, mac);
        prop_assert_eq!(arguments.as_deref().and_then(read), gib.as_deref().map(|gib| sized(&want, gib)));
    }

    /// A running guest that reports each stated size as `start` gave it runs on, whatever it reports of a size no field states (DESIGN [210], [426]).
    #[test]
    fn every_guest_reporting_its_stated_size_runs_on(
        cpus in prop::option::of(1_u16..),
        memory in prop::option::of(1_u64..),
        cpu in any::<u16>(),
        reported in any::<u64>(),
    ) {
        let printed = status(cpus.unwrap_or(cpu), memory.map_or(reported, |bytes| (bytes / MIB).max(1) * MIB));
        prop_assert_eq!(guest(&docker(cpus, memory), &running(&printed))?, Guest::Unchanged, "status: {}", printed);
    }

    /// A running guest that reports any other count of processors, or memory a byte or more off what `start` gave it, is restarted (DESIGN [210],
    /// `phase-05-plan.md` 04.4[04]).
    #[test]
    fn every_guest_reporting_another_size_is_restarted(cpus in 1_u16.., memory in 1_u64.., cpu in any::<u16>(), bytes in any::<u64>()) {
        let (stated, given) = (docker(Some(cpus), Some(memory)), (memory / MIB).max(1) * MIB);
        prop_assume!(cpu != cpus && bytes != given);
        prop_assert_eq!(guest(&stated, &running(&status(cpu, given)))?, Guest::Restart, "{} processors", cpu);
        prop_assert_eq!(guest(&stated, &running(&status(cpus, bytes)))?, Guest::Restart, "{} bytes", bytes);
    }
}
