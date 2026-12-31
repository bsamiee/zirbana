use core::error::Error;
use core::time::Duration;
use core::{iter, slice};

use jiff::Timestamp;
use nonempty_collections::nev;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy as _, TestCaseError, any, prop_assert};
use proptest::{prop_oneof, property_test, sample};
use rstest::rstest;
use zirbana_monitoring::comparison::{Outcomes, Traffic};
use zirbana_rollouts::copies::{Place, Split, Version, Versions, WeightError, Workload};
use zirbana_rollouts::rollout::{Analysis, Bake, Cause, Gap, Limits, Measure, Next, Pause, Rollback, Rollout, Sample, Share, Strategy, Verdict};

use crate::{Change, both, capacity, carried_out, changed, edited, hosts, percent, place, serving};

// --- [VALUES] --------------------------------------------------------------------------

const TIME: Duration = Duration::from_mins(10);

const WITHIN: Duration = Duration::from_mins(60);

const EVERY: Duration = Duration::from_mins(1);

const RESTARTS: Measure = Measure::Restarts { candidate: 3, limit: 1 };

// --- [FIXTURES] ------------------------------------------------------------------------

fn strategy(steps: &[u8]) -> Result<Strategy, Box<dyn Error>> {
    let steps = steps.iter().copied().map(percent).collect::<Result<Vec<_>, _>>()?.try_into()?;
    Ok(Strategy { steps, surge: None, bake: Some(Bake::new(TIME, Some(WITHIN), Limits::default())?) })
}

fn web(copies: u8) -> Workload<&'static str, u32> { hosts(copies.into(), copies.into(), [("web", place(copies.into(), None, vec![], serving(0..u32::from(copies))))]) }

fn stopped() -> Workload<&'static str, u32> { hosts(10, 10, [("web", place(10, None, vec![], vec![]))]) }

fn alone() -> Workload<&'static str, u32> { hosts(1, 1, [("web", place(1, Some(0), vec![], serving([1])))]) }

fn cordoned(candidate: u32, stable: u32) -> Workload<&'static str, u32> { hosts(2, 2, [("web", place(0, Some(0), serving(0..candidate), serving(10..10 + stable)))]) }

const fn within() -> Verdict { Verdict::Within(Vec::new()) }

fn undecided() -> Verdict { Verdict::Inconclusive(nev![Gap::Undecided(RESTARTS)]) }

fn exceeded() -> Verdict { Verdict::Exceeded(nev![RESTARTS]) }

fn requested() -> Cause { Cause::Requested("wrong prices".to_owned()) }

fn blocked() -> Rollback { Rollback::Blocked(nev!["column `email` is gone".to_owned()]) }

// --- [COURSES]

const fn stage(step: &Next) -> Option<&Rollout> {
    match step {
        Next::Stage(stage) | Next::Wait { stage, .. } => Some(stage),
        Next::Complete | Next::Undone(_) => None,
    }
}

fn follow(strategy: &Strategy, first: Option<Rollout>, fleet: Vec<Workload<&'static str, u32>>, judge: impl Fn(&Analysis) -> Verdict) -> Vec<(Next, Vec<Workload<&'static str, u32>>)> {
    let first = (first.map_or(Next::Complete, Next::Stage), fleet, Timestamp::UNIX_EPOCH);
    let course = iter::successors(Some(first), |(step, fleet, now)| {
        let stage = stage(step)?;
        let (fleet, now) = match stage.analysis() {
            None => (fleet.iter().map(|workload| carried_out(workload, &workload.actions(stage.split()))).collect::<Vec<_>>(), *now),
            Some(_) => (fleet.clone(), *now + TIME),
        };
        Some((stage.clone().next(stage.analysis().map(&judge), strategy, &fleet, EVERY, now), fleet, now))
    });
    course.take(500).map(|(step, fleet, _)| (step, fleet)).collect()
}

fn released(strategy: &Strategy, fleet: Vec<Workload<&'static str, u32>>, judge: impl Fn(&Analysis) -> Verdict) -> Vec<(Next, Vec<Workload<&'static str, u32>>)> {
    follow(strategy, Rollout::begin(strategy, Rollback::Possible, &fleet), fleet, judge)
}

