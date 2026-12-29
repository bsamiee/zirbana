use core::time::Duration;

use jiff::{SignedDuration, Timestamp};
use zirbana_monitoring::alerts::AlertState;
use zirbana_monitoring::captures::{Capture, CaptureSchedule};

use crate::Failure;

// --- [FIXTURES] ------------------------------------------------------------------------

const MINUTE: Duration = Duration::from_mins(1);

fn at(second: i64) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second) }

fn capture(started: i64, completed: i64) -> Capture { Capture { started: at(started), completed: at(completed) } }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_fresh_capture_preserves_a_skipped_run_across_an_incomplete_listing() -> Result<(), Failure> {
    let schedule = CaptureSchedule::new(at(17), MINUTE, MINUTE, 2 * MINUTE)?;
    let captures = [capture(137, 138), capture(18, 31)];
    let first = schedule.review(None, Some([capture(18, 31)]), at(40));
    let unread = schedule.review(Some(first), None::<[Capture; 0]>, at(140));
    let gap = schedule.review(Some(unread), Some(captures), at(141));
    let recovered = schedule.review(Some(gap), Some(captures), at(142));
    let later = schedule.review(Some(recovered), Some([capture(197, 202), capture(137, 138)]), at(203));
    assert_eq!([unread, gap, recovered, later].map(|review| (review.state, review.missed)), [
        (AlertState::Undetermined, None),
        (AlertState::Firing, Some(at(77))),
        (AlertState::Clear, Some(at(77))),
        (AlertState::Clear, None)
    ]);
    Ok(())
}

#[test]
fn only_a_due_run_inside_retention_can_be_missed() -> Result<(), Failure> {
    let schedule = |every| CaptureSchedule::new(at(0), every, Duration::from_secs(20), MINUTE);
    let recent = Some([capture(120, 125)]);
    let first = schedule(MINUTE)?.review(None, Some([capture(0, 5)]), at(5));
    let pruned = schedule(MINUTE)?.review(Some(first), recent, at(199));
    let late = schedule(MINUTE)?.review(Some(pruned), recent, at(200));
    let changed = schedule(2 * MINUTE)?.review(Some(pruned), recent, at(200));
    assert_eq!((pruned.state, late.missed, changed.missed), (AlertState::Clear, Some(at(180)), None));
    Ok(())
}
