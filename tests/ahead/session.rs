//! The session process's pure half: the label of a caller from its process id and start time, and the counts `serve` keeps per label, which say
//! which labels are due for removal and when the process is idle, with no socket, no clock, and no process table read.
//!
//! Written ahead of its code from `DESIGN.md` section 11 and decisions [242] to [249], [361], [362], and [433] of its section 16, and
//! `research/phase-05-plan.md` section 03 row [08] and section 04.8. The interface these tests call, in `zirbana_planner::session`:
//! - `label(pid: u32, start: u64) -> String`: the SHA-256 in lowercase hex of `<pid>:<start>`, each in decimal, `start` the process's start in
//!   whole seconds since the epoch as `sysinfo` reads it (decision [246], the plan's 04.8 row [02])
//! - `Counts::new(started: Timestamp) -> Counts`: the counts of a process that started at an instant and holds no label, deriving `Debug`
//! - `Counts::held(self, label: &str) -> Counts`: a connection holds a label, raising its count and ending any wait for its removal
//! - `Counts::closed(self, label: &str, now: Timestamp) -> Counts`: a connection of a label closes at an instant, lowering its count, and a label
//!   with no count is left as it is, since `serve` calls it only for a connection that sent `hold`
//! - `Counts::removed(self, label: &str, now: Timestamp) -> Counts`: the removal of a label's objects ended at an instant, which ends its wait
//! - `Counts::due(&self, now: Timestamp) -> BTreeSet<String>`: each label whose count is 0, whose last close was 10 seconds or more before `now`,
//!   and whose removal has not ended since (decision [247])
//! - `Counts::idle(&self, now: Timestamp) -> bool`: whether the process holds no label, waits on no removal, and has done so for 60 seconds or
//!   more by `now`, since its start or the last removal that ended (decision [247])
//!
//! "10 seconds after that label's last connection closes" and "60 seconds after it holds no label" (decision [247]) are read as reached at that
//! instant itself, so a label is due and a process idle exactly 10 and 60 seconds on, as Ryuk's ticker fires, and the 60 seconds of a process that
//! never held a label run from its start, as Ryuk's do (`reaper.go:308`, decision [247]).
//!
//! Owed to the driver and to `live-tests`: the lock, the socket, `setsid`, the JSON-RPC method `hold` (the plan's 04.8 row [01]), removal by label
//! with ten tries a second apart (decision [248], the plan's 04.8 rows [03] and [05]), and the first half of trial [03].

use std::collections::BTreeSet;

use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use zirbana_planner::session::{Counts, label};

/// 2026-11-24T12:00:00Z, the start of every process of these tests, as seconds since the epoch.
const STARTED: Timestamp = Timestamp::constant(1_795_521_600, 0);

/// The label of a test runner hashed by decision [246].
const RUNNER: &str = "8368f8b86037745d32d78f86ec1cc98e008cbf6f03f2e6dcac3e8ce20df3b01c";

/// An instant this many milliseconds after `STARTED`.
fn after(milliseconds: i64) -> Timestamp { STARTED.saturating_add(SignedDuration::from_millis(milliseconds)) }

/// A set of labels.
fn labels(items: &[&str]) -> BTreeSet<String> { items.iter().map(|item| (*item).to_owned()).collect() }

// --- [LABEL]

/// Each digest worked by hand: `printf '%s' '<pid>:<start>' | shasum -a 256`, checked by `openssl dgst -sha256`.
#[rstest]
#[case::first_process_at_the_epoch(1, 0, "a6685f3b62d57bfc4935263140bae87fcd48088975c238c1c8455fa2c716659d")]
#[case::a_test_runner(4242, 1_764_000_000, "8368f8b86037745d32d78f86ec1cc98e008cbf6f03f2e6dcac3e8ce20df3b01c")]
// One start, another process id: a second runner started in the same second.
#[case::another_process_started_in_the_same_second(71_692, 1_764_000_000, "0e25fbdefd3ff7eb2a88618976c2a29849ddc619b8067367a1f59ce699812d70")]
// One process id, another start: a reused id joins no old session (decision [246]).
#[case::a_reused_process_id(4242, 1_764_000_001, "4b08e095af3e42c1e4d8ca75d7cfe5bd101264a04ca4cb69387b57751e0df297")]
// The largest of each, past `i32::MAX` and `i64::MAX`.
#[case::largest_process_id_and_start(u32::MAX, u64::MAX, "385f36b04d3564428227646541f3416e18ca278414128cfb602432f274a86cea")]
fn caller_label_is_the_sha256_of_its_process_id_and_start_in_decimal(#[case] pid: u32, #[case] start: u64, #[case] want: &str) {
    assert_eq!(label(pid, start), want, "DESIGN [246], the plan's 04.8[02]: `{pid}:{start}`");
}

// --- [REMOVAL]

#[rstest]
// "10 seconds after that label's last connection closes" (DESIGN [247]).
#[case::a_millisecond_before_ten_seconds(9_999, &[])]
#[case::at_ten_seconds(10_000, &[RUNNER])]
#[case::a_minute_on(60_000, &[RUNNER])]
fn label_whose_last_connection_closed_is_due_ten_seconds_on(#[case] since_close: i64, #[case] want: &[&str]) {
    let counts = Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000));
    assert_eq!(counts.due(after(1_000 + since_close)), labels(want), "DESIGN [247]: closed 1 s after the start, read {since_close} ms on");
}

