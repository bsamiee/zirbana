use core::assert_matches;
use core::error::Error;
use core::time::Duration;

use jiff::Timestamp;
use nonempty_collections::nev;
use proptest::collection::vec;
use proptest::prelude::{Just, ProptestConfig, Strategy as _, TestCaseError, prop_assert, prop_assert_eq};
use proptest::{option, prop_oneof, property_test, sample};
use rstest::rstest;
use zirbana_monitoring::comparison::{Outcomes, Traffic};
use zirbana_rollouts::copies::{Place, Split, Version, Versions, Weight, Workload};
use zirbana_rollouts::rollout::{Bake, Cause, Gap, Hold, Limits, Measure, Next, Pause, Progress, Rollout, Sample, Share, Strategy, Until, Verdict};

use crate::copies::{declarations, loses_nothing};
use crate::{Program, fleet, percent, place, serving};

// --- [VALUES] --------------------------------------------------------------------------

const TIME: Duration = Duration::from_mins(10);
const WITHIN: Duration = Duration::from_mins(60);
const EVERY: Duration = Duration::from_mins(1);

const RESTARTS: Measure = Measure::Restarts { candidate: 3, limit: 1 };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Event {
    Look(Option<Verdict>, Option<Hold>, Duration),
    Declaration(Workload<&'static str, u32>),
    Release,
    Obstacles(Vec<String>),
    Undo,
    Promotion,
}

#[derive(Debug, Clone)]
struct Environment {
    rollout: Option<Rollout>,
    program: Program,
    now: Timestamp,
    whole: Option<Timestamp>,
    obstacles: Vec<String>,
}

impl Environment {
    fn played(self, strategy: &Strategy, event: Event) -> Result<Self, TestCaseError> {
        Ok(match event {
            Event::Look(verdict, hold, span) => return self.looked(strategy, verdict.as_ref(), hold, span),
            Event::Declaration(declared) => Self { program: self.program.declaring(declared), ..self },
            Event::Release => {
                let program = self.program.superseded();
                let begun = Rollout::Beginning.next(strategy, &[program.workload(), asleep()], &self.obstacles, None, None, self.now);
                let rollout = if let Next::Stage(stage) = begun { Some(stage) } else { None };
                let first = rollout.as_ref().map(Rollout::split);
                let is_next = if program.has_room() { first == step_after(strategy, &program, Split::Stable) } else { first.is_some() };
                prop_assert!(is_next, "a release begins with {first:?} in {program:?}");
                Self { rollout, program: if first.is_some() { program } else { program.completed() }, whole: None, ..self }
            }
            Event::Obstacles(obstacles) => Self { obstacles, ..self },
            Event::Undo => {
                let undone = self.rollout.clone().and_then(|stage| stage.undo(requested(), &self.obstacles));
                let is_returning = |stage: &Rollout| matches!(stage, Rollout::Returning(_));
                let possible = self.rollout.clone().filter(|stage| is_returning(stage) || self.obstacles.is_empty());
                let expected = possible.map(|stage| if is_returning(&stage) { stage } else { Rollout::Returning(requested()) });
                prop_assert_eq!(&undone, &expected, "a person takes back {:?}", self.rollout);
                Self { rollout: undone.or(self.rollout), ..self }
            }
            Event::Promotion => {
                let promoted = self.rollout.clone().and_then(Rollout::promote);
                let may_pass = |stage: &Rollout| match stage {
                    Rollout::Advancing { weight, progress } => *weight < Weight::WHOLE || *progress != Progress::Shifting,
                    Rollout::Beginning | Rollout::Returning(_) => false,
                };
                prop_assert_eq!(promoted.is_some(), self.rollout.as_ref().is_some_and(may_pass), "a person passes {:?}", self.rollout);
                Self { rollout: promoted.or(self.rollout), ..self }
            }
        })
    }

    fn looked(self, strategy: &Strategy, verdict: Option<&Verdict>, hold: Option<Hold>, span: Duration) -> Result<Self, TestCaseError> {
        let split = self.rollout.as_ref().map_or(Split::Stable, Rollout::split);
        loses_nothing(&self.program, split)?;
        let ((_, program), now) = (self.program.round(split), self.now + span);
        let Some(stage) = self.rollout else { return Ok(Self { rollout: None, program, now, whole: None, obstacles: self.obstacles }) };
        let (asked, settled) = program.round(split);
        let is_whole = program.has_room() && asked == 0 && settled.round(split).0 == 0;
        let whole = match hold {
            None => is_whole.then(|| self.whole.unwrap_or(now)),
            Some(hold) => self.whole.filter(|_| is_whole || hold == Hold::Starting),
        };
        let next = stage.clone().next(strategy, &[program.workload(), asleep()], &self.obstacles, hold, verdict.cloned(), now);
        let stood = whole.map(|whole| now.duration_since(whole).unsigned_abs());
        let looked = Self { rollout: Some(stage), program, now, whole, obstacles: self.obstacles };
        prop_assert!(looked.is_promised(strategy, stood, verdict, hold, &next), "{looked:?} answers {next:?} to {verdict:?} under {hold:?} after {stood:?}");
        Ok(match next {
            Next::Stage(stage) | Next::Wait { stage, .. } => {
                let whole = whole.filter(|_| stage.split() == split);
                Self { rollout: Some(stage), whole, ..looked }
            }
            Next::Complete => Self { rollout: None, program: looked.program.completed(), whole: None, ..looked },
            Next::Undone(_) => Self { rollout: None, program: looked.program.returned(), whole: None, ..looked },
        })
    }

    fn is_promised(&self, strategy: &Strategy, stood: Option<Duration>, verdict: Option<&Verdict>, hold: Option<Hold>, next: &Next) -> bool {
        let Self { rollout: Some(stage), program, obstacles, .. } = self else { return false };
        let (split, workload) = (stage.split(), program.workload());
        let Rollout::Advancing { progress, .. } = stage else {
            let is_over = |cause: &Cause| *stage == Rollout::Returning(cause.clone()) && workload.serving().candidate == 0 && program.round(split).0 == 0;
            return *next == Next::Wait { stage: stage.clone(), until: Until::Change } || matches!(next, Next::Undone(cause) if is_over(cause));
        };
        let (is_passed, is_compared) = (*progress == Progress::Promoted, stage.since().is_some());
        let is_open = matches!(verdict, Some(Verdict::Inconclusive(_))) && workload.outlook(split).copies.candidate > 0;
        let time = if is_open && verdict == Some(&undecided()) { WITHIN } else { TIME };
        let is_due = is_compared && verdict.is_some() && stood >= Some(time);
        let may_pass = hold.is_none() && program.has_room() && (is_passed || is_due && !is_open);
        match (verdict, next) {
            (Some(Verdict::Exceeded(measures)), _) if is_compared && obstacles.is_empty() => *next == Next::Stage(Rollout::Returning(Cause::Exceeded(measures.clone()))),
            (Some(Verdict::Exceeded(_)), _) if is_compared => matches!(next, Next::Wait { stage: held, until: Until::Person } if matches!(held.pause(), Some(Pause::Irreversible { .. }))),
            _ if matches!(stage.pause(), Some(Pause::Irreversible { .. })) => *next == Next::Wait { stage: stage.clone(), until: Until::Person },
            (_, Next::Undone(_) | Next::Stage(Rollout::Returning(_))) => false,
            (_, Next::Complete) => may_pass && step_after(strategy, program, split).is_none(),
            (_, Next::Stage(later)) => later.split() == split || may_pass && step_after(strategy, program, split) == Some(later.split()),
            (_, Next::Wait { stage: same, until: Until::Change }) => same == stage || is_compared && (hold == Some(Hold::Obstructed) || stood.is_none()),
            (_, Next::Wait { until: Until::Time(left), .. }) => !is_due && stood.is_some_and(|stood| [TIME, WITHIN].contains(&(stood + *left))),
            (_, Next::Wait { stage: held, until: Until::Person }) => is_due && is_open && held.pause().is_some(),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn step_after(strategy: &Strategy, program: &Program, split: Split) -> Option<Split> {
    let workload = program.workload();
    strategy.steps.weights().map(Split::Both).find(|&step| step > split && workload.outlook(step) != workload.outlook(split))
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn strategy(steps: &[u8]) -> Result<Strategy, Box<dyn Error>> {
    let steps = steps.iter().copied().map(percent).collect::<Result<Vec<_>, _>>()?.try_into()?;
    Ok(Strategy { steps, surge: None, bake: Some(Bake::new(TIME, Some(WITHIN), Limits::default())?) })
}

fn whole() -> Workload<&'static str, u32> {
    let shared = place(2, Some(1), vec![], vec![]);
    fleet(4, 4, [("a", shared.clone()), ("c", Place { is_exclusive: true, ..shared })])
}

fn asleep() -> Workload<&'static str, u32> { Workload { only: Some(Version::Candidate), ..fleet(0, 0, []) } }
fn undecided() -> Verdict { Verdict::Inconclusive(nev![Gap::Undecided(RESTARTS)]) }
fn requested() -> Cause { Cause::Requested("wrong prices".to_owned()) }

fn verdicts() -> impl proptest::strategy::Strategy<Value = Verdict> {
    sample::select(vec![Verdict::Within(vec![]), undecided(), Verdict::Inconclusive(nev![Gap::Coarse(RESTARTS)]), Verdict::Exceeded(nev![RESTARTS])])
}

fn events() -> impl proptest::strategy::Strategy<Value = Event> {
    let holds = option::weighted(0.3, sample::select(vec![Hold::Starting, Hold::Obstructed]));
    let looks = (option::weighted(0.9, verdicts()), holds, sample::select(vec![EVERY, EVERY * 19 / 2, TIME, WITHIN]));
    prop_oneof![
        6 => looks.prop_map(|(verdict, hold, span)| Event::Look(verdict, hold, span)),
        1 => declarations().prop_map(Event::Declaration),
        1 => Just(Event::Declaration(whole())),
        2 => Just(Event::Release),
        1 => sample::select(vec![vec![], vec!["column `email` is gone".to_owned()]]).prop_map(Event::Obstacles),
        1 => Just(Event::Undo),
        1 => Just(Event::Promotion),
    ]
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_first_release_takes_over_at_once_and_is_compared_with_nothing() -> Result<(), Box<dyn Error>> {
    let (strategy, fleet) = (strategy(&[50])?, [Workload { only: Some(Version::Candidate), ..fleet(2, 0, [("web", place(2, None, serving([1, 2]), vec![]))]) }]);
    let Next::Stage(first) = Rollout::Beginning.next(&strategy, &fleet, &[], None, None, Timestamp::UNIX_EPOCH) else { return Err("no step".into()) };
    assert_eq!((first.split(), first.next(&strategy, &fleet, &[], None, None, Timestamp::UNIX_EPOCH)), (Split::Both(Weight::WHOLE), Next::Complete));
    Ok(())
}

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
    let stable = Sample { requests: Some(vec![Traffic { outcomes: Outcomes { succeeded: 495, failed: 5, .. }, ..Traffic::default() }; 30]), restarts: None };
    let named = strategy.undecidable(&[fleet(20, 20, [("web", place(20, None, vec![], serving(0..20)))])], &[stable], EVERY);
    assert_matches!(&*named, [(weight, Some(needed))] if *weight == percent(5)? && *needed > WITHIN);
    Ok(())
}

#[property_test(config = ProptestConfig::with_cases(1_024))]
fn every_step_keeps_its_promise_and_every_course_ends_with_one_version(#[strategy = vec(events(), 0..40)] events: Vec<Event>, #[strategy = verdicts()] last: Verdict) {
    let strategy = strategy(&[25, 50]).map_err(|error| TestCaseError::fail(error.to_string()))?;
    let absent = Environment { rollout: None, program: Program { declared: whole(), replicas: vec![] }, now: Timestamp::UNIX_EPOCH, whole: None, obstacles: vec![] };
    let started = absent.looked(&strategy, None, None, EVERY)?;
    let left = events.into_iter().chain([Event::Declaration(whole())]).try_fold(started, |environment, event| environment.played(&strategy, event))?;
    let ended = (0..200).try_fold(left, |environment, _| {
        let is_asked = environment.rollout.as_ref().and_then(Rollout::pause).is_some();
        environment.played(&strategy, if is_asked { Event::Promotion } else { Event::Look(Some(last.clone()), None, TIME) })
    })?;
    prop_assert!(ended.rollout.is_none(), "{ended:?} never ends");
    prop_assert_eq!(ended.program.workload().serving(), Versions { candidate: 0, stable: ended.program.declared.desired });
}
