use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use std::time::Instant;

use rstest::rstest;
use zirbana_document::Label;
use zirbana_session::{Counts, label};

// --- [CONSTANTS] -----------------------------------------------------------------------

#[expect(clippy::disallowed_methods, reason = "The planner takes each instant from its caller, and these tests run no runtime")]
static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn after(milliseconds: u64) -> Instant { *STARTED + Duration::from_millis(milliseconds) }

fn runner() -> Label { label(71_692, 1_764_000_000, 4242, None) }

fn tools() -> Label { label(71_693, 1_764_000_000, 4242, None) }

fn fresh() -> Counts { Counts::new(*STARTED, Duration::from_secs(10), Duration::from_mins(1)) }

// --- [LABEL]

#[rstest]
#[case::without_a_namespace(None, "37ce72412d54753578f0a288dd1c77b5bc7885fc50b103d3d5903b4d8471b206")]
#[case::in_a_pid_namespace(Some(4_026_531_836), "b516dac7c9fbff7c5f1f727f359990459d86d23e458e3f9839938613f9ee5c86")]
fn caller_label_is_the_sha256_of_its_process_id_start_group_and_namespace_in_decimal(#[case] namespace: Option<u64>, #[case] digest: &str) {
    assert_eq!(label(71_692, 1_764_000_000, 4242, namespace).into_inner(), digest, "`71692:1764000000:4242` and namespace {namespace:?}");
}

// --- [DUE]

#[rstest]
#[case::one_hold_beside_a_held_label(fresh().held(&tools()).held(&runner()).closed(&runner(), after(1_000)), 11_000)]
#[case::two_holds_closed_in_turn(fresh().held(&runner()).held(&runner()).closed(&runner(), after(1_000)).closed(&runner(), after(6_000)), 16_000)]
#[case::held_again_inside_the_wait(fresh().held(&runner()).closed(&runner(), after(1_000)).held(&runner()).closed(&runner(), after(8_000)), 18_000)]
fn label_falls_due_ten_seconds_after_its_last_hold_closes(#[case] counts: Counts, #[case] milliseconds: u64) {
    let at = after(milliseconds);
    let (counts, early) = counts.due(*STARTED + Duration::from_nanos(milliseconds * 1_000_000 - 1));
    let (counts, due) = counts.due(at);
    let want = (BTreeSet::new(), BTreeSet::from([runner()]));
    assert_eq!((early, due), want, "a nanosecond before and at {:?} after the start, counts then {counts:?}", at.duration_since(*STARTED));
}

// --- [REMOVAL]

#[test]
fn removal_of_a_label_runs_once_and_answers_a_hold_made_during_it_at_its_end() {
    let (counts, first) = fresh().held(&runner()).closed(&runner(), after(1_000)).due(after(11_000));
    let counts = counts.held(&runner());
    let waiting = counts.removing(&runner());
    let (counts, during) = counts.closed(&runner(), after(12_000)).due(after(30_000));
    let counts = counts.removed(&runner(), after(31_000));
    let ended = !counts.removing(&runner());
    let (counts, later) = counts.due(after(31_000));
    let once = BTreeSet::from([runner()]);
    assert_eq!((first, waiting, during, ended, later), (once.clone(), true, BTreeSet::new(), true, once), "counts then {counts:?}");
}

// --- [NEXT]

#[rstest]
#[case::never_held(fresh(), Some(after(60_000)))]
#[case::held(fresh().held(&runner()), None)]
#[case::the_earliest_close_of_a_later_label(
    fresh().held(&runner()).held(&tools()).closed(&runner(), after(2_000)).closed(&tools(), after(1_000)),
    Some(after(11_000))
)]
#[case::removing_alone(fresh().held(&runner()).closed(&runner(), after(1_000)).due(after(11_000)).0, None)]
fn serve_next_wakes_when_a_label_falls_due_or_the_process_falls_idle(#[case] counts: Counts, #[case] want: Option<Instant>) {
    assert_eq!(counts.next(), want, "counts {counts:?}, from the start {:?}", want.map(|at| at.duration_since(*STARTED)));
}

// --- [IDLE]

#[rstest]
#[case::never_held(fresh(), 60_000)]
#[case::removed_twice(
    fresh().held(&runner()).closed(&runner(), after(1_000)).due(after(11_000)).0.removed(&runner(), after(11_500)).removed(&runner(), after(30_000)),
    71_500
)]
fn process_is_idle_from_a_minute_after_it_holds_no_label_and_runs_no_removal(#[case] counts: Counts, #[case] milliseconds: u64) {
    let read = [milliseconds * 1_000_000 - 1, milliseconds * 1_000_000, milliseconds * 1_000_000 + 1].map(|nanoseconds| counts.idle(*STARTED + Duration::from_nanos(nanoseconds)));
    assert_eq!(read, [false, true, true], "a nanosecond before, at, and past {:?} after the start, {counts:?}", Duration::from_millis(milliseconds));
}
