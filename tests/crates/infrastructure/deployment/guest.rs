use core::assert_matches;
use core::num::{NonZero, ParseIntError};
use std::ffi::OsStr;
use std::path::Path;

use rstest::rstest;
use zirbana::local::{Docker, DockerStart};
use zirbana::quantities::Size;
use zirbana_deployment::development::guest::{configuration, largest};
use zirbana_deployment::host::paths::{Directory, EngineHome, LIMA_INSTANCE, Location};
use zirbana_lima::{Lima, LimaError};

// --- [FIXTURES] ------------------------------------------------------------------------

fn sized(cpus: u16, gibibytes: u64) -> Docker { Docker { cpus: NonZero::new(cpus), memory: NonZero::new(gibibytes << 30).map(Size), start: None } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SIZING]

#[rstest]
#[case::one_checkout_gets_what_it_asks(&[sized(1, 2)], sized(1, 2))]
#[case::each_size_comes_from_whoever_asks_for_most(&[sized(2, 12), sized(8, 3), sized(6, 6)], sized(8, 12))]
#[case::a_checkout_without_a_size_keeps_the_default_beside_smaller_ones(&[sized(2, 2), sized(0, 0), sized(3, 4)], sized(0, 0))]
#[case::more_than_the_default_serves_a_checkout_without_a_size(&[sized(2, 12), sized(0, 0)], sized(0, 12))]
#[case::one_that_starts_at_sign_in_is_enough(&[sized(6, 6), Docker { start: Some(DockerStart::Login), ..sized(6, 6) }], Docker { start: Some(DockerStart::Login), ..sized(6, 6) })]
fn the_guest_holds_the_most_any_checkout_asks_for_whichever_ran_last(#[case] asked: &[Docker], #[case] want: Docker) {
    let ran = [largest(asked, 8, 16 << 30), largest(asked.iter().rev(), 8, 16 << 30)];
    assert_eq!(ran, [want, want], "{asked:?}");
}

#[rstest]
#[case::both(2, 4, sized(3, 3))]
#[case::cpu_only(2, 8, sized(3, 0))]
#[case::memory_only(8, 4, sized(0, 3))]
#[case::equal_to_both_defaults(3, 6, sized(0, 0))]
fn an_explicit_request_overrides_only_the_defaults_it_exceeds(#[case] cpus: u32, #[case] gibibytes: u64, #[case] want: Docker) {
    assert_eq!(largest(&[sized(0, 0), sized(3, 3)], cpus, gibibytes << 30), want);
}

#[rstest]
#[case::both_explicit(2, 6_000_000_000, NonZero::new(3), Some(6_001_000_448))]
#[case::default_cpu(8, 6_000_000_000, None, Some(6_001_000_448))]
#[case::default_memory(2, 1 << 30, NonZero::new(3), None)]
fn shared_sizes_reach_lima_in_whole_mebibytes(#[case] cpus: u32, #[case] requested: u64, #[case] expected: Option<NonZero<u16>>, #[case] bytes: Option<u64>) -> Result<(), ParseIntError> {
    let cpu = Docker { start: Some(DockerStart::Login), ..sized(3, 0) };
    let ram = Docker { memory: NonZero::new(requested).map(Size), ..Docker::default() };
    let shared = largest(&[ram, cpu], cpus, 16 << 30);
    let template = configuration(&shared).template();
    let allocated = template.get("memory").and_then(serde_json::Value::as_str).map(str::parse::<u64>).transpose()?;
    assert_eq!((shared.cpus, allocated, shared.start), (expected, bytes, cpu.start), "{cpus} host CPUs and {requested} requested bytes");
    Ok(())
}

// --- [SOCKETS]

#[tokio::test]
async fn a_home_too_deep_for_a_socket_is_refused_where_the_guest_is_read() -> Result<(), LimaError> {
    let read = async |home: &Path| {
        let home = EngineHome::User(home);
        let lima = Lima::new(home.path(Location::Limactl), home.path(Location::Directory(Directory::Lima)), OsStr::new(""))?;
        lima.instance(LIMA_INSTANCE).await
    };
    let short = Path::new("/Users").join("é".repeat(24));
    let long = short.join("é".repeat(24));
    assert_eq!(read(&short).await?, None, "{}", short.display());
    assert_matches!(read(&long).await, Err(LimaError::SocketPath { instance, .. }) if instance == LIMA_INSTANCE, "{}", long.display());
    Ok(())
}
