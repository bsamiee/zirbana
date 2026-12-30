use core::fmt;
use core::time::Duration;

use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

use crate::copies::{Split, Version, Weight, Workload};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "provisioning")]
mod procedure;
mod strategy;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REASONS]

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Why the former version returns."))]
#[serde(rename_all = "camelCase")]
pub enum Cause {
    Exceeded(#[cfg_attr(feature = "schema", schemars(with = "Vec<Measure>"))] NEVec<Measure>),
    Failed(String),
    Requested(String),
}

impl fmt::Display for Cause {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exceeded(measures) => write!(out, "above its limits: {}", measures.iter().format("; ")),
            Self::Failed(reason) => write!(out, "failed: {reason}"),
            Self::Requested(reason) => out.write_str(reason),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Whether the former version can serve again, and what prevents it."))]
#[serde(rename_all = "camelCase")]
pub enum Rollback {
    Possible,
    Blocked(#[cfg_attr(feature = "schema", schemars(with = "Vec<String>"))] NEVec<String>),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Why a step waits for a person."))]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Pause {
    Inconclusive(#[cfg_attr(feature = "schema", schemars(with = "Vec<Gap>"))] NEVec<Gap>),
    Irreversible {
        #[cfg_attr(feature = "schema", schemars(with = "Vec<Measure>"))]
        measures: NEVec<Measure>,
        #[cfg_attr(feature = "schema", schemars(with = "Vec<String>"))]
        obstacles: NEVec<String>,
    },
}

impl fmt::Display for Pause {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Inconclusive(gaps) => write!(out, "undecided: {}", gaps.iter().format("; ")),
            Self::Irreversible { measures, obstacles } => write!(out, "above its limits: {}, and the former version cannot return: {}", measures.iter().format("; "), obstacles.iter().format("; ")),
        }
    }
}

// --- [STAGES]

#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    Stage(Rollout),
    Wait { stage: Rollout, after: Option<Duration> },
    Complete,
    Undone(Cause),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
enum Direction {
    Advancing { weight: Weight, rollback: Rollback },
    Returning(Cause),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Copies and visitors move toward one split."))]
#[serde(transparent)]
pub struct Shift(Direction);

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
enum Progress {
    Comparing,
    Paused(Pause),
    Promoted,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Both versions serve at one weight and are compared."))]
#[serde(deny_unknown_fields)]
pub struct Analysis {
    weight: Weight,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    since: Timestamp,
    progress: Progress,
    rollback: Rollback,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, derive_more::From)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "How far a new version has taken over from the former one."))]
#[serde(rename_all = "camelCase")]
pub enum Rollout {
    Shift(Shift),
    Analysis(Analysis),
}

impl Rollout {
    #[must_use]
    pub fn begin<Time, Key: Ord, Id: Ord>(strategy: &Strategy<Time>, rollback: Rollback, fleet: &[Workload<Key, Id>]) -> Option<Self> {
        following(strategy, fleet, None).map(|weight| Shift(Direction::Advancing { weight, rollback }).into())
    }

    #[must_use]
    pub const fn split(&self) -> Split {
        match self {
            Self::Shift(shift) => shift.split(),
            Self::Analysis(Analysis { weight, .. }) => Split::Both(*weight),
        }
    }

    #[must_use]
    pub const fn rollback(&self) -> Option<&Rollback> {
        match self {
            Self::Shift(Shift(Direction::Advancing { rollback, .. })) | Self::Analysis(Analysis { rollback, .. }) => Some(rollback),
            Self::Shift(Shift(Direction::Returning(_))) => None,
        }
    }

    #[must_use]
    pub fn with_rollback(self, rollback: Rollback) -> Self {
        match self {
            Self::Shift(Shift(Direction::Advancing { weight, .. })) => Shift(Direction::Advancing { weight, rollback }).into(),
            Self::Analysis(analysis) => Analysis { rollback, ..analysis }.into(),
            Self::Shift(Shift(Direction::Returning(_))) => self,
        }
    }

