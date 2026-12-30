use core::error::Error;
use core::time::Duration;
use core::{assert_matches, iter, slice};

use jiff::Timestamp;
use nonempty_collections::nev;
use proptest::collection::vec;
use proptest::prelude::{Just, Strategy as _, TestCaseError, any, prop_assert};
use proptest::{prop_oneof, property_test, sample};
use rstest::rstest;
use zirbana_monitoring::comparison::{Outcomes, Traffic};
use zirbana_rollouts::copies::{Member, Members, Place, Split, State, Version, Versions, Weight, WeightError, Workload};
use zirbana_rollouts::rollout::{Analysis, Bake, Cause, Gap, Limits, Measure, Next, Pause, Rollback, Rollout, Sample, Share, Steps, Strategy, StrategyError, Verdict};

use crate::{both, carried_out, completed, hosts, members, stable, superseded};

// --- [VALUES] --------------------------------------------------------------------------

const TIME: Duration = Duration::from_mins(10);

const WITHIN: Duration = Duration::from_mins(60);

const EVERY: Duration = Duration::from_mins(1);

const RESTARTS: Measure = Measure::Restarts { candidate: 3, limit: 1 };

// --- [FIXTURES] ------------------------------------------------------------------------

fn strategy(steps: &[f64]) -> Result<Strategy, Box<dyn Error>> {
    let steps = steps.iter().copied().map(Weight::try_from).collect::<Result<Vec<_>, _>>()?.try_into()?;
    Ok(Strategy { steps, surge: None, bake: Some(Bake::new(TIME, Some(WITHIN), Limits::default())?) })
}

fn web(copies: u32) -> Workload<&'static str, u32> {
    let desired = usize::try_from(copies).unwrap_or(usize::MAX);
    hosts(desired, desired, [("web", stable(desired, None, 0..copies))])
}

fn alone() -> Workload<&'static str, u32> { hosts(1, 1, [("web", stable(1, Some(0), [1]))]) }

struct Course {
    stages: Vec<(Rollout, Vec<Workload<&'static str, u32>>)>,
    end: Next,
}

fn follow(strategy: &Strategy, first: Rollout, fleet: Vec<Workload<&'static str, u32>>, judge: impl Fn(&Analysis) -> Verdict) -> Course {
    let next = |(stage, fleet, now): &(Rollout, Vec<Workload<&'static str, u32>>, Timestamp)| match stage.clone() {
        Rollout::Shift(shift) => {
            let fleet = fleet.iter().map(|workload| carried_out(workload, &workload.actions(stage.split()))).collect::<Vec<_>>();
            (shift.next(strategy, &fleet, EVERY, *now), fleet, *now)
        }
        Rollout::Analysis(analysis) => (analysis.clone().next(judge(&analysis), Rollback::Possible, strategy, fleet, EVERY, *now + TIME), fleet.clone(), *now + TIME),
    };
    let first = (Next::Stage(first), fleet, Timestamp::UNIX_EPOCH);
    let steps = iter::successors(Some(first), |(step, fleet, now)| match step {
        Next::Stage(stage) | Next::Wait { stage, .. } => Some(next(&(stage.clone(), fleet.clone(), *now))),
        Next::Complete | Next::Undone(_) => None,
    });
    let steps = steps.take(500).collect::<Vec<_>>();
    let end = steps.last().map_or(Next::Complete, |(step, ..)| step.clone());
    let stages = steps.into_iter().filter_map(|(step, fleet, _)| match step {
        Next::Stage(stage) | Next::Wait { stage, .. } => Some((stage, fleet)),
        Next::Complete | Next::Undone(_) => None,
    });
    Course { stages: stages.collect(), end }
}

fn released(strategy: &Strategy, fleet: Vec<Workload<&'static str, u32>>, judge: impl Fn(&Analysis) -> Verdict) -> Course {
    match Rollout::begin(strategy, Rollback::Possible, &fleet) {
        Some(first) => follow(strategy, first, fleet, judge),
        None => Course { stages: Vec::new(), end: Next::Complete },
    }
}

fn judged(course: &Course) -> Vec<Split> { course.stages.iter().filter(|(stage, _)| matches!(stage, Rollout::Analysis(_))).map(|(stage, _)| stage.split()).collect() }

const fn within(_: &Analysis) -> Verdict { Verdict::Within(Vec::new()) }

fn first_analysis(strategy: &Strategy, rollback: Rollback) -> Option<(Rollout, Vec<Workload<&'static str, u32>>)> {
    let fleet = vec![web(10)];
    follow(strategy, Rollout::begin(strategy, rollback, &fleet)?, fleet, within).stages.into_iter().find(|(stage, _)| matches!(stage, Rollout::Analysis(_)))
}

fn cordoned(candidate: u32, former: u32) -> Workload<&'static str, u32> {
    let copies = Versions { candidate: Members::Each(members(State::Serving, 0..candidate)), stable: Members::Each(members(State::Serving, 10..10 + former)) };
    hosts(2, 2, [("web", Place { members: copies, ..stable(0, Some(0), []) })])
}

