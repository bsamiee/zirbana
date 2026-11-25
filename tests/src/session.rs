//! The session process's pure half: the label of a caller from its process id, start time, and process group, and the counts `serve` keeps per label, which say
//! which labels fall due for removal, whether a hold waits on a removal, when `serve` next wakes, and when the process is idle, with no socket and
//! no process table read.
//!
//! Written from `DESIGN.md` section 11 and decisions [242] to [249], [361], [362], [433], and [436] to [439] of its section 16, and
//! `research/phase-05-plan.md` section 03 and section 04.8. The interface these tests call, in `zirbana_planner::session`:
//! - `label(pid: u32, start: u64, group: u32) -> String`: the SHA-256 in lowercase hex of `<pid>:<start>:<pgid>`, each in decimal, `start` the
//!   process's start in whole seconds since the epoch as `sysinfo` reads it, and `group` the process group of `attach` (decisions [246] and [534])
//! - `Counts::new(started: Instant) -> Counts`: the counts of a process that started at an instant and holds no label, deriving `Debug`
//! - `Counts::held(self, label: &str) -> Counts`: a connection holds a label, raising its count at once and ending any wait for its removal
//! - `Counts::closed(self, label: &str, now: Instant) -> Counts`: a connection of a label closes at an instant, lowering its count, and a label
//!   with no count is left as it is, since `serve` calls it only for a connection that sent `hold`
//! - `Counts::due(self, now: Instant) -> (Counts, BTreeSet<String>)`: each label whose count is 0, whose last close was 10 seconds or more before
//!   `now`, and whose removal does not run, each removing from then on, so a label falls due once (decisions [247] and [436])
//! - `Counts::removing(&self, label: &str) -> bool`: whether a removal `due` started for a label runs, so `serve` answers a hold of it only when
//!   that removal ends (decision [437])
//! - `Counts::removed(self, label: &str, now: Instant) -> Counts`: the removal `due` started for a label ended at an instant
//! - `Counts::next(&self) -> Option<Instant>`: the earliest instant a label falls due or the process falls idle, or none while every label is held
//!   or removing (decision [439])
//! - `Counts::idle(&self, now: Instant) -> bool`: whether the process holds no label, runs no removal, and has done so for 60 seconds or more by
//!   `now`, since its start or the last removal that ended (decision [247])
//!
//! Every instant is `std::time::Instant` (decision [438]), and these tests read the clock once, for the start each case counts from.
//!
//! "10 seconds after that label's last connection closes" and "60 seconds after it holds no label" (decision [247]) are read as reached at that
//! instant itself, as Ryuk's ticker fires (`reaper.go:308`, decision [247]).
//!
//! Owed to the driver and to `live-tests`: the lock, the socket, `setsid`, the JSON-RPC method `hold` (the plan's 04.8 row [01]), removal by label
//! with ten tries a second apart (decision [248], the plan's 04.8 rows [03] and [05]), and the first half of trial [03].

use core::time::Duration;
use std::collections::BTreeSet;
use std::sync::LazyLock;
use std::time::Instant;

use rstest::rstest;
use zirbana_planner::session::{Counts, label};

/// The start of every process of these tests.
#[expect(clippy::disallowed_methods, reason = "The planner takes each instant from its caller (decision 438), and these tests run no runtime")]
static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

/// The label of a test runner hashed by decision [246].
const RUNNER: &str = "d6e7e4ce723c596ff700fed073c2f5c3d97030316279b62f2fde2de8eb7ded7c";

/// The label of `up` and `exec` (decisions [361] and [362]), which sorts after `RUNNER`.
const TOOLS: &str = "tools.local";

/// An instant this many milliseconds after the start.
fn after(milliseconds: u64) -> Instant { *STARTED + Duration::from_millis(milliseconds) }

/// Counts whose one label closed 1 s after the start and fell due at 11 s, its removal running.
fn removing() -> Counts { Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)).due(after(11_000)).0 }

// --- [LABEL]