    #[must_use]
    pub fn undo(self, cause: Cause) -> Option<Self> {
        match self {
            Self::Shift(Shift(Direction::Returning(_))) => Some(self),
            Self::Shift(Shift(Direction::Advancing { rollback, .. })) | Self::Analysis(Analysis { rollback, .. }) => match rollback {
                Rollback::Possible => Some(Shift(Direction::Returning(cause)).into()),
                Rollback::Blocked(_) => None,
            },
        }
    }

    #[must_use]
    pub fn promote(self, now: Timestamp) -> Option<Self> {
        match self {
            Self::Analysis(analysis) => Some(Analysis { progress: Progress::Promoted, ..analysis }.into()),
            Self::Shift(Shift(Direction::Advancing { weight, rollback })) if weight < Weight::WHOLE => Some(Analysis { weight, since: now, progress: Progress::Promoted, rollback }.into()),
            Self::Shift(Shift(Direction::Advancing { .. } | Direction::Returning(_))) => None,
        }
    }
}

impl Next {
    fn beyond<Time, Key: Ord, Id: Ord>(reached: Weight, rollback: Rollback, strategy: &Strategy<Time>, fleet: &[Workload<Key, Id>]) -> Self {
        following(strategy, fleet, Some(reached)).map_or(Self::Complete, |weight| Self::Stage(Shift(Direction::Advancing { weight, rollback }).into()))
    }
}

impl Shift {
    const fn split(&self) -> Split {
        match self.0 {
            Direction::Advancing { weight, .. } => Split::Both(weight),
            Direction::Returning(_) => Split::Stable,
        }
    }

    #[must_use]
    pub fn next<Time, Key: Ord, Id: Ord>(self, strategy: &Strategy<Time>, fleet: &[Workload<Key, Id>], every: Duration, now: Timestamp) -> Next {
        let is_reached = is_reached(fleet, self.split());
        let lacks_room = match self.0 {
            Direction::Advancing { .. } => fleet.iter().any(Workload::is_short),
            Direction::Returning(_) => fleet.iter().any(|workload| workload.serving().candidate > 0),
        };
        match self.0 {
            direction if !is_reached => Next::Stage(Self(direction).into()),
            direction if lacks_room => Next::Wait { stage: Self(direction).into(), after: Some(every) },
            Direction::Advancing { weight, rollback } if strategy.bake.is_some() && has_former(fleet) => Next::Stage(Analysis { weight, since: now, progress: Progress::Comparing, rollback }.into()),
            Direction::Advancing { weight, rollback } => Next::beyond(weight, rollback, strategy, fleet),
            Direction::Returning(cause) => Next::Undone(cause),
        }
    }
}

impl Analysis {
    #[must_use]
    pub const fn since(&self) -> Timestamp { self.since }

    #[must_use]
    pub const fn pause(&self) -> Option<&Pause> {
        match &self.progress {
            Progress::Paused(pause) => Some(pause),
            Progress::Comparing | Progress::Promoted => None,
        }
    }