fn stopped() -> Workload<&'static str, u32> { hosts(10, 10, [("web", stable(10, None, []))]) }

fn requested() -> Cause { Cause::Requested("wrong prices".to_owned()) }

fn blocked() -> Rollback { Rollback::Blocked(nev!["column `email` is gone".to_owned()]) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [STEPS]

#[test]
fn every_step_is_judged_while_the_former_copies_serve() -> Result<(), Box<dyn Error>> {
    let course = released(&strategy(&[0.1, 0.5])?, vec![web(10)], within);
    assert_eq!((judged(&course), &course.end), (vec![both(10)?, both(50)?, both(100)?], &Next::Complete));
    let judged = course.stages.iter().filter(|(stage, _)| matches!(stage, Rollout::Analysis(_))).flat_map(|(_, fleet)| fleet).map(Workload::serving).collect::<Vec<_>>();
    assert_eq!(judged, [1, 5, 10].map(|candidate| Versions { candidate, stable: 10 }));
    Ok(())
}

#[rstest]
#[case::a_place_for_one_copy(vec![alone()], &[1.0], &[1.0])]
#[case::a_place_for_one_beside_many(vec![web(10), alone()], &[0.1, 0.5, 1.0], &[0.1, 0.5, 1.0])]
#[case::a_first_release(vec![Workload { only: Some(Version::Candidate), ..web(0) }, Workload { desired: 3, only: Some(Version::Candidate), ..web(0) }], &[1.0], &[])]
#[case::a_sleeping_worker(vec![web(0)], &[], &[])]
#[case::no_process(vec![], &[], &[])]
fn steps_that_change_nothing_are_neither_taken_nor_judged(#[case] fleet: Vec<Workload<&'static str, u32>>, #[case] taken: &[f64], #[case] compared: &[f64]) -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[0.1, 0.5])?;
    let [taken, compared] = [taken, compared].map(|weights| weights.iter().map(|&weight| Weight::try_from(weight)).collect::<Result<Vec<_>, _>>());
    assert_eq!(strategy.weights(&fleet).collect::<Vec<_>>(), taken?);
    let course = released(&strategy, fleet, within);
    assert_eq!((judged(&course), course.end), (compared?.into_iter().map(Split::Both).collect(), Next::Complete));
    Ok(())
}

#[test]
fn a_step_waits_while_places_are_missing_and_a_return_does_not() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[0.1])?;
    let half = || vec![hosts(10, 10, [("web", stable(5, Some(0), 0..5))])];
    let Next::Wait { stage, after } = released(&strategy, half(), within).end else { return Err("not held".into()) };
    assert_eq!((stage.split(), after), (both(10)?, Some(EVERY)));
    let returning = stage.undo(requested()).ok_or("no return")?;
    assert_eq!(follow(&strategy, returning, half(), within).end, Next::Undone(requested()));
    Ok(())
}

// --- [JUDGMENT]