/// Each digest worked by hand: `printf '%s' '<pid>:<start>:<pgid>' | shasum -a 256`, checked by `openssl dgst -sha256`.
#[rstest]
#[case::zero_of_each(0, 0, 0, "e8ca2bd51293d64a258fa06d61809d2630efb827bfde97f6fa9209b51bb32ba7")]
#[case::a_test_runner_in_its_own_group(4242, 1_764_000_000, 4242, "d6e7e4ce723c596ff700fed073c2f5c3d97030316279b62f2fde2de8eb7ded7c")]
// One start, another process id: a second runner started in the same second.
#[case::another_process_started_in_the_same_second(71_692, 1_764_000_000, 4242, "37ce72412d54753578f0a288dd1c77b5bc7885fc50b103d3d5903b4d8471b206")]
// One runner, another group: a run a shell under job control starts joins no other run of that shell (decision [534]).
#[case::another_group_of_one_runner(4242, 1_764_000_000, 4243, "bd9936710ce194fdb0d6d4cc6a99cca7cf97bbbe1674b7995494ff76cff4f644")]
// One process id, another start: a reused id joins no old session (decision [246]).
#[case::a_reused_process_id(4242, 1_764_000_001, 4242, "c2a8d0d03b0eaf4078ea4f93e0e9c5238c47bea7cbf67ea8807f982ede439af5")]
// The largest of each, past `i32::MAX` and `i64::MAX`.
#[case::largest_of_each(u32::MAX, u64::MAX, u32::MAX, "ce705dd18fd286a68e9400ba1eb1c9bcc001021cc8decbf8438c186d15101b54")]
fn caller_label_is_the_sha256_of_its_process_id_start_and_group_in_decimal(#[case] pid: u32, #[case] start: u64, #[case] group: u32, #[case] want: &str) {
    assert_eq!(label(pid, start, group), want, "DESIGN [246] and [534]: `{pid}:{start}:{group}`");
}

// --- [DUE]

#[rstest]
// "10 seconds after that label's last connection closes" (DESIGN [247]): closed at 1 s.
#[case::a_nanosecond_before_ten_seconds(
    Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)),
    *STARTED + Duration::new(10, 999_999_999),
    &[]
)]
#[case::at_ten_seconds(Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)), after(11_000), &[RUNNER])]
#[case::a_minute_on(Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)), after(61_000), &[RUNNER])]
// A count lowered below its holds still holds its label.
#[case::two_holds_one_close(Counts::new(after(0)).held(RUNNER).held(RUNNER).closed(RUNNER, after(1_000)), after(60_000), &[])]
// The last close starts the wait: closes at 1 s and 6 s make the label due at 16 s.
#[case::two_holds_two_closes_before_the_last_wait(
    Counts::new(after(0)).held(RUNNER).held(RUNNER).closed(RUNNER, after(1_000)).closed(RUNNER, after(6_000)),
    after(15_999),
    &[]
)]
#[case::two_holds_two_closes_after_the_last_wait(
    Counts::new(after(0)).held(RUNNER).held(RUNNER).closed(RUNNER, after(1_000)).closed(RUNNER, after(6_000)),
    after(16_000),
    &[RUNNER]
)]
// A close of a label already closed leaves its wait where the last connection's close started it.
#[case::a_close_of_a_closed_label(
    Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)).closed(RUNNER, after(9_000)),
    after(11_000),
    &[RUNNER]
)]
// A runner that restarts a worker between files holds its label again inside the wait, as Ryuk's ticker stops at a connection (DESIGN [247]).
#[case::held_again_inside_the_wait(Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)).held(RUNNER), after(60_000), &[])]
#[case::held_again_then_closed_again(
    Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)).held(RUNNER).closed(RUNNER, after(8_000)),
    after(17_999),
    &[]
)]
#[case::held_again_then_closed_again_past_its_wait(
    Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)).held(RUNNER).closed(RUNNER, after(8_000)),
    after(18_000),
    &[RUNNER]
)]
// Each label counts on its own (DESIGN [361], [362]): one closed at 1 s and one at 2 s are due at 11 s and 12 s.
#[case::two_labels_one_closed(Counts::new(after(0)).held(RUNNER).held(TOOLS).closed(RUNNER, after(1_000)), after(60_000), &[RUNNER])]
#[case::two_labels_closed_one_due(
    Counts::new(after(0)).held(RUNNER).held(TOOLS).closed(TOOLS, after(1_000)).closed(RUNNER, after(2_000)),
    after(11_999),
    &[TOOLS]
)]
#[case::two_labels_closed_both_due(
    Counts::new(after(0)).held(RUNNER).held(TOOLS).closed(RUNNER, after(1_000)).closed(TOOLS, after(2_000)),
    after(12_000),
    &[RUNNER, TOOLS]
)]
// DESIGN [436]: a label falls due once, and stays removing until its removal ends.
#[case::due_once(removing(), after(12_000), &[])]
#[case::removed(removing().removed(RUNNER, after(11_500)), after(60_000), &[])]
#[case::removed_then_held_and_closed_again(
    removing().removed(RUNNER, after(11_500)).held(RUNNER).closed(RUNNER, after(20_000)),
    after(30_000),
    &[RUNNER]
)]
#[case::held_and_closed_again_while_removing(removing().held(RUNNER).closed(RUNNER, after(12_000)), after(30_000), &[])]
#[case::held_and_closed_again_while_removing_then_removed(
    removing().held(RUNNER).closed(RUNNER, after(12_000)).removed(RUNNER, after(31_000)),
    after(31_000),
    &[RUNNER]
)]
// DESIGN [437]: a hold that arrives while its label's removal runs raises its count at once, so the label stays held once the removal ends.
#[case::held_while_removing_then_removed(removing().held(RUNNER).removed(RUNNER, after(11_500)), after(60_000), &[])]
#[case::held_while_removing_removed_then_closed(
    removing().held(RUNNER).removed(RUNNER, after(11_500)).closed(RUNNER, after(20_000)),
    after(30_000),
    &[RUNNER]
)]
#[case::one_label_removing_and_another_due(removing().held(TOOLS).closed(TOOLS, after(2_000)), after(12_000), &[TOOLS])]
// No protocol closes a label it never held (`phase-05-plan.md` 04.8[08]).
#[case::closed_never_held(Counts::new(after(0)).closed(RUNNER, after(1_000)), after(60_000), &[])]
#[case::never_held(Counts::new(after(0)), after(60_000), &[])]
fn labels_due_follow_the_count_of_each_its_last_close_and_its_removal(#[case] counts: Counts, #[case] read: Instant, #[case] want: &[&str]) {
    let (counts, due) = counts.due(read);
    let want = want.iter().map(|label| (*label).to_owned()).collect::<BTreeSet<_>>();
    assert_eq!(due, want, "DESIGN [247], [436]: read {:?} after the start, counts then {counts:?}", read.duration_since(*STARTED));
}