fn compared<'course>(course: &'course [(Next, Vec<Workload<&'static str, u32>>)]) -> impl Iterator<Item = (Split, &'course [Workload<&'static str, u32>])> {
    course.iter().filter_map(|(step, fleet)| stage(step).filter(|stage| stage.analysis().is_some()).map(|stage| (stage.split(), fleet.as_slice())))
}

fn first_analysis(strategy: &Strategy) -> Result<(Rollout, Timestamp, Vec<Workload<&'static str, u32>>), Box<dyn Error>> {
    let mut course = released(strategy, vec![web(10)], |_| within()).into_iter();
    let first = course.find_map(|(step, fleet)| stage(&step).and_then(|stage| Some((stage.clone(), stage.analysis()?.since(), fleet))));
    Ok(first.ok_or("no step is compared")?)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [STEPS]

#[test]
fn every_step_is_judged_while_the_former_copies_serve() -> Result<(), Box<dyn Error>> {
    let course = released(&strategy(&[10, 50])?, vec![web(10)], |_| within());
    let judged = compared(&course).map(|(split, fleet)| (split, fleet.iter().map(Workload::serving).collect::<Vec<_>>())).collect::<Vec<_>>();
    let beside = |candidate| vec![Versions { candidate, stable: 10 }];
    assert_eq!(judged, [(both(10)?, beside(1)), (both(50)?, beside(5)), (both(100)?, beside(10))]);
    assert_eq!(course.last().map(|(step, _)| step), Some(&Next::Complete));
    Ok(())
}

#[rstest]
#[case::a_place_for_one_copy(vec![alone()], &[100], &[100])]
#[case::a_place_for_one_beside_many(vec![web(10), alone()], &[10, 50, 100], &[10, 50, 100])]
#[case::a_first_release(vec![Workload { only: Some(Version::Candidate), ..web(0) }, Workload { desired: 3, only: Some(Version::Candidate), ..web(0) }], &[100], &[])]
#[case::a_sleeping_worker(vec![web(0)], &[], &[])]
fn steps_that_change_nothing_are_neither_taken_nor_judged(#[case] fleet: Vec<Workload<&'static str, u32>>, #[case] taken: &[u8], #[case] judged: &[u8]) -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[10, 50])?;
    let splits = |percents: &[u8]| percents.iter().copied().map(both).collect::<Result<Vec<_>, _>>();
    assert_eq!(strategy.weights(&fleet).map(Split::Both).collect::<Vec<_>>(), splits(taken)?);
    let course = released(&strategy, fleet, |_| within());
    assert_eq!((compared(&course).map(|(split, _)| split).collect(), course.last().map(|(step, _)| step)), (splits(judged)?, Some(&Next::Complete)));
    Ok(())
}

#[test]
fn a_step_serves_its_time_again_after_its_copies_were_down() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[10, 50])?;
    let (stage, since, _) = first_analysis(&strategy)?;
    let Next::Stage(stage) = stage.next(Some(within()), &strategy, &[stopped()], EVERY, since + WITHIN) else { return Err("passed or held".into()) };
    let course = follow(&strategy, Some(stage), vec![stopped()], |_| within());
    assert_eq!(compared(&course).map(|(split, _)| split).collect::<Vec<_>>(), [both(10)?, both(50)?, both(100)?]);
    Ok(())
}

#[test]
fn no_step_passes_while_a_lost_place_leaves_too_little_room() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[50])?;
    let (stage, since, _) = first_analysis(&strategy)?;
    let (lost, later) = ([hosts(10, 10, [])], since + WITHIN);
    let Next::Stage(advancing) = stage.clone().next(Some(within()), &strategy, &lost, EVERY, later) else { return Err("passed or held".into()) };
    assert_eq!(advancing.analysis(), None, "still compared");
    for held in [advancing, stage.promote(later).ok_or("not passed")?] {
        assert_eq!(held.clone().next(Some(within()), &strategy, &lost, EVERY, later), Next::Wait { stage: held, after: Some(EVERY) });
    }
    Ok(())
}