#[rstest]
#[case::within_before_the_time(Verdict::Within(vec![]), Rollback::Possible, 300, both(10), Some(60), None)]
#[case::within_shortly_before_it(Verdict::Within(vec![]), Rollback::Possible, 570, both(10), Some(30), None)]
#[case::within_at_its_end(Verdict::Within(vec![]), Rollback::Possible, 600, both(50), None, None)]
#[case::undecided_at_its_end(Verdict::Inconclusive(nev![Gap::Undecided(RESTARTS)]), Rollback::Possible, 600, both(10), Some(60), None)]
#[case::undecided_for_too_long(Verdict::Inconclusive(nev![Gap::Undecided(RESTARTS)]), Rollback::Possible, 3_600, both(10), None, Some(Pause::Inconclusive(nev![Gap::Undecided(RESTARTS)])))]
#[case::undecidable(Verdict::Inconclusive(nev![Gap::Coarse(RESTARTS)]), Rollback::Possible, 600, both(10), None, Some(Pause::Inconclusive(nev![Gap::Coarse(RESTARTS)])))]
#[case::exceeded_at_once(Verdict::Exceeded(nev![RESTARTS]), Rollback::Possible, 1, Ok(Split::Stable), None, None)]
#[case::exceeded_without_a_way_back(Verdict::Exceeded(nev![RESTARTS]), blocked(), 1, both(10), None, Some(irreversible()))]
fn a_step_follows_its_verdict_and_its_time(
    #[case] verdict: Verdict,
    #[case] rollback: Rollback,
    #[case] served: u64,
    #[case] split: Result<Split, WeightError>,
    #[case] after: Option<u64>,
    #[case] pause: Option<Pause>,
) -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[0.1, 0.5])?;
    let Some((Rollout::Analysis(analysis), fleet)) = first_analysis(&strategy, Rollback::Possible) else { return Err("no analysis".into()) };
    let now = analysis.since() + Duration::from_secs(served);
    let (stage, waited) = match analysis.next(verdict, rollback, &strategy, &fleet, EVERY, now) {
        Next::Stage(stage) => (stage, None),
        Next::Wait { stage, after } => (stage, after),
        end @ (Next::Complete | Next::Undone(_)) => return Err(format!("{end:?}").into()),
    };
    let paused = if let Rollout::Analysis(analysis) = &stage { analysis.pause().cloned() } else { None };
    assert_eq!((stage.split(), waited, paused), (split?, after.map(Duration::from_secs), pause));
    Ok(())
}

#[test]
fn a_step_serves_its_time_again_after_its_copies_were_down() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[0.1, 0.5])?;
    let Some((Rollout::Analysis(analysis), _)) = first_analysis(&strategy, Rollback::Possible) else { return Err("no analysis".into()) };
    let later = analysis.since() + WITHIN;
    let Next::Stage(stage) = analysis.next(Verdict::Within(Vec::new()), Rollback::Possible, &strategy, &[stopped()], EVERY, later) else { return Err("passed or held".into()) };
    assert_eq!(judged(&follow(&strategy, stage, vec![stopped()], within)), [both(10)?, both(50)?, both(100)?]);
    Ok(())
}

#[test]
fn no_step_passes_while_a_lost_place_leaves_too_little_room() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[0.5])?;
    let Some((Rollout::Analysis(analysis), _)) = first_analysis(&strategy, Rollback::Possible) else { return Err("no analysis".into()) };
    let (lost, later) = (hosts(10, 10, []), analysis.since() + WITHIN);
    let Next::Stage(stage) = analysis.clone().next(Verdict::Within(Vec::new()), Rollback::Possible, &strategy, slice::from_ref(&lost), EVERY, later) else { return Err("passed or held".into()) };
    let Rollout::Shift(shift) = stage.clone() else { return Err("still compared".into()) };
    assert_eq!(shift.next(&strategy, slice::from_ref(&lost), EVERY, later), Next::Wait { stage, after: Some(EVERY) });
    let Some(Rollout::Analysis(promoted)) = Rollout::from(analysis).promote(later) else { return Err("not passed".into()) };
    let passed = promoted.clone().next(Verdict::Within(Vec::new()), Rollback::Possible, &strategy, slice::from_ref(&lost), EVERY, later);
    assert_eq!(passed, Next::Wait { stage: promoted.into(), after: Some(EVERY) });
    Ok(())
}