// --- [REMOVING]

#[rstest]
// DESIGN [437]: a hold of a label whose removal runs is answered only when that removal ends.
#[case::its_removal_runs(removing(), RUNNER, true)]
#[case::held_again_while_its_removal_runs(removing().held(RUNNER), RUNNER, true)]
#[case::its_removal_ended(removing().removed(RUNNER, after(11_500)), RUNNER, false)]
#[case::held_again_and_its_removal_ended(removing().held(RUNNER).removed(RUNNER, after(11_500)), RUNNER, false)]
#[case::another_labels_removal_runs(removing(), TOOLS, false)]
#[case::closed_and_not_yet_due(Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)), RUNNER, false)]
#[case::never_held(Counts::new(after(0)), RUNNER, false)]
fn hold_of_a_label_whose_removal_runs_waits_for_its_end(#[case] counts: Counts, #[case] label: &str, #[case] want: bool) {
    assert_eq!(counts.removing(label), want, "DESIGN [437]: label {label}, counts {counts:?}");
}

// --- [NEXT]

#[rstest]
// DESIGN [439], with the minute of a process that never held a label from its start (DESIGN [247]).
#[case::never_held(Counts::new(after(0)), Some(after(60_000)))]
#[case::closed_never_held(Counts::new(after(0)).closed(RUNNER, after(1_000)), Some(after(60_000)))]
#[case::held(Counts::new(after(0)).held(RUNNER), None)]
#[case::closed(Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)), Some(after(11_000)))]
// The earlier close of two, whichever label it is: the second label here, and the first in the case after.
#[case::the_earlier_of_two_closes(
    Counts::new(after(0)).held(RUNNER).held(TOOLS).closed(TOOLS, after(1_000)).closed(RUNNER, after(2_000)),
    Some(after(11_000))
)]
#[case::the_earlier_of_two_closes_the_first_label(
    Counts::new(after(0)).held(RUNNER).held(TOOLS).closed(RUNNER, after(1_000)).closed(TOOLS, after(2_000)),
    Some(after(11_000))
)]
#[case::one_held_one_closed(Counts::new(after(0)).held(RUNNER).held(TOOLS).closed(TOOLS, after(3_000)), Some(after(13_000)))]
#[case::removing_alone(removing(), None)]
#[case::held_and_closed_again_while_removing(removing().held(RUNNER).closed(RUNNER, after(12_000)), None)]
#[case::removing_and_another_closed(removing().held(TOOLS).closed(TOOLS, after(4_000)), Some(after(14_000)))]
#[case::removed(removing().removed(RUNNER, after(11_500)), Some(after(71_500)))]
#[case::held_and_closed_again_while_removing_then_removed(
    removing().held(RUNNER).closed(RUNNER, after(12_000)).removed(RUNNER, after(15_000)),
    Some(after(22_000))
)]
fn serve_next_wakes_when_a_label_falls_due_or_the_process_falls_idle(#[case] counts: Counts, #[case] want: Option<Instant>) {
    assert_eq!(counts.next(), want, "DESIGN [439]: counts {counts:?}, from the start {:?}", want.map(|at| at.duration_since(*STARTED)));
}

