//! The pure half of Colima on a Mac: the arguments and the folders of the `colima start` that runs the engine's guest, and whether a guest that runs
//! is left, restarted for a stated size, or started, with no program fetched, no command run, and no variable read.
//!
//! Written ahead of its code from `DESIGN.md` section 07.1, decisions [125], [205] to [208], [210], [426], and [427] of its section 16, the `docker`
//! field of `local` in `SHAPE.md` section 03.4, `research/this-computer.md` section 05, and the picks of `research/phase-05-plan.md` section 04.4
//! rows [03], [04], and [08] to [12], with the probe of its section 05.2 row [08]. The interface these tests call, in `zirbana_planner::colima`:
//! - `start(docker: &zirbana_document::Docker, processors: NonZero<usize>, memory: NonZero<u64>, home: &Path) -> Invocation`: the `colima start`
//!   of the guest `docker` of `local` sizes, on a Mac of `processors` processors and `memory` bytes whose user's home is `home`, as
//!   `thread::available_parallelism` and `sysinfo`'s `total_memory` give them to the driver
//! - `Invocation { arguments: Vec<String>, environment: BTreeMap<String, PathBuf> }`, deriving `Debug`: the arguments after the
//!   program, `start` first, and the variables the engine's folder gives the command
//! - `guest(docker: &zirbana_document::Docker, status: Option<&str>) -> Result<Guest, serde_path_to_error::Error<serde_json::Error>>`: what the
//!   guest needs, from the text `colima status --json --profile zirbana` printed, or `None` where it reported no running guest, decoding `cpu`
//!   and `memory` alone
//! - `Guest::{Start, Unchanged, Restart}`, fieldless, deriving `Debug`, `PartialEq`, and `Eq`
//!
//! Arguments are compared whole as Colima reads them: `start`, then each flag with the value after it in one order, since no line orders a command's
//! flags, `--activate=false` one argument since a boolean flag reads no value after it, and the value of `--memory` as the number it states, since
//! Colima reads a float of GiB (`colima cmd/start.go:189`). A memory reaches `--memory` as its bytes rounded down to a whole MiB, in GiB with every
//! digit that needs, and a status is compared with those rounded bytes (decision [426]).
//!
//! The driver reads a guest that is not running from the status command itself: on this Mac under Colima 0.10.3, `colima status --json` of a
//! profile with no running guest exited 1 and wrote `level=fatal msg="colima [profile=<profile>] is not running"` to standard error, which the driver
//! passes as `None`.
//!
//! Owed elsewhere, and tested nowhere here:
//! - The agent `zirbana.colima` of `start: 'login'` (decision [209]), a property list of `planner::supervisor` whose `ProgramArguments` are
//!   `<home>/.zirbana/bin/colima`, the `arguments` of `start`, and `--foreground`
//! - A guest whose Docker refuses the engine's API version, planned as a replacement (decision [429]), which the transport's refusal decides
//! - The fetch of `colima`, `lima`, and `docker` at their pins, the folders created before the first call, the lock of `colima/start.lock`, and the
//!   `PATH` holding the engine's `bin/` first (decision [206], section 04.4 rows [01], [02], [05]): the driver's, since the rest of that `PATH` is
//!   the caller's variable

use core::error::Error;
use core::num::NonZero;
use std::path::{Path, PathBuf};

use proptest::prelude::{prop_assert_eq, proptest};
use proptest::test_runner::TestCaseError;
use rstest::rstest;
use zirbana_document::{Docker, Document, DocumentError, decoded};
use zirbana_planner::colima::{Guest, Invocation, guest, start};

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// One GiB in bytes.
const GIB: u64 = 1 << 30;

/// Home of the user on the Mac every guest is started for.
const HOME: &str = "/Users/dev";

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, DocumentError> { decoded(document.replace("<version>", VERSION).as_bytes()) }