fn irreversible() -> Pause { Pause::Irreversible { measures: nev![RESTARTS], obstacles: nev!["column `email` is gone".to_owned()] } }

// --- [RETURN]

#[test]
fn visitors_return_before_a_copy_starts_or_ends() -> Result<(), Box<dyn Error>> {
    let judge = |analysis: &Analysis| if analysis.since() > Timestamp::UNIX_EPOCH { Verdict::Exceeded(nev![RESTARTS]) } else { Verdict::Within(Vec::new()) };
    let course = released(&strategy(&[0.1, 0.5])?, vec![web(10)], judge);
    assert_eq!(course.end, Next::Undone(Cause::Exceeded(nev![RESTARTS])));
    let returning = course.stages.iter().find(|(stage, _)| stage.split() == Split::Stable).into_iter().flat_map(|(_, fleet)| fleet).collect::<Vec<_>>();
    assert_eq!(returning.iter().map(|workload| workload.serving()).collect::<Vec<_>>(), [Versions { candidate: 5, stable: 10 }]);
    assert_eq!(returning.iter().map(|workload| workload.weights(Split::Stable)).collect::<Vec<_>>(), [Versions { candidate: None, stable: Some(Weight::WHOLE) }]);
    Ok(())
}

#[test]
fn a_return_waits_for_copies_that_have_no_other_place() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[0.1])?;
    let (stage, _) = first_analysis(&strategy, Rollback::Possible).ok_or("no analysis")?;
    let returning = stage.undo(requested()).ok_or("no return")?;
    let Next::Wait { stage, after } = follow(&strategy, returning.clone(), vec![cordoned(1, 1)], within).end else { return Err("the new version still serves".into()) };
    assert_eq!((stage, after), (returning.clone(), Some(EVERY)));
    assert_eq!(follow(&strategy, returning, vec![cordoned(0, 2)], within).end, Next::Undone(requested()));
    Ok(())
}

#[rstest]
#[case::to_a_former_version_that_can_serve(Rollback::Possible, Some(Split::Stable))]
#[case::never_to_one_that_cannot(blocked(), None)]
fn an_undone_step_returns(#[case] rollback: Rollback, #[case] split: Option<Split>) -> Result<(), Box<dyn Error>> {
    let (stage, _) = first_analysis(&strategy(&[0.1])?, rollback).ok_or("no analysis")?;
    assert_eq!(stage.undo(requested()).map(|undone| undone.split()), split);
    Ok(())
}

#[test]
fn a_return_answers_an_undo_with_itself_and_refuses_to_go_on() -> Result<(), Box<dyn Error>> {
    let (stage, _) = first_analysis(&strategy(&[0.1])?, Rollback::Possible).ok_or("no analysis")?;
    let returning = stage.undo(requested()).ok_or("no return")?;
    assert_eq!(returning.clone().undo(Cause::Failed("no space left".to_owned())), Some(returning.clone()));
    assert_eq!(returning.promote(Timestamp::UNIX_EPOCH), None);
    Ok(())
}

#[test]
fn a_person_can_pass_a_step_that_is_held() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[0.1, 0.5])?;
    let Some((Rollout::Analysis(analysis), fleet)) = first_analysis(&strategy, Rollback::Possible) else { return Err("no analysis".into()) };
    let now = analysis.since() + TIME;
    let exceeded = || Verdict::Exceeded(nev![RESTARTS]);
    let Next::Wait { stage: Rollout::Analysis(held), .. } = analysis.next(exceeded(), blocked(), &strategy, &fleet, EVERY, now) else { return Err("not held".into()) };
    let later = held.next(Verdict::Within(Vec::new()), blocked(), &strategy, &[stopped()], EVERY, now + WITHIN);
    let Next::Wait { stage, after: None } = later else { return Err("a breach was forgotten".into()) };
    let Some(Rollout::Analysis(promoted)) = stage.promote(now) else { return Err("not passed".into()) };
    let Next::Stage(stage) = promoted.next(exceeded(), blocked(), &strategy, &fleet, EVERY, now + WITHIN) else { return Err("held again".into()) };
    assert_eq!(stage.split(), both(50)?);
    Ok(())
}