// --- [JUDGMENT]

#[rstest]
#[case::within_before_the_time(within(), 300, both(10), 60)]
#[case::within_shortly_before_it(within(), 570, both(10), 30)]
#[case::within_at_its_end(within(), 600, both(50))]
#[case::undecided_at_its_end(undecided(), 600, both(10), 60)]
#[case::undecided_for_too_long(undecided(), 3_600, both(10), _, Pause::Inconclusive(nev![Gap::Undecided(RESTARTS)]))]
#[case::undecidable(Verdict::Inconclusive(nev![Gap::Coarse(RESTARTS)]), 600, both(10), _, Pause::Inconclusive(nev![Gap::Coarse(RESTARTS)]))]
#[case::exceeded_at_once(exceeded(), 1, Ok(Split::Stable))]
#[case::exceeded_without_a_way_back(exceeded(), 1, both(10), _, Pause::Irreversible { measures: nev![RESTARTS], obstacles: nev!["column `email` is gone".to_owned()] }, blocked())]
#[case::compared_by_nobody(_, 3_600, both(10), 60)]
fn a_step_follows_its_verdict_and_its_time(
    #[case(opt)] verdict: Option<Verdict>,
    #[case] served: u64,
    #[case] split: Result<Split, WeightError>,
    #[case(opt)] after: Option<u64>,
    #[case(opt)] pause: Option<Pause>,
    #[case(default(Rollback::Possible))] rollback: Rollback,
) -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[10, 50])?;
    let (compared, since, fleet) = first_analysis(&strategy)?;
    let next = compared.with_rollback(rollback).next(verdict, &strategy, &fleet, EVERY, since + Duration::from_secs(served));
    let waited = if let Next::Wait { after, .. } = next { after } else { None };
    let stage = stage(&next).ok_or_else(|| format!("the release is over: {next:?}"))?;
    assert_eq!((stage.split(), waited, stage.analysis().and_then(Analysis::pause)), (split?, after.map(Duration::from_secs), pause.as_ref()));
    Ok(())
}

#[test]
fn a_person_can_pass_a_step_that_is_held() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[10, 50])?;
    let (stage, since, fleet) = first_analysis(&strategy)?;
    let now = since + TIME;
    let Next::Wait { stage: held, .. } = stage.with_rollback(blocked()).next(Some(exceeded()), &strategy, &fleet, EVERY, now) else { return Err("not held".into()) };
    let later = held.next(Some(within()), &strategy, &[stopped()], EVERY, now + WITHIN);
    let Next::Wait { stage, after: None } = later else { return Err("a breach was forgotten".into()) };
    let passed = stage.promote(now).ok_or("not passed")?.next(Some(exceeded()), &strategy, &fleet, EVERY, now + WITHIN);
    assert_eq!(self::stage(&passed).map(Rollout::split), Some(both(50)?));
    Ok(())
}

#[test]
fn a_person_can_pass_a_step_below_the_whole_that_is_not_reached() -> Result<(), Box<dyn Error>> {
    let (strategy, fleet) = (strategy(&[10])?, [web(10)]);
    let advancing = Rollout::begin(&strategy, Rollback::Possible, &fleet).ok_or("no step")?;
    let promoted = advancing.promote(Timestamp::UNIX_EPOCH).ok_or("not passed")?;
    let Next::Stage(whole) = promoted.next(Some(undecided()), &strategy, &fleet, EVERY, Timestamp::UNIX_EPOCH) else { return Err("held".into()) };
    assert_eq!((whole.split(), whole.promote(Timestamp::UNIX_EPOCH)), (both(100)?, None));
    Ok(())
}

// --- [RETURNS]