// --- [IDLE]

#[rstest]
// "exits 60 seconds after it holds no label and runs no removal, counted from its start where it never held one" (DESIGN [247]).
#[case::never_held_a_nanosecond_before_a_minute(Counts::new(after(0)), *STARTED + Duration::new(59, 999_999_999), false)]
#[case::never_held_at_a_minute(Counts::new(after(0)), after(60_000), true)]
#[case::never_held_past_a_minute(Counts::new(after(0)), after(3_600_000), true)]
#[case::closed_never_held_at_a_minute(Counts::new(after(0)).closed(RUNNER, after(1_000)), after(60_000), true)]
#[case::removed_never_held(Counts::new(after(0)).removed(RUNNER, after(10_000)), after(60_000), true)]
#[case::holding_a_label(Counts::new(after(0)).held(RUNNER), after(3_600_000), false)]
// A label closed and not yet removed is a removal the process still runs.
#[case::waiting_on_a_removal(Counts::new(after(0)).held(RUNNER).closed(RUNNER, after(1_000)), after(3_600_000), false)]
#[case::its_removal_running(removing(), after(3_600_000), false)]
#[case::held_while_its_removal_runs(removing().held(RUNNER).removed(RUNNER, after(11_500)), after(3_600_000), false)]
// The minute runs from the end of the last removal: 11.5 s, so 71.5 s.
#[case::removed_before_a_minute_since(removing().removed(RUNNER, after(11_500)), after(71_499), false)]
#[case::removed_a_minute_since(removing().removed(RUNNER, after(11_500)), after(71_500), true)]
#[case::removed_past_a_minute_since(removing().removed(RUNNER, after(11_500)), after(3_600_000), true)]
#[case::removed_twice(removing().removed(RUNNER, after(11_500)).removed(RUNNER, after(30_000)), after(71_500), true)]
#[case::two_removals_before_a_minute_since_the_last(
    removing().held(TOOLS).closed(TOOLS, after(5_000)).due(after(15_000)).0.removed(RUNNER, after(11_500)).removed(TOOLS, after(20_000)),
    after(79_999),
    false
)]
#[case::two_removals_a_minute_since_the_last(
    removing().held(TOOLS).closed(TOOLS, after(5_000)).due(after(15_000)).0.removed(RUNNER, after(11_500)).removed(TOOLS, after(20_000)),
    after(80_000),
    true
)]
#[case::one_label_removed_and_another_held(removing().held(TOOLS).removed(RUNNER, after(11_500)), after(3_600_000), false)]
#[case::one_label_removed_and_another_waiting(
    removing().held(TOOLS).closed(TOOLS, after(2_000)).removed(RUNNER, after(11_500)),
    after(3_600_000),
    false
)]
fn process_is_idle_a_minute_after_it_holds_no_label_and_runs_no_removal(#[case] counts: Counts, #[case] read: Instant, #[case] want: bool) {
    assert_eq!(counts.idle(read), want, "DESIGN [247]: read {:?} after the start, counts {counts:?}", read.duration_since(*STARTED));
}