#[test]
fn a_person_can_pass_a_shift_below_the_whole() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[0.1])?;
    let fleet = [web(10)];
    let shift = Rollout::begin(&strategy, Rollback::Possible, &fleet).ok_or("no shift")?;
    let Some(Rollout::Analysis(promoted)) = shift.promote(Timestamp::UNIX_EPOCH) else { return Err("not passed".into()) };
    let Next::Stage(whole) = promoted.next(Verdict::Inconclusive(nev![Gap::Undecided(RESTARTS)]), Rollback::Possible, &strategy, &fleet, EVERY, Timestamp::UNIX_EPOCH) else {
        return Err("held".into());
    };
    assert_eq!((whole.split(), whole.promote(Timestamp::UNIX_EPOCH)), (both(100)?, None));
    Ok(())
}

#[rstest]
#[case::once_it_can_serve_again(blocked(), Rollback::Possible, Some(Split::Stable))]
#[case::no_longer_once_it_cannot(Rollback::Possible, blocked(), None)]
fn a_stage_returns_by_the_present_answer_about_its_former_version(#[case] earlier: Rollback, #[case] present: Rollback, #[case] split: Option<Split>) -> Result<(), Box<dyn Error>> {
    let shift = Rollout::begin(&strategy(&[0.1])?, earlier, &[web(10)]).ok_or("no shift")?;
    assert_eq!(shift.with_rollback(present).undo(requested()).map(|undone| undone.split()), split);
    Ok(())
}

// --- [RESTARTS]

#[test]
fn a_stored_stage_goes_on_as_if_nothing_had_happened() -> Result<(), Box<dyn Error>> {
    let strategy = strategy(&[0.1, 0.5])?;
    let judge = |analysis: &Analysis| if analysis.since() > Timestamp::UNIX_EPOCH { Verdict::Exceeded(nev![RESTARTS]) } else { Verdict::Within(Vec::new()) };
    let course = released(&strategy, vec![web(10), alone()], judge);
    let returning = course.stages.iter().filter(|(stage, _)| stage.split() == Split::Stable);
    for (stage, fleet) in returning {
        let restored = follow(&strategy, serde_path_to_error::deserialize(serde_json::to_value(stage)?)?, fleet.clone(), judge);
        let rest = course.stages.iter().map(|(stage, _)| stage).skip_while(|earlier| *earlier != stage).collect::<Vec<_>>();
        assert_eq!((restored.end, restored.stages.iter().map(|(stage, _)| stage).all(|stage| rest.contains(&stage))), (course.end.clone(), true));
    }
    Ok(())
}

// --- [STRATEGIES]

#[rstest]
#[case::rounds_up(0.25, 10, 3)]
#[case::exact(0.07, 100, 7)]
#[case::none(0.0, 10, 0)]
#[case::asleep(1.0, 0, 0)]
fn surge_is_a_part_of_the_desired_copies(#[case] surge: f64, #[case] desired: usize, #[case] copies: usize) -> Result<(), Box<dyn Error>> {
    assert_eq!(Strategy::<Duration> { surge: Some(Share::try_from(surge)?), ..Strategy::default() }.surge(desired), copies);
    Ok(())
}

#[rstest]
#[case::falling(&[0.5, 0.1])]
#[case::equal(&[0.1, 0.1])]
#[case::whole(&[0.5, 1.0])]
fn steps_grow_below_the_whole(#[case] steps: &[f64]) -> Result<(), WeightError> {
    assert_eq!(Steps::try_from(steps.iter().copied().map(Weight::try_from).collect::<Result<Vec<_>, _>>()?), Err(StrategyError::Steps));
    Ok(())
}

