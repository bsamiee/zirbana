use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use rstest::rstest;
use tokio::time::Instant;
use zirbana::literal;
use zirbana::reference::{Address, Id, Kind};
use zirbana_deployment::controller::Duty::{self, Drift, Grants, Repair, Restores, Rollouts, Runs};
use zirbana_deployment::controller::duties::Schedule;
use zirbana_deployment::controller::duties::Turn::{self, Complete, Waiting};
use zirbana_deployment::controller::update::Standing::{self, Former, Refused, Updated};
use zirbana_deployment::controller::update::{Member, is_next};
use zirbana_deployment::controller::{Status, WaitingApp};
use zirbana_deployment::state::release::RefusedStart;
use zirbana_deployment::{Absence, MissingImport};

// --- [FIXTURES] ------------------------------------------------------------------------

const LEASE: Duration = Duration::from_mins(1);

fn at(second: u32) -> Timestamp { Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second.into()) }

fn failed() -> Turn { Turn::Failed("the store does not answer".to_owned()) }

fn schedule(start: Instant, turns: &[(u32, Duty, Turn)]) -> Schedule {
    turns.iter().fold(Schedule::new(LEASE, start), |schedule, (second, duty, turn)| schedule.after(*duty, turn.clone(), start + Duration::from_secs((*second).into()), at(*second)))
}

const fn member(leads: bool, is_active: bool, standing: Standing) -> Member { Member { leads, is_active, standing } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::the_queue_of_a_new_leader(&[], (0, Runs))]
#[case::the_others_behind_it(&[(0, Runs, Complete)], (0, Restores))]
#[case::the_queue_again_before_a_review(&[(0, Runs, Complete), (1, Restores, Complete), (2, Rollouts, Complete), (3, Grants, Complete), (4, Drift, Complete), (5, Repair, Complete)], (10, Runs))]
#[case::a_review_once_after_a_deployment_of_five_minutes(
    &[(2, Repair, Complete), (300, Runs, Complete), (301, Restores, Complete), (302, Rollouts, Complete), (303, Grants, Complete), (304, Drift, Complete)],
    (62, Repair)
)]
#[case::the_next_review_a_lease_after_the_late_one(
    &[(302, Drift, Complete), (303, Repair, Complete), (355, Runs, Complete), (356, Restores, Complete), (357, Rollouts, Complete), (358, Grants, Complete)],
    (362, Drift)
)]
#[case::a_failed_review_after_a_sixth_of_a_lease(
    &[(302, Drift, Complete), (303, Repair, failed()), (355, Runs, Complete), (356, Restores, Complete), (357, Rollouts, Complete), (358, Grants, Complete)],
    (313, Repair)
)]
fn the_duty_that_is_due_longest_goes_first(#[case] turns: &[(u32, Duty, Turn)], #[case] (second, duty): (u32, Duty)) {
    let (start, lane) = (Instant::now(), Duty::lanes().find(|lane| lane.contains(&Repair)).unwrap_or_default());
    assert_eq!(schedule(start, turns).next(lane), Some((start + Duration::from_secs(second.into()), duty)));
}

#[rstest]
#[case::a_failure_of_a_moment(&[(0, failed()), (59, failed())], 59, None)]
#[case::a_failure_that_lasts(&[(0, failed()), (59, failed())], 60, Some(0))]
#[case::a_repair_that_waits_since_it_failed(&[(0, failed()), (30, Waiting)], 60, Some(0))]
#[case::a_success_between_two_failures(&[(0, failed()), (30, Complete), (59, failed())], 60, None)]
#[case::a_wait_alone(&[(0, Waiting)], 600, None)]
fn a_duty_that_fails_for_a_lease_is_overdue(#[case] turns: &[(u32, Turn)], #[case] now: u32, #[case] since: Option<u32>) {
    let turns = turns.iter().map(|(second, turn)| (*second, Repair, turn.clone())).collect_vec();
    let overdue = schedule(Instant::now(), &turns).overdue(at(now));
    assert_eq!(overdue.into_iter().map(|(duty, failure)| (duty, failure.since)).collect_vec(), since.map(|second| (Repair, at(second))).into_iter().collect_vec());
}

