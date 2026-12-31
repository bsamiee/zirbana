use core::time::Duration;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use tokio::time::Instant;
use zirbana::errors::InvalidValue;
use zirbana::reference::{Id, Kind};
use zirbana_deployment::controller::Duty::{self, Drift, Grants, Repair, Restores, Rollouts, Runs};
use zirbana_deployment::controller::duties::Schedule;
use zirbana_deployment::controller::duties::Turn::{self, Complete, Waiting};
use zirbana_deployment::controller::update::Standing::{self, Former, Refused, Updated};
use zirbana_deployment::controller::update::{Member, is_next};

// --- [FIXTURES] ------------------------------------------------------------------------

fn at(second: u32) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second.into()) }

fn failed() -> Turn { Turn::Failed("the store does not answer".to_owned()) }

fn schedule<'turn>(start: Instant, turns: impl IntoIterator<Item = &'turn (u32, Duty, Turn)>) -> Schedule {
    let schedule = Schedule::new(Duration::from_mins(1), start);
    turns.into_iter().fold(schedule, |schedule, (second, duty, turn)| schedule.after(*duty, turn.clone(), start + Duration::from_secs((*second).into()), at(*second)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_queue_of_a_new_leader(0, &[], &[], (0, Runs))]
#[case::the_others_behind_it(0, &[Runs], &[], (0, Restores))]
#[case::the_queue_again_before_a_review(0, &[Runs, Restores, Rollouts, Grants, Drift, Repair], &[], (10, Runs))]
#[case::a_review_once_after_a_deployment_of_five_minutes(300, &[Runs, Restores, Rollouts, Grants, Drift], &[(2, Repair, Complete)], (62, Repair))]
#[case::the_next_review_a_lease_after_the_late_one(355, &[Runs, Restores, Rollouts, Grants], &[(302, Drift, Complete), (303, Repair, Complete)], (362, Drift))]
#[case::a_failed_review_after_a_sixth_of_a_lease(355, &[Runs, Restores, Rollouts, Grants], &[(302, Drift, Complete), (303, Repair, failed())], (313, Repair))]
fn the_duty_that_is_due_longest_goes_first(#[case] from: u32, #[case] round: &[Duty], #[case] earlier: &[(u32, Duty, Turn)], #[case] (second, duty): (u32, Duty)) {
    let round = round.iter().zip(from..).map(|(duty, second)| (second, *duty, Complete)).collect_vec();
    let (start, lane) = (Instant::now(), Duty::lanes().find(|lane| lane.contains(&Repair)).unwrap_or_default());
    assert_eq!(schedule(start, earlier.iter().chain(&round)).next(lane), Some((start + Duration::from_secs(second.into()), duty)));
}

#[rstest]
#[case::a_failure_of_a_moment(&[(0, Repair, failed()), (59, Repair, failed())], 59, None)]
#[case::a_failure_that_lasts(&[(0, Repair, failed()), (59, Repair, failed())], 60, Some(0))]
#[case::a_repair_that_waits_since_it_failed(&[(0, Repair, failed()), (30, Repair, Waiting)], 60, Some(0))]
#[case::a_success_between_two_failures(&[(0, Repair, failed()), (30, Repair, Complete), (59, Repair, failed())], 60, None)]
#[case::a_wait_alone(&[(0, Repair, Waiting)], 600, None)]
fn a_duty_that_fails_for_a_lease_is_overdue(#[case] turns: &[(u32, Duty, Turn)], #[case] now: u32, #[case] since: Option<u32>) {
    let overdue = schedule(Instant::now(), turns).overdue(at(now));
    assert_eq!(overdue.into_iter().map(|(duty, failure)| (duty, failure.since)).collect_vec(), since.map(|second| (Repair, at(second))).into_iter().collect_vec());
}

#[rstest]
#[case::the_first_standby([("a", Former), ("b", Former), ("c", Former)], &["a", "b", "c"], &["a"])]
#[case::the_second_standby_after_it([("a", Updated), ("b", Former), ("c", Former)], &["a", "b", "c"], &["c"])]
#[case::the_leader_last([("a", Updated), ("b", Former), ("c", Updated)], &["a", "b", "c"], &["b"])]
#[case::nobody_after_a_refusal([("a", Refused), ("b", Former), ("c", Former)], &["a", "b", "c"], &[])]
#[case::nobody_after_a_refusal_on_a_machine_that_is_off([("a", Refused), ("b", Former), ("c", Former)], &["b", "c"], &[])]
#[case::the_leader_past_a_machine_that_is_off([("a", Former), ("b", Former), ("c", Updated)], &["b", "c"], &["b"])]
fn controllers_update_one_after_another_and_the_leader_last(#[case] standings: [(&str, Standing); 3], #[case] active: &[&str], #[case] next: &[&str]) -> Result<(), InvalidValue> {
    let members = standings.into_iter().map(|(name, standing)| {
        let member = Member { leads: name == "b", is_active: active.contains(&name), standing };
        Ok((Id::<{ Kind::Machine }>::parse_name(name)?, member))
    });
    let members = members.collect::<Result<BTreeMap<_, _>, InvalidValue>>()?;
    let waiting = members.iter().filter(|(_, member)| member.is_active && member.standing == Former);
    assert_eq!(waiting.filter(|(own, _)| is_next(own, &members)).map(|(own, _)| own.name().as_ref()).collect_vec(), next);
    Ok(())
}