#[test]
fn a_step_above_its_limits_ends_with_the_former_copies() -> Result<(), Box<dyn Error>> {
    let judge = |analysis: &Analysis| if analysis.since() > Timestamp::UNIX_EPOCH { exceeded() } else { within() };
    let course = released(&strategy(&[10, 50])?, vec![web(10)], judge);
    assert_eq!(compared(&course).map(|(split, _)| split).collect::<Vec<_>>(), [both(10)?, both(50)?]);
    let end = course.last().map(|(step, fleet)| (step, fleet.iter().map(Workload::serving).collect::<Vec<_>>()));
    assert_eq!(end, Some((&Next::Undone(Cause::Exceeded(nev![RESTARTS])), vec![Versions { candidate: 0, stable: 10 }])));
    Ok(())
}

#[test]
fn a_stage_returns_once_and_only_to_a_former_version_that_can_serve() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[10])?;
    let advancing = Rollout::begin(&strategy, blocked(), &[web(10)]).ok_or("no step")?;
    assert_eq!(advancing.clone().undo(requested()), None);
    let (compared, ..) = first_analysis(&strategy)?;
    assert_eq!(compared.clone().with_rollback(blocked()).undo(requested()), None);
    for stage in [advancing.with_rollback(Rollback::Possible), compared] {
        let returning = stage.undo(requested()).ok_or("no return")?;
        assert_eq!(returning.split(), Split::Stable);
        assert_eq!(returning.clone().undo(Cause::Failed("no space left".to_owned())), Some(returning.clone()));
        assert_eq!(returning.promote(Timestamp::UNIX_EPOCH), None);
    }
    Ok(())
}

#[test]
fn a_return_waits_for_copies_that_have_no_other_place() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[10])?;
    let returning = first_analysis(&strategy)?.0.undo(requested()).ok_or("no return")?;
    let ended = |fleet| follow(&strategy, Some(returning.clone()), vec![fleet], |_| within()).pop().map(|(step, _)| step);
    assert_eq!(ended(cordoned(1, 1)), Some(Next::Wait { stage: returning.clone(), after: Some(EVERY) }));
    assert_eq!(ended(cordoned(0, 2)), Some(Next::Undone(requested())));
    Ok(())
}

// --- [STRATEGIES]

#[rstest]
#[case::all_by_default(10, 10)]
#[case::rounds_up(10, 3, 0.25)]
#[case::exact(100, 7, 0.07)]
#[case::none(10, 0, 0.0)]
fn surge_is_a_part_of_the_desired_copies(#[case] desired: usize, #[case] copies: usize, #[case(opt)] surge: Option<f64>) -> Result<(), Box<dyn Error>> {
    assert_eq!(Strategy::<Duration> { surge: surge.map(Share::try_from).transpose()?, ..Strategy::default() }.surge(desired), copies);
    Ok(())
}

#[test]
fn a_plan_can_name_the_steps_that_get_too_few_requests() -> Result<(), Box<dyn Error>> {
    let limits = Limits { errors: Some(Share::try_from(0.01)?), ..Limits::default() };
    let strategy = Strategy { bake: Some(Bake::new(TIME, Some(WITHIN), limits)?), ..strategy(&[5])? };
    let traffic = Traffic { outcomes: Outcomes { succeeded: 495, failed: 5, .. }, ..Traffic::default() };
    let stable = Sample { requests: Some(vec![traffic; 30]), restarts: None };
    let named = strategy.undecidable(&[web(20)], &[stable], EVERY).collect::<Vec<_>>();
    assert_eq!(named.iter().map(|(weight, _)| *weight).collect::<Vec<_>>(), [percent(5)?]);
    assert!(named.iter().all(|(_, needed)| needed.is_some_and(|needed| needed > WITHIN)), "{named:?}");
    Ok(())
}

// --- [LAWS]

#[derive(Debug, Clone)]
enum Event {
    Look(Verdict),
    NewerRelease,
    Change(Change),
    Repair,
    Undo,
    Promotion,
}

fn events() -> impl proptest::strategy::Strategy<Value = Event> {
    let key = || sample::select(vec!["a", "b"]);
    prop_oneof![
        8 => Just(Event::Look(within())),
        1 => Just(Event::Look(exceeded())),
        1 => Just(Event::Look(undecided())),
        2 => Just(Event::NewerRelease),
        2 => key().prop_map(|key| Event::Change(Change::Room(Some(key), 0, Some(0)))),
        1 => key().prop_map(|key| Event::Change(Change::Loss(key))),
        1 => (0..5_usize).prop_map(|desired| Event::Change(Change::Count(desired))),
        1 => Just(Event::Repair),
        1 => Just(Event::Undo),
        1 => Just(Event::Promotion),
    ]
}

