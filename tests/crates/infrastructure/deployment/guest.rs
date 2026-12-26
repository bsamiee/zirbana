use core::num::NonZero;

use rstest::rstest;
use zirbana::local::{Docker, DockerStart};
use zirbana::quantities::Size;
use zirbana_deployment::development::guest::largest;

// --- [FIXTURES] ------------------------------------------------------------------------

fn sized(cpus: u16, gibibytes: u64) -> Docker { Docker { cpus: NonZero::new(cpus), memory: NonZero::new(gibibytes << 30).map(Size), start: None } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::one_checkout_gets_what_it_asks(&[sized(1, 2)], sized(1, 2))]
#[case::each_size_comes_from_whoever_asks_for_most(&[sized(2, 12), sized(8, 3), sized(6, 6)], sized(8, 12))]
#[case::a_checkout_without_a_size_keeps_the_default_beside_smaller_ones(&[sized(2, 2), sized(0, 0), sized(3, 4)], sized(0, 0))]
#[case::more_than_the_default_serves_a_checkout_without_a_size(&[sized(2, 12), sized(0, 0)], sized(0, 12))]
#[case::one_that_starts_at_sign_in_is_enough(&[sized(6, 6), Docker { start: Some(DockerStart::Login), ..sized(6, 6) }], Docker { start: Some(DockerStart::Login), ..sized(6, 6) })]
fn the_guest_holds_the_most_any_checkout_asks_for_whichever_ran_last(#[case] asked: &[Docker], #[case] want: Docker) {
    let ran = [largest(asked, 8, 16 << 30), largest(&asked.iter().rev().copied().collect::<Vec<_>>(), 8, 16 << 30)];
    assert_eq!(ran, [want, want], "{asked:?}");
}

#[test]
fn a_small_mac_keeps_an_explicit_request_above_limas_effective_default() {
    assert_eq!(largest(&[sized(0, 0), sized(3, 3)], 2, 4 << 30), sized(3, 3));
}