    #[must_use]
    pub fn next<Time: Copy + Into<Duration>, Key: Ord, Id: Ord>(
        self,
        verdict: Verdict,
        rollback: Rollback,
        strategy: &Strategy<Time>,
        fleet: &[Workload<Key, Id>],
        every: Duration,
        now: Timestamp,
    ) -> Next {
        let served = Duration::try_from(now.duration_since(self.since)).unwrap_or_default();
        let left = |time: Option<Time>| time.and_then(|time| time.into().checked_sub(served)).filter(|left| !left.is_zero()).map(|left| left.min(every));
        let (least, most) = (left(strategy.bake.as_ref().map(|bake| bake.time)), left(strategy.bake.as_ref().and_then(|bake| bake.within)));
        let has_candidate = fleet.iter().any(|workload| workload.outlook(Split::Both(self.weight)).0.candidate > 0);
        let is_short = fleet.iter().any(Workload::is_short);
        let wait = |progress, rollback, after| Next::Wait { stage: Self { progress, rollback, ..self }.into(), after };
        match (self.progress, verdict, rollback) {
            (Progress::Promoted, _, rollback) if is_short => wait(Progress::Promoted, rollback, Some(every)),
            (Progress::Promoted, _, rollback) => Next::beyond(self.weight, rollback, strategy, fleet),
            (_, Verdict::Exceeded(measures), Rollback::Possible) => Next::Stage(Shift(Direction::Returning(Cause::Exceeded(measures))).into()),
            (_, Verdict::Exceeded(measures), Rollback::Blocked(obstacles)) =>
                wait(Progress::Paused(Pause::Irreversible { measures, obstacles: obstacles.clone() }), Rollback::Blocked(obstacles), None),
            (paused @ Progress::Paused(Pause::Irreversible { .. }), Verdict::Within(_) | Verdict::Inconclusive(_), rollback) => wait(paused, rollback, None),
            (_, Verdict::Within(_) | Verdict::Inconclusive(_), rollback) if is_short || !is_reached(fleet, Split::Both(self.weight)) =>
                Next::Stage(Shift(Direction::Advancing { weight: self.weight, rollback }).into()),
            (_, Verdict::Within(_) | Verdict::Inconclusive(_), rollback) if least.is_some() => wait(Progress::Comparing, rollback, least),
            (_, Verdict::Within(_), rollback) => Next::beyond(self.weight, rollback, strategy, fleet),
            (_, Verdict::Inconclusive(_), rollback) if !has_candidate => Next::beyond(self.weight, rollback, strategy, fleet),
            (_, Verdict::Inconclusive(gaps), rollback) if most.is_none() || gaps.iter().any(|gap| matches!(gap, Gap::Coarse(_))) => wait(Progress::Paused(Pause::Inconclusive(gaps)), rollback, None),
            (_, Verdict::Inconclusive(_), rollback) => wait(Progress::Comparing, rollback, most),
        }
    }
}

impl fmt::Display for Rollout {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shift(Shift(Direction::Advancing { weight, .. })) => write!(out, "advances to {weight}"),
            Self::Shift(Shift(Direction::Returning(cause))) => write!(out, "returns to the former version, {cause}"),
            Self::Analysis(Analysis { weight, since, progress, .. }) => {
                write!(out, "compares both versions at {weight} since {since}")?;
                match progress {
                    Progress::Comparing => Ok(()),
                    Progress::Paused(pause) => write!(out, ", {pause}"),
                    Progress::Promoted => out.write_str(", passed on request"),
                }
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn following<Time, Key: Ord, Id: Ord>(strategy: &Strategy<Time>, fleet: &[Workload<Key, Id>], reached: Option<Weight>) -> Option<Weight> {
    let current = reached.map_or(Split::Stable, Split::Both);
    let is_change = |weight: Weight| fleet.iter().any(|workload| workload.is_short() || workload.outlook(Split::Both(weight)) != workload.outlook(current));
    let is_step = |weight: Weight| weight == Weight::WHOLE || has_former(fleet);
    strategy.steps.weights().find(|&weight| Some(weight) > reached && is_step(weight) && is_change(weight))
}

fn is_reached<Key: Ord, Id: Ord>(fleet: &[Workload<Key, Id>], split: Split) -> bool { fleet.iter().all(|workload| workload.actions(split).is_empty()) }

fn has_former<Key, Id>(fleet: &[Workload<Key, Id>]) -> bool { fleet.iter().any(|workload| workload.only != Some(Version::Candidate)) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use strategy::{Bake, Steps, Strategy, StrategyError};
pub use zirbana_monitoring::comparison::{Gap, Limits, Measure, Sample, Share, Verdict};