#[test]
fn a_plan_can_name_the_steps_that_get_too_few_requests() -> Result<(), Box<dyn Error>> {
    let limits = Limits { errors: Some(Share::try_from(0.01)?), ..Limits::default() };
    let strategy = Strategy { bake: Some(Bake::new(TIME, Some(WITHIN), limits)?), ..strategy(&[0.05])? };
    let traffic = Traffic { outcomes: Some(Outcomes { succeeded: 495, failed: 5 }), ..Traffic::default() };
    let stable = Sample { requests: vec![traffic; 30].into_iter().collect(), restarts: None };
    let named = strategy.undecidable(&[web(20)], &[stable], EVERY).collect::<Vec<_>>();
    assert_eq!(named.iter().map(|(weight, _)| *weight).collect::<Vec<_>>(), [Weight::try_from(0.05)?]);
    assert!(named.iter().all(|(_, needed)| needed.is_some_and(|needed| needed > WITHIN)), "{named:?}");
    Ok(())
}

#[test]
fn the_time_for_a_verdict_is_no_shorter_than_the_step() {
    assert_eq!(Bake::new(TIME, Some(EVERY), Limits::default()), Err(StrategyError::Within));
}

#[rstest]
#[case::zero(0.0)]
#[case::below_a_millionth(1.0e-9)]
#[case::above_the_whole(1.1)]
#[case::no_number(f64::NAN)]
fn a_weight_is_a_part_of_the_whole(#[case] fraction: f64) {
    assert_matches!(Weight::try_from(fraction), Err(_));
}

// --- [LAWS]

