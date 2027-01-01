use core::time::Duration;
use std::collections::BTreeMap;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use tokio::time::Instant;
use zirbana::errors::InvalidValue;
use zirbana::reference::{Id, Kind};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::controller::Duty::{self, Drift, Grants, Repair, Restores, Rollouts, Runs};
use zirbana_deployment::controller::Role::{Leader, Offline, Standby};
use zirbana_deployment::controller::duties::Schedule;
use zirbana_deployment::controller::installation::Request::{self, Fulfilled, Refused};
use zirbana_deployment::controller::installation::next;
use zirbana_provisioning::errors::Pending;

// --- [FIXTURES] ------------------------------------------------------------------------

fn at(second: u32) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second.into()) }
fn failed() -> Result<(), DeploymentError> { Err(DeploymentError::refused("store", "does not answer")) }
fn waiting() -> Result<(), DeploymentError> { Err(Pending::Stopped.into()) }
fn open() -> Request { Request::Open { version: "2.0.0".to_owned() } }

fn schedule<'turn>(start: Instant, turns: impl IntoIterator<Item = &'turn (u32, Duty, Result<(), DeploymentError>)>) -> Schedule {
    let schedule = Schedule::new(Duration::from_mins(1), start);
    turns.into_iter().fold(schedule, |schedule, (second, duty, turn)| schedule.begin(*duty).after(*duty, turn.clone(), start + Duration::from_secs((*second).into()), at(*second)))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_queue_of_a_new_leader(0, &[], &[], (0, Runs))]
#[case::the_others_behind_it(0, &[Runs], &[], (0, Restores))]
#[case::the_queue_again_before_a_review(0, &[Runs, Restores, Rollouts, Grants, Drift, Repair], &[], (10, Runs))]
#[case::a_review_once_after_a_deployment_of_five_minutes(300, &[Runs, Restores, Rollouts, Grants, Drift], &[(2, Repair, Ok(()))], (62, Repair))]
#[case::the_next_review_a_lease_after_the_late_one(355, &[Runs, Restores, Rollouts, Grants], &[(302, Drift, Ok(())), (303, Repair, Ok(()))], (362, Drift))]
#[case::a_failed_review_after_a_sixth_of_a_lease(355, &[Runs, Restores, Rollouts, Grants], &[(302, Drift, Ok(())), (303, Repair, failed())], (313, Repair))]
fn the_duty_that_is_due_longest_goes_first(#[case] from: u32, #[case] round: &[Duty], #[case] earlier: &[(u32, Duty, Result<(), DeploymentError>)], #[case] (second, duty): (u32, Duty)) {
    let round = round.iter().zip(from..).map(|(duty, second)| (second, *duty, Ok(()))).collect_vec();
    let start = Instant::now();
    let schedule = schedule(start, earlier.iter().chain(&round));
    let due = |second: u64| schedule.due(start + Duration::from_secs(second)).into_iter().find(|(lane, _)| *lane == Runs).map(|(_, duty)| duty);
    assert_eq!([u64::from(second).checked_sub(1).and_then(due), due(second.into())], [None, Some(duty)], "a second before, and then");
}

#[rstest]
#[case::a_failure_of_a_moment(&[(0, Repair, failed()), (59, Repair, failed())], 59, None)]
#[case::a_failure_that_lasts(&[(0, Repair, failed()), (59, Repair, failed())], 60, Some(0))]
#[case::a_repair_that_waits_since_it_failed(&[(0, Repair, failed()), (30, Repair, waiting())], 60, Some(0))]
#[case::a_success_between_two_failures(&[(0, Repair, failed()), (30, Repair, Ok(())), (59, Repair, failed())], 60, None)]
#[case::a_wait_alone(&[(0, Repair, waiting())], 600, None)]
fn a_duty_that_fails_for_a_lease_is_overdue(#[case] turns: &[(u32, Duty, Result<(), DeploymentError>)], #[case] now: u32, #[case] since: Option<u32>) {
    let overdue = schedule(Instant::now(), turns).overdue(at(now)).failures;
    assert_eq!(overdue.into_iter().map(|(duty, failure)| (duty, failure.since)).collect_vec(), since.map(|second| (Repair, at(second))).into_iter().collect_vec());
}

#[rstest]
#[case::the_first_standby([("a", open()), ("b", open()), ("c", open())], &["a", "b", "c"], Some("a"))]
#[case::the_second_standby_after_it([("a", Fulfilled), ("b", open()), ("c", open())], &["a", "b", "c"], Some("c"))]
#[case::the_leader_last([("a", Fulfilled), ("b", open()), ("c", Fulfilled)], &["a", "b", "c"], Some("b"))]
#[case::nobody_after_a_refusal([("a", Refused), ("b", open()), ("c", open())], &["a", "b", "c"], None)]
#[case::nobody_after_a_refusal_on_a_machine_that_is_off([("a", Refused), ("b", open()), ("c", open())], &["b", "c"], None)]
#[case::the_leader_past_a_machine_that_is_off([("a", open()), ("b", open()), ("c", Fulfilled)], &["b", "c"], Some("b"))]
fn controllers_update_one_after_another_and_the_leader_last(#[case] requests: [(&str, Request); 3], #[case] active: &[&str], #[case] want: Option<&str>) -> Result<(), InvalidValue> {
    let members = requests.into_iter().map(|(name, request)| {
        let role = match name {
            absent if !active.contains(&absent) => Offline,
            "b" => Leader,
            _ => Standby,
        };
        Ok((Id::<{ Kind::Machine }>::parse_name(name)?, (role, request)))
    });
    let members = members.collect::<Result<BTreeMap<_, _>, InvalidValue>>()?;
    assert_eq!(next(&members).map(|machine| machine.name().as_ref()), want);
    Ok(())
}