/// `docker` of `local` of a document of backend `tools`, with these fields, decoded: the one place the suite reads a field of a document.
fn docker(fields: &str) -> Result<Docker, Box<dyn Error>> {
    let document = decoded(format!(r#"{{"schema":"{VERSION}","backend":"tools","local":{{"docker":{{{fields}}}}}}}"#).as_bytes())?;
    Ok(document.local.ok_or("no `local`")?.docker)
}

/// The arguments of `colima start` for `docker` of `local`, on a Mac of this many processors and GiB of memory whose user's home is `HOME`.
fn started(docker: &Docker, processors: usize, gib: u64) -> Result<Invocation, Box<dyn Error>> {
    Ok(start(docker, NonZero::new(processors).ok_or("no processor")?, NonZero::new(gib * GIB).ok_or("no memory")?, Path::new(HOME)))
}

/// Each flag of a command with the value after it, in one order, each repeat kept.
type Flags = Vec<(String, Option<String>)>;

/// Arguments as Colima reads them: the first, then each flag with the value after it, a value being an argument that starts with no `-`, and the
/// value of `--memory` as the number it states.
fn read(arguments: &[String]) -> Result<(String, Flags), Box<dyn Error>> {
    let [first, rest @ ..] = arguments else { return Err("no arguments".into()) };
    let mut tokens = rest.iter().peekable();
    let mut flags = Vec::new();
    while let Some(flag) = tokens.next() {
        let value = tokens.next_if(|next| !next.starts_with('-')).cloned();
        let value = match (flag.as_str(), value) {
            ("--memory", Some(gib)) => Some(gib.parse::<f64>().map_err(|error| format!("`--memory {gib}`: {error}"))?.to_string()),
            (_, value) => value,
        };
        flags.push((flag.clone(), value));
    }
    flags.sort();
    Ok((first.clone(), flags))
}

/// The arguments of a start of the guest at these processors and GiB, read as Colima reads them (decisions [206] and [207], `phase-05-plan.md`
/// 04.4[03]): profile `zirbana`, no Docker context made current, Colima's 100 GiB disk, the `vz` type, the `docker` runtime, and no mount.
fn sized(cpus: &str, gib: &str) -> (String, Flags) {
    let pairs = [
        ("--profile", Some("zirbana")),
        ("--activate=false", None),
        ("--cpus", Some(cpus)),
        ("--memory", Some(gib)),
        ("--disk", Some("100")),
        ("--vm-type", Some("vz")),
        ("--runtime", Some("docker")),
        ("--mount", Some("none")),
    ];
    let mut flags = pairs.map(|(flag, value)| (flag.to_owned(), value.map(str::to_owned))).to_vec();
    flags.sort();
    ("start".to_owned(), flags)
}

/// Text `colima status --json` printed on this Mac under Colima 0.10.3 for the running `default` profile, with its profile and folder written as the
/// engine's and these processors and bytes of memory and disk.
fn status(cpu: u16, memory: u64, disk: u64) -> String {
    format!(
        concat!(
            r#"{{"display_name":"colima [profile=zirbana]","driver":"macOS Virtualization.Framework","arch":"aarch64","runtime":"docker","mount_type":"virtiofs","#,
            r#""docker_socket":"unix:///Users/dev/.zirbana/colima/zirbana/docker.sock","containerd_socket":"unix:///Users/dev/.zirbana/colima/zirbana/containerd.sock","#,
            r#""kubernetes":false,"cpu":{},"memory":{},"disk":{}}}"#,
        ),
        cpu, memory, disk,
    )
}

// --- [START]

#[rstest]
#[case::no_local_row(r#"{"schema":"<version>","backend":"tools"}"#)]
#[case::local_with_no_docker(include_str!("../fixtures/local-bare/document.json"))]
fn guest_with_no_stated_size_takes_every_processor_and_half_the_memory_of_its_mac(#[case] document: &str) -> Result<(), Box<dyn Error>> {
    let docker = golden(document)?.local.map_or_default(|local| local.docker);
    // DESIGN [207] and SHAPE 03.4: a Mac of 14 processors and 36 GiB, with no `local` row or no `docker` in it.
    assert_eq!(read(&started(&docker, 14, 36)?.arguments)?, sized("14", "18"), "document: {document}");
    Ok(())
}

#[rstest]
#[case::eight_gibibytes(8, "4")]
#[case::sixteen_gibibytes(16, "8")]
#[case::sixty_four_gibibytes(64, "32")]
#[case::one_hundred_twenty_eight_gibibytes(128, "64")]
// DESIGN [426]: 4.5 GiB is a whole count of MiB, written with every digit it needs.
#[case::an_odd_mac(9, "4.5")]
fn half_the_memory_of_each_mac_reaches_colima_in_gibibytes(#[case] gib: u64, #[case] half: &str) -> Result<(), Box<dyn Error>> {
    // DESIGN [207] and `phase-05-plan.md` 04.4[03]: half the Mac's memory as GiB.
    assert_eq!(read(&started(&Docker::default(), 8, gib)?.arguments)?, sized("8", half), "a Mac of 8 processors and {gib} GiB");
    Ok(())
}

#[rstest]
#[case::processors_alone(r#""cpus":4"#, "4", "18")]
#[case::one_processor(r#""cpus":1"#, "1", "18")]
#[case::memory_alone(r#""memory":"8GiB""#, "14", "8")]
#[case::memory_as_a_count_of_bytes(r#""memory":"8589934592""#, "14", "8")]
#[case::both(r#""cpus":4,"memory":"8GiB""#, "4", "8")]
// DESIGN [426]: 6e9 bytes are 5722 MiB rounded down, 5722/1024 GiB.
#[case::memory_in_decimal_units(r#""memory":"6GB""#, "14", "5.587890625")]
// DESIGN [426]: 6 GiB and 56 bytes round down to 6144 MiB.
#[case::memory_of_a_fraction_of_a_mebibyte(r#""memory":"6442451000""#, "14", "6")]
fn stated_size_replaces_the_size_of_its_mac(#[case] fields: &str, #[case] cpus: &str, #[case] gib: &str) -> Result<(), Box<dyn Error>> {
    // DESIGN [207]: each of `cpus` and `memory` replaces its own default alone, on a Mac of 14 processors and 36 GiB.
    assert_eq!(read(&started(&docker(fields)?, 14, 36)?.arguments)?, sized(cpus, gib), "docker: {{{fields}}}");
    Ok(())
}

#[rstest]
#[case::dev("/Users/dev", "/Users/dev/.zirbana/colima", "/Users/dev/.zirbana/docker")]
#[case::ops("/Users/ops", "/Users/ops/.zirbana/colima", "/Users/ops/.zirbana/docker")]
fn colima_keeps_its_home_and_docker_its_configuration_under_the_engines_folder(#[case] home: &str, #[case] colima: &str, #[case] config: &str) -> Result<(), Box<dyn Error>> {
    let invocation = start(&Docker::default(), NonZero::new(8).ok_or("no processor")?, NonZero::new(16 * GIB).ok_or("no memory")?, Path::new(home));
    // DESIGN [205]: `~/.zirbana` for user scope; DESIGN [206]: `COLIMA_HOME` at `colima/` and `DOCKER_CONFIG` at `docker/` of it.
    let read = |key: &str| invocation.environment.get(key).cloned();
    assert_eq!((read("COLIMA_HOME"), read("DOCKER_CONFIG")), (Some(PathBuf::from(colima)), Some(PathBuf::from(config))), "home {home}");
    Ok(())
}

// --- [GUEST]

#[rstest]
#[case::nothing_stated("")]
#[case::sizes_stated(r#""cpus":4,"memory":"8GiB""#)]
fn guest_that_does_not_run_is_started(#[case] fields: &str) -> Result<(), Box<dyn Error>> {
    // DESIGN [208]: the first command of each boot that needs Docker starts it.
    assert_eq!(guest(&docker(fields)?, None)?, Guest::Start, "docker: {{{fields}}}");
    Ok(())
}

#[rstest]
// Decision [210] compares a stated size alone, so a guest unlike the defaults of its Mac runs on.
#[case::nothing_stated("", 4, 6 * GIB, 100 * GIB, Guest::Unchanged)]
// The probe of `phase-05-plan.md` 05.2[08] printed `memory` 6442450944 and `disk` 107374182400 for 6 GiB and 100 GiB.
#[case::both_as_stated(r#""cpus":4,"memory":"6GiB""#, 4, 6_442_450_944, 107_374_182_400, Guest::Unchanged)]
#[case::memory_as_stated_alone(r#""memory":"6GiB""#, 12, 6_442_450_944, 100 * GIB, Guest::Unchanged)]
#[case::processors_as_stated_alone(r#""cpus":4"#, 4, 2 * GIB, 100 * GIB, Guest::Unchanged)]
#[case::memory_stated_as_its_count_of_bytes(r#""memory":"6442450944""#, 4, 6_442_450_944, 100 * GIB, Guest::Unchanged)]
// No field states a disk, so no disk restarts a guest.
#[case::disk_other_than_colimas(r#""cpus":4,"memory":"6GiB""#, 4, 6 * GIB, 60 * GIB, Guest::Unchanged)]
#[case::more_processors_stated(r#""cpus":6,"memory":"6GiB""#, 4, 6 * GIB, 100 * GIB, Guest::Restart)]
#[case::fewer_processors_stated(r#""cpus":4,"memory":"6GiB""#, 8, 6 * GIB, 100 * GIB, Guest::Restart)]
#[case::more_memory_stated(r#""cpus":4,"memory":"8GiB""#, 4, 6 * GIB, 100 * GIB, Guest::Restart)]
// Bytes, never GiB rounded (`phase-05-plan.md` 04.4[04]): a guest one byte short of 6 GiB differs.
#[case::memory_a_byte_short(r#""memory":"6GiB""#, 4, 6_442_450_943, 100 * GIB, Guest::Restart)]
#[case::memory_within_the_same_gibibyte(r#""memory":"6.5GiB""#, 4, 6 * GIB, 100 * GIB, Guest::Restart)]
#[case::processors_stated_alone_differ(r#""cpus":6"#, 4, 6 * GIB, 100 * GIB, Guest::Restart)]
#[case::memory_stated_alone_differs(r#""memory":"8GiB""#, 4, 6 * GIB, 100 * GIB, Guest::Restart)]
// DESIGN [426]: Colima ran `'6GB'` as 5722 MiB and reported 5999951872 bytes (`research/this-computer.md` 05[21]).
#[case::memory_in_decimal_units_as_colima_ran_it(r#""memory":"6GB""#, 4, 5_999_951_872, 100 * GIB, Guest::Unchanged)]
// `--memory 6.5` reported 6979321856 bytes (`research/this-computer.md` 05[21]).
#[case::half_a_gibibyte(r#""memory":"6.5GiB""#, 4, 6_979_321_856, 100 * GIB, Guest::Unchanged)]
fn running_guest_is_restarted_for_each_stated_size_it_lacks(#[case] fields: &str, #[case] cpu: u16, #[case] memory: u64, #[case] disk: u64, #[case] want: Guest) -> Result<(), Box<dyn Error>> {
    let printed = status(cpu, memory, disk);
    // DESIGN [210]: a stated `cpus` or `memory` that differs from what `colima status --json` reports is a restart.
    assert_eq!(guest(&docker(fields)?, Some(&printed))?, want, "docker: {{{fields}}}, status: {printed}");
    Ok(())
}

#[rstest]
#[case::no_field("{}")]
#[case::memory_missing(&status(4, 6 * GIB, 100 * GIB).replace(r#","memory":6442450944"#, ""))]
#[case::other_text(r#"level=fatal msg="colima [profile=zirbana] is not running""#)]
fn status_the_planner_cannot_read_fails(#[case] printed: &str) {
    // `phase-05-plan.md` 04.4[12]: a status missing `cpu` or `memory`, or no JSON, fails as `serde_json` decodes it.
    assert!(guest(&Docker::default(), Some(printed)).is_err(), "status: {printed}");
}

// --- [PROPERTIES]

proptest! {
    /// Every Mac's processors and twice any whole count of GiB reach a guest with no stated size as that many processors and that count of GiB
    /// (DESIGN [207]).
    #[test]
    fn every_mac_gives_its_processors_and_half_its_memory(processors in 1_usize..=256, half in 1_u64..=512) {
        let failed = |error: Box<dyn Error>| TestCaseError::fail(error.to_string());
        let arguments = started(&Docker::default(), processors, half * 2).map_err(failed)?.arguments;
        prop_assert_eq!(read(&arguments).map_err(failed)?, sized(&processors.to_string(), &half.to_string()));
    }

    /// Every stated size reaches the guest whatever the Mac holds (DESIGN [207]).
    #[test]
    fn every_stated_size_reaches_colima_whatever_the_mac(cpus in 1_u16..=64, gib in 1_u64..=256, processors in 1_usize..=256, host in 1_u64..=512) {
        let failed = |error: Box<dyn Error>| TestCaseError::fail(error.to_string());
        let stated = docker(&format!(r#""cpus":{cpus},"memory":"{gib}GiB""#)).map_err(failed)?;
        let arguments = started(&stated, processors, host).map_err(failed)?.arguments;
        prop_assert_eq!(read(&arguments).map_err(failed)?, sized(&cpus.to_string(), &gib.to_string()));
    }

    /// A running guest that reports the stated processors and memory in bytes is left, and one that reports another count of processors is restarted
    /// (DESIGN [210], `phase-05-plan.md` 04.4[04]).
    #[test]
    fn every_guest_reporting_its_stated_size_is_left_and_another_count_restarted(cpus in 2_u16..=64, gib in 1_u64..=256, step in 1_u16..=64, fewer in proptest::bool::ANY) {
        let failed = |error: Box<dyn Error>| TestCaseError::fail(error.to_string());
        let stated = docker(&format!(r#""cpus":{cpus},"memory":"{gib}GiB""#)).map_err(failed)?;
        let read = |cpu: u16| guest(&stated, Some(&status(cpu, gib * GIB, 100 * GIB))).map_err(|error| TestCaseError::fail(error.to_string()));
        prop_assert_eq!(read(cpus)?, Guest::Unchanged, "stated {} processors and {} GiB, reported alike", cpus, gib);
        // One step below the stated count, at least 1, or above it, so the guest reports another count.
        let other = if fewer { cpus.saturating_sub(step).max(1) } else { cpus + step };
        prop_assert_eq!(read(other)?, Guest::Restart, "stated {} processors, reported {}", cpus, other);
    }
}