#[rstest]
#[case::the_first_standby(&[("a", member(false, true, Former)), ("b", member(true, true, Former)), ("c", member(false, true, Former))], &["a"])]
#[case::the_second_standby_after_it(&[("a", member(false, true, Updated)), ("b", member(true, true, Former)), ("c", member(false, true, Former))], &["c"])]
#[case::the_leader_last(&[("a", member(false, true, Updated)), ("b", member(true, true, Former)), ("c", member(false, true, Updated))], &["b"])]
#[case::nobody_after_a_refusal(&[("a", member(false, true, Refused)), ("b", member(true, true, Former)), ("c", member(false, true, Former))], &[])]
#[case::nobody_after_a_refusal_on_a_machine_that_is_off(&[("a", member(false, false, Refused)), ("b", member(true, true, Former))], &[])]
#[case::the_leader_past_a_machine_that_is_off(&[("a", member(false, false, Former)), ("b", member(true, true, Former))], &["b"])]
fn controllers_update_one_after_another(#[case] members: &[(&str, Member)], #[case] next: &[&str]) -> Result<(), Box<dyn Error>> {
    let members = members.iter().map(|(name, member)| Ok((format!("machine:{name}").parse::<Id<{ Kind::Machine }>>()?, *member))).collect::<Result<BTreeMap<_, _>, Box<dyn Error>>>()?;
    let waiting = members.iter().filter(|(_, member)| member.is_active && member.standing == Former);
    let due = waiting.filter(|(own, _)| is_next(own, &members)).map(|(own, _)| own.name().as_ref()).collect_vec();
    assert_eq!(due, next);
    Ok(())
}

#[rstest]
#[case::the_grant_was_withdrawn(Some(Absence::Withdrawn), None, false, &["  app:shop waits for an import since 1970-01-01T00:00:00Z", "    `studio/production` withdrew `app:api/database:db`"])]
#[case::its_import_came(None, None, false, &["  app:shop waited for an import since 1970-01-01T00:00:00Z and has it now. The next repair starts it"])]
#[case::a_process_did_not_start(None, Some("app:shop/process:serve"), false,
    &["  app:shop waited for an import since 1970-01-01T00:00:00Z, and its start was refused at 1970-01-01T00:01:00Z. The next `zirbana apply production` tries it again",
    "    app:shop/process:serve: it exited with 1"])]
#[case::a_release_task_failed(None, Some("app:shop/process:migrate"), true,
    &["  app:shop waited for an import since 1970-01-01T00:00:00Z, and its start was refused at 1970-01-01T00:01:00Z", "    app:shop/process:migrate: it exited with 1",
    "    `zirbana repeat app:shop/process:migrate production --apply` runs app:shop/process:migrate again and releases the app"])]
fn the_status_names_an_app_that_waited_for_an_import(#[case] reason: Option<Absence>, #[case] process: Option<&str>, #[case] is_task: bool, #[case] lines: &[&str]) -> Result<(), Box<dyn Error>> {
    let contract = "studio/production/app:api/database:db@0198c0de-6f1a-5c3e-9b2d-5a4f3e2d1c0b".parse()?;
    let process = process.map(str::parse::<Address>).transpose()?;
    let app = WaitingApp {
        since: at(0),
        missing: reason.map(|reason| MissingImport { contract, reason }).into_iter().collect(),
        refused: process.clone().map(|process| RefusedStart { at: at(60), reasons: BTreeMap::from([(process, "it exited with 1".to_owned())]) }),
        failed_tasks: process.into_iter().filter(|_| is_task).collect::<BTreeSet<_>>(),
    };
    let status = Status {
        environment: literal!(Name, "production"),
        leader: None,
        machines: BTreeMap::new(),
        silent: BTreeMap::new(),
        unmet: BTreeMap::new(),
        waiting: BTreeMap::from([("app:shop".parse()?, app)]),
        unread: None,
    };
    assert_eq!(status.to_string(), format!("Controllers of production\n{}\n", lines.join("\n")));
    Ok(())
}