#[derive(Debug, Clone)]
struct Environment {
    rollout: Option<Rollout>,
    workload: Workload<&'static str, u32>,
    now: Timestamp,
}

impl Environment {
    fn looked(self, strategy: &Strategy, verdict: Verdict) -> Self {
        let split = self.rollout.as_ref().map_or(Split::Stable, Rollout::split);
        let (workload, now) = (carried_out(&self.workload, &self.workload.actions(split)), self.now + TIME);
        let Some(rollout) = self.rollout else { return Self { rollout: None, workload, now } };
        match rollout.next(Some(verdict), strategy, slice::from_ref(&workload), EVERY, now) {
            Next::Stage(stage) | Next::Wait { stage, .. } => Self { rollout: Some(stage), workload, now },
            Next::Complete => Self { rollout: None, workload: changed(&workload, &Change::Completion), now },
            Next::Undone(_) => Self { rollout: None, workload: changed(&workload, &Change::Return), now },
        }
    }

    fn played(self, strategy: &Strategy, event: Event, declared: &Workload<&'static str, u32>) -> Self {
        let Self { rollout, workload, now } = self;
        match event {
            Event::Look(verdict) => Self { rollout, workload, now }.looked(strategy, verdict),
            Event::NewerRelease => {
                let workload = changed(&workload, &Change::NewerRelease);
                match Rollout::begin(strategy, Rollback::Possible, slice::from_ref(&workload)) {
                    None => Self { rollout: None, workload: changed(&workload, &Change::Completion), now },
                    rollout => Self { rollout, workload, now },
                }
            }
            Event::Change(change) => Self { rollout, workload: changed(&workload, &change), now },
            Event::Repair => {
                let repaired = edited(declared, |key, place| Some(Place { members: workload.places.get(key).unwrap_or(place).members.clone(), ..*place }));
                Self { rollout, workload: Workload { places: repaired.places, ..workload }, now }
            }
            Event::Undo => Self { rollout: rollout.map(|stage| stage.clone().undo(requested()).unwrap_or(stage)), workload, now },
            Event::Promotion => Self { rollout: rollout.map(|stage| stage.clone().promote(now).unwrap_or(stage)), workload, now },
        }
    }
}

#[property_test]
fn every_course_ends_with_one_version(#[strategy = vec(events(), 0..40)] events: Vec<Event>, #[strategy = any::<bool>()] is_exclusive: bool) {
    let strategy = strategy(&[25, 50]).map_err(|error| TestCaseError::fail(error.to_string()))?;
    let declared = hosts(4, 4, ["a", "b"].map(|key| (key, Place { is_exclusive, ..place(2, Some(usize::from(!is_exclusive)), vec![], vec![]) })));
    let mut environment = Environment { rollout: None, workload: declared.clone(), now: Timestamp::UNIX_EPOCH }.looked(&strategy, within());
    for event in events {
        let has_room = environment.workload.places.values().any(|place| capacity(place) > 0);
        let is_look = matches!(event, Event::Look(_));
        let before = environment.workload.serving().total();
        environment = environment.played(&strategy, event, &declared);
        let workload = &environment.workload;
        prop_assert!(!is_look || has_room || workload.serving().total() >= before.min(workload.desired), "copies without another place left {workload:?}");
    }
    let repaired = environment.played(&strategy, Event::Repair, &declared);
    let course = iter::successors(Some(repaired), |environment| Some(environment.clone().looked(&strategy, within())));
    let ended = course.take(200).last().map(|Environment { rollout, workload, .. }| (rollout, workload.serving(), workload.desired));
    prop_assert!(matches!(ended, Some((None, Versions { candidate: 0, stable }, desired)) if stable == desired), "{ended:?}");
}