#[rstest]
// A count of two lowered once still holds its label.
#[case::two_holds_one_close(Counts::new(STARTED).held(RUNNER).held(RUNNER).closed(RUNNER, after(1_000)), 60_000, &[])]
// The last close starts the wait: closes at 1 s and 6 s make the label due at 16 s.
#[case::two_holds_two_closes_before_the_last_wait(Counts::new(STARTED).held(RUNNER).held(RUNNER).closed(RUNNER, after(1_000)).closed(RUNNER, after(6_000)), 15_999, &[])]
#[case::two_holds_two_closes_after_the_last_wait(Counts::new(STARTED).held(RUNNER).held(RUNNER).closed(RUNNER, after(1_000)).closed(RUNNER, after(6_000)), 16_000, &[RUNNER])]
// A runner that restarts a worker between files holds its label again inside the wait, or after it fell due, since `held` reads no instant and
// ends the wait as Ryuk's ticker stops at a connection (decision [247]).
#[case::held_again_inside_the_wait(Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)).held(RUNNER), 60_000, &[])]
#[case::held_again_then_closed_again(Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)).held(RUNNER).closed(RUNNER, after(8_000)), 17_999, &[])]
#[case::held_again_then_closed_again_past_its_wait(Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)).held(RUNNER).closed(RUNNER, after(8_000)), 18_000, &[RUNNER])]
// Each label counts on its own: `tools.local`, the label of `up` and `exec` (decisions [361], [362]), stays held.
#[case::two_labels_one_closed(Counts::new(STARTED).held(RUNNER).held("tools.local").closed(RUNNER, after(1_000)), 60_000, &[RUNNER])]
#[case::two_labels_both_closed(Counts::new(STARTED).held(RUNNER).held("tools.local").closed(RUNNER, after(1_000)).closed("tools.local", after(2_000)), 12_000, &[RUNNER, "tools.local"])]
// A removal that ended leaves no label due.
#[case::removed(Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)).removed(RUNNER, after(11_500)), 60_000, &[])]
// A removal that ends while the label is held again leaves it not due, its count above zero, and its next last close starts a wait.
#[case::removed_while_held_again(Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)).held(RUNNER).removed(RUNNER, after(11_500)), 60_000, &[])]
#[case::closed_after_a_removal_while_held(
    Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)).held(RUNNER).removed(RUNNER, after(11_500)).closed(RUNNER, after(20_000)),
    30_000,
    &[RUNNER]
)]
#[case::never_held(Counts::new(STARTED), 60_000, &[])]
fn labels_due_follow_the_count_of_each_and_its_last_close(#[case] counts: Counts, #[case] read: i64, #[case] want: &[&str]) {
    assert_eq!(counts.due(after(read)), labels(want), "DESIGN [247], [361], [362]: read {read} ms after the start, counts {counts:?}");
}

// --- [IDLE]

#[rstest]
// "exits 60 seconds after it holds no label and runs no removal" (DESIGN [247]).
// The minute of a process that never held a label runs from its start, as Ryuk's does.
#[case::never_held_before_a_minute(Counts::new(STARTED), 59_999, false)]
#[case::never_held_at_a_minute(Counts::new(STARTED), 60_000, true)]
#[case::holding_a_label(Counts::new(STARTED).held(RUNNER), 3_600_000, false)]
// A label closed and not yet removed is a removal the process still runs.
#[case::waiting_on_a_removal(Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)), 3_600_000, false)]
#[case::removed_while_held_again(Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)).held(RUNNER).removed(RUNNER, after(11_500)), 3_600_000, false)]
// The minute runs from the end of the last removal: 11.5 s, so 71.5 s.
#[case::removed_before_a_minute_since(Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)).removed(RUNNER, after(11_500)), 71_499, false)]
#[case::removed_a_minute_since(Counts::new(STARTED).held(RUNNER).closed(RUNNER, after(1_000)).removed(RUNNER, after(11_500)), 71_500, true)]
#[case::one_label_removed_and_another_held(
    Counts::new(STARTED).held(RUNNER).held("tools.local").closed(RUNNER, after(1_000)).removed(RUNNER, after(11_500)),
    3_600_000,
    false
)]
fn process_is_idle_a_minute_after_it_holds_no_label_and_runs_no_removal(#[case] counts: Counts, #[case] read: i64, #[case] want: bool) {
    assert_eq!(counts.idle(after(read)), want, "DESIGN [247]: read {read} ms after the start, counts {counts:?}");
}

// --- [NO_HOLD]

#[rstest]
#[case::before_a_minute(59_999)]
#[case::a_minute_after_the_close(61_000)]
fn close_of_a_label_never_held_changes_nothing(#[case] read: i64) {
    let (closed, fresh) = (Counts::new(STARTED).closed(RUNNER, after(1_000)), Counts::new(STARTED));
    // No protocol closes a label it never held, so the counts read as those of a process that held nothing (`phase-05-plan.md` 04.8[08]).
    assert_eq!((closed.due(after(read)), closed.idle(after(read))), (fresh.due(after(read)), fresh.idle(after(read))), "read {read} ms after the start");
}
