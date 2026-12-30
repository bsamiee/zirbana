use core::iter;
use core::num::NonZero;
use core::time::Duration;

use rstest::rstest;
use tokio::time::Instant;
use zirbana::app::process::{Live, Probe};
use zirbana_deployment::machines::supervisor::{LivenessProbe, Probes, Stage, State};
use zirbana_docker::containers::health;

// --- [FIXTURES] ------------------------------------------------------------------------

const PROVEN: State = State { stage: Stage::Serving { failures: 0 }, has_passed: true, restarts: 0 };

fn probes() -> Probes {
    let liveness = LivenessProbe::from(&Live { probe: Probe::Tcp(const { NonZero::new(8080).unwrap() }), .. });
    Probes { liveness, readiness: health::Probe { within: Duration::from_secs(60), .. } }
}

fn hung(first: State, turns: &[(u64, char)]) -> Option<u64> {
    let (probes, opened) = (probes(), Instant::now());
    let mut states = turns.iter().scan(probes.started(first, opened), |state, &(at, answer)| {
        let now = opened + Duration::from_secs(at);
        *state = match answer {
            'n' => probes.started(*state, now),
            answer => state.judged(answer == '+', now),
        };
        Some((at, probes.is_hung(*state)))
    });
    states.find_map(|(at, is_hung)| is_hung.then_some(at))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::failures_in_a_row(&[(0, '+'), (10, '-'), (20, '-'), (30, '-')], Some(30))]
#[case::an_answer_between_failures(&[(0, '+'), (10, '-'), (20, '-'), (30, '+'), (40, '-'), (50, '-')], None)]
#[case::failures_while_it_starts(&[(10, '-'), (20, '-'), (30, '-'), (40, '-'), (59, '-')], None)]
#[case::a_start_that_never_ends(&[(30, '-'), (60, '-'), (70, '-'), (80, '-'), (90, '-')], Some(90))]
#[case::another_start_between_failures(&[(0, '+'), (10, '-'), (20, '-'), (21, 'n'), (30, '-'), (40, '-'), (80, '-')], None)]
#[case::another_start_that_hangs(&[(0, '+'), (10, 'n'), (20, '+'), (30, '-'), (40, '-'), (50, '-')], Some(50))]
fn a_program_hangs_after_failures_in_a_row_once_its_start_is_over(#[case] turns: &[(u64, char)], #[case] want: Option<u64>) {
    assert_eq!(hung(PROVEN, turns), want, "{turns:?}");
}

#[rstest]
#[case::never(&[(0, '+'), (10, '-'), (20, '-'), (30, '-'), (600, '-')], None)]
#[case::once(&[(0, '+'), (10, '+'), (20, '-'), (30, '-'), (40, '-')], Some(40))]
fn a_probe_that_never_passed_restarts_nothing(#[case] turns: &[(u64, char)], #[case] want: Option<u64>) {
    assert_eq!(hung(State { has_passed: false, ..PROVEN }, turns), want, "the first `+` ends the start, {turns:?}");
}

#[test]
fn each_restart_that_does_not_help_waits_longer_for_the_next_until_the_program_passes_again() {
    let (probes, now) = (probes(), Instant::now());
    let patience = |state: State| match state.stage {
        Stage::Starting { until } => (until - now).as_secs(),
        Stage::Serving { .. } => 0,
    };
    let restarted = iter::successors(Some(PROVEN), |state| Some(probes.restarted(*state, now))).skip(1).take(5).collect::<Vec<_>>();
    assert_eq!(restarted.iter().map(|state| patience(*state)).collect::<Vec<_>>(), [60, 120, 240, 300, 300]);
    let passed = restarted.last().map(|state| state.judged(true, now).judged(true, now));
    assert_eq!(passed.map(|state| patience(probes.restarted(state, now))), Some(60));
}

#[test]
fn others_wait_for_a_program_until_it_is_back_or_its_first_restart_did_not_help() {
    let (probes, now) = (probes(), Instant::now());
    let first = probes.restarted(PROVEN, now);
    let waits = [
        ("another start", probes.started(PROVEN, now).is_returning(now)),
        ("first restart", first.is_returning(now)),
        ("its time is over", first.is_returning(now + Duration::from_secs(60))),
        ("it is back", first.judged(true, now).is_returning(now)),
        ("second restart", probes.restarted(first, now).is_returning(now)),
    ];
    assert_eq!(waits.into_iter().filter_map(|(at, waits)| waits.then_some(at)).collect::<Vec<_>>(), ["first restart"]);
}