#[derive(Debug, Clone)]
enum Event {
    Look(Verdict),
    NewerRelease,
    Cordon(&'static str),
    Loss(&'static str),
    Repair,
    Count(usize),
    Undo,
    Promotion,
}

fn events() -> impl proptest::strategy::Strategy<Value = Event> {
    let key = || sample::select(vec!["a", "b"]);
    prop_oneof![
        8 => Just(Event::Look(Verdict::Within(Vec::new()))),
        1 => Just(Event::Look(Verdict::Exceeded(nev![RESTARTS]))),
        1 => Just(Event::Look(Verdict::Inconclusive(nev![Gap::Undecided(RESTARTS)]))),
        2 => Just(Event::NewerRelease),
        2 => key().prop_map(Event::Cordon),
        1 => key().prop_map(Event::Loss),
        1 => Just(Event::Repair),
        1 => (0..5_usize).prop_map(Event::Count),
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

fn edited(workload: &Workload<&'static str, u32>, edit: impl Fn(&'static str, &Place<u32>) -> Option<Place<u32>>) -> Workload<&'static str, u32> {
    Workload { places: workload.places.iter().filter_map(|(&key, place)| Some((key, edit(key, place)?))).collect(), ..*workload }
}

fn returned(place: &Place<u32>) -> Place<u32> {
    let all = [&place.members.candidate, &place.members.stable].map(|members| if let Members::Each(members) = members { members.clone() } else { Vec::new() });
    let [candidate, stable] = all;
    let (superseded, current): (Vec<_>, Vec<_>) = stable.into_iter().partition(|member| member.is_superseded);
    let leaving = candidate.into_iter().chain(superseded.into_iter().map(|member| Member { is_superseded: false, ..member }));
    Place { members: Versions { candidate: Members::Each(leaving.collect()), stable: Members::Each(current) }, ..*place }
}

impl Environment {
    fn looked(self, strategy: &Strategy, verdict: Verdict) -> Self {
        let split = self.rollout.as_ref().map_or(Split::Stable, Rollout::split);
        let (workload, now) = (carried_out(&self.workload, &self.workload.actions(split)), self.now + TIME);
        let fleet = [workload.clone()];
        let next = match self.rollout {
            None => return Self { rollout: None, workload, now },
            Some(Rollout::Shift(shift)) => shift.next(strategy, &fleet, EVERY, now),
            Some(Rollout::Analysis(analysis)) => analysis.next(verdict, Rollback::Possible, strategy, &fleet, EVERY, now),
        };
        match next {
            Next::Stage(stage) | Next::Wait { stage, .. } => Self { rollout: Some(stage), workload, now },
            Next::Complete => Self { rollout: None, workload: edited(&workload, |_, place| Some(completed(place))), now },
            Next::Undone(_) => Self { rollout: None, workload: edited(&workload, |_, place| Some(returned(place))), now },
        }
    }

    fn played(self, strategy: &Strategy, event: Event, places: &[(&'static str, Place<u32>)]) -> Self {
        match event {
            Event::Look(verdict) => self.looked(strategy, verdict),
            Event::NewerRelease => {
                let workload = edited(&self.workload, |_, place| Some(superseded(place)));
                match Rollout::begin(strategy, Rollback::Possible, slice::from_ref(&workload)) {
                    Some(rollout) => Self { rollout: Some(rollout), workload, now: self.now },
                    None => Self { rollout: None, workload: edited(&workload, |_, place| Some(completed(place))), now: self.now },
                }
            }
            Event::Cordon(cordoned) => {
                let cordon =
                    |key, place: &Place<u32>| Some(if key == cordoned { Place { desired: 0, room: Some(0), is_exclusive: place.is_exclusive, members: place.members.clone() } } else { place.clone() });
                Self { workload: edited(&self.workload, cordon), ..self }
            }
            Event::Loss(lost) => Self { workload: edited(&self.workload, |key, place| (key != lost).then(|| place.clone())), ..self },
            Event::Repair => {
                let repaired = places.iter().map(|(key, declared)| {
                    let members = self.workload.places.get(key).map_or_else(|| declared.members.clone(), |place| place.members.clone());
                    (*key, Place { members, ..*declared })
                });
                Self { rollout: self.rollout, workload: Workload { places: repaired.collect(), ..self.workload }, now: self.now }
            }
            Event::Count(desired) => Self { rollout: self.rollout, workload: Workload { desired, surge: desired, ..self.workload }, now: self.now },
            Event::Undo => Self { rollout: self.rollout.map(|stage| stage.clone().undo(requested()).unwrap_or(stage)), ..self },
            Event::Promotion => Self { rollout: self.rollout.map(|stage| stage.clone().promote(self.now).unwrap_or(stage)), ..self },
        }
    }
}

#[property_test]
fn every_course_ends_with_one_version(#[strategy = vec(events(), 0..40)] events: Vec<Event>, #[strategy = any::<bool>()] is_exclusive: bool) {
    let strategy = strategy(&[0.25, 0.5]).map_err(|error| TestCaseError::fail(error.to_string()))?;
    let places = ["a", "b"].map(|key| (key, Place { is_exclusive, ..stable(2, Some(usize::from(!is_exclusive)), []) }));
    let begun = Environment { rollout: None, workload: hosts(4, 4, places.clone()), now: Timestamp::UNIX_EPOCH };
    let mut environment = begun.looked(&strategy, within_limits());
    for event in events {
        let has_room = environment.workload.places.values().any(|place| place.desired + place.room.unwrap_or_default() > 0);
        let is_look = matches!(event, Event::Look(_));
        let before = environment.workload.serving().total();
        environment = environment.played(&strategy, event, &places);
        let workload = &environment.workload;
        prop_assert!(!is_look || has_room || workload.serving().total() >= before.min(workload.desired), "copies without another place left {workload:?}");
    }
    let repaired = environment.played(&strategy, Event::Repair, &places);
    let course = iter::successors(Some(repaired), |environment| Some(environment.clone().looked(&strategy, within_limits())));
    let ended = course.take(200).last().map(|Environment { rollout, workload, .. }| (rollout, workload.serving(), workload.desired));
    prop_assert!(matches!(ended, Some((None, Versions { candidate: 0, stable }, desired)) if stable == desired), "{ended:?}");
}

const fn within_limits() -> Verdict { Verdict::Within(Vec::new()) }
