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
enum Progress {
    Comparing,
    Paused(Pause),
    Promoted,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Both versions serve at the weight of a step and are compared."))]
#[serde(deny_unknown_fields)]
pub struct Analysis {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    since: Timestamp,
    progress: Progress,
}

impl Analysis {
    pub const fn since(&self) -> Timestamp { self.since }

    pub const fn pause(&self) -> Option<&Pause> {
        match &self.progress {
            Progress::Paused(pause) => Some(pause),
            Progress::Comparing | Progress::Promoted => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "How far a new version has taken over from the former one."))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Rollout {
    Advancing {
        weight: Weight,
        rollback: Rollback,
        #[serde(skip_serializing_if = "Option::is_none")]
        analysis: Option<Analysis>,
    },
    Returning(Cause),
}

impl Rollout {
    pub fn begin<Time, Key: Ord, Id: Ord>(strategy: &Strategy<Time>, rollback: Rollback, fleet: &[Workload<Key, Id>]) -> Option<Self> {
        following(strategy, fleet, None).map(|weight| Self::Advancing { weight, rollback, analysis: None })
    }

    pub const fn split(&self) -> Split {
        match self {
            Self::Advancing { weight, .. } => Split::Both(*weight),
            Self::Returning(_) => Split::Stable,
        }
    }

    pub const fn analysis(&self) -> Option<&Analysis> { if let Self::Advancing { analysis: Some(analysis), .. } = self { Some(analysis) } else { None } }

    pub const fn rollback(&self) -> Option<&Rollback> { if let Self::Advancing { rollback, .. } = self { Some(rollback) } else { None } }

    pub fn with_rollback(self, rollback: Rollback) -> Self {
        match self {
            Self::Advancing { weight, analysis, .. } => Self::Advancing { weight, rollback, analysis },
            Self::Returning(_) => self,
        }
    }

    pub fn undo(self, cause: Cause) -> Option<Self> {
        match self {
            Self::Advancing { rollback: Rollback::Possible, .. } => Some(Self::Returning(cause)),
            Self::Advancing { rollback: Rollback::Blocked(_), .. } => None,
            Self::Returning(_) => Some(self),
        }
    }

    pub fn promote(self, now: Timestamp) -> Option<Self> {
        match self {
            Self::Advancing { weight, rollback, analysis } if analysis.is_some() || weight < Weight::WHOLE => {
                let since = analysis.map_or(now, |analysis| analysis.since);
                Some(Self::Advancing { weight, rollback, analysis: Some(Analysis { since, progress: Progress::Promoted }) })
            }
            Self::Advancing { .. } | Self::Returning(_) => None,
        }
    }

    pub fn next<Time: Copy + Into<Duration>, Key: Ord, Id: Ord>(self, verdict: Option<Verdict>, strategy: &Strategy<Time>, fleet: &[Workload<Key, Id>], every: Duration, now: Timestamp) -> Next {
        let split = self.split();
        let (is_reached, is_short) = (fleet.iter().all(|workload| workload.is_reached(split)), fleet.iter().any(Workload::is_short));
        let beyond = |reached: Weight, rollback| {
            let following = following(strategy, fleet, Some(reached));
            following.map_or(Next::Complete, |weight| Next::Stage(Self::Advancing { weight, rollback, analysis: None }))
        };
        match self {
            Self::Advancing { weight, rollback, analysis: Some(Analysis { since, progress }) } => {
                let served = Duration::try_from(now.duration_since(since)).unwrap_or_default();
                let left = |time: Option<Time>| time.and_then(|time| time.into().checked_sub(served)).filter(|left| !left.is_zero()).map(|left| left.min(every));
                let (least, most) = (left(strategy.bake.as_ref().map(|bake| bake.time)), left(strategy.bake.as_ref().and_then(|bake| bake.within)));
                let has_candidate = fleet.iter().any(|workload| workload.outlook(split).0.candidate > 0);
                let wait = |progress, rollback, after| Next::Wait { stage: Self::Advancing { weight, rollback, analysis: Some(Analysis { since, progress }) }, after };
                match (progress, verdict, rollback) {
                    (Progress::Promoted, _, rollback) if is_short => wait(Progress::Promoted, rollback, Some(every)),
                    (Progress::Promoted, _, rollback) => beyond(weight, rollback),
                    (_, Some(Verdict::Exceeded(measures)), Rollback::Possible) => Next::Stage(Self::Returning(Cause::Exceeded(measures))),
                    (_, Some(Verdict::Exceeded(measures)), Rollback::Blocked(obstacles)) =>
                        wait(Progress::Paused(Pause::Irreversible { measures, obstacles: obstacles.clone() }), Rollback::Blocked(obstacles), None),
                    (paused @ Progress::Paused(Pause::Irreversible { .. }), Some(Verdict::Within(_) | Verdict::Inconclusive(_)) | None, rollback) => wait(paused, rollback, None),
                    (_, _, rollback) if is_short || !is_reached => Next::Stage(Self::Advancing { weight, rollback, analysis: None }),
                    (_, _, rollback) if least.is_some() => wait(Progress::Comparing, rollback, least),
                    (_, Some(Verdict::Within(_)), rollback) => beyond(weight, rollback),
                    (_, Some(Verdict::Inconclusive(_)), rollback) if !has_candidate => beyond(weight, rollback),
                    (_, Some(Verdict::Inconclusive(gaps)), rollback) if most.is_none() || gaps.iter().any(|gap| matches!(gap, Gap::Coarse(_))) =>
                        wait(Progress::Paused(Pause::Inconclusive(gaps)), rollback, None),
                    (_, Some(Verdict::Inconclusive(_)), rollback) => wait(Progress::Comparing, rollback, most),
                    (progress, None, rollback) => wait(progress, rollback, Some(every)),
                }
            }
            moving @ (Self::Advancing { .. } | Self::Returning(_)) if !is_reached => Next::Stage(moving),
            moving @ Self::Advancing { .. } if is_short => Next::Wait { stage: moving, after: Some(every) },
            Self::Advancing { weight, rollback, analysis: None } if strategy.bake.is_some() && has_former(fleet) =>
                Next::Stage(Self::Advancing { weight, rollback, analysis: Some(Analysis { since: now, progress: Progress::Comparing }) }),
            Self::Advancing { weight, rollback, analysis: None } => beyond(weight, rollback),
            moving @ Self::Returning(_) if fleet.iter().any(|workload| workload.serving().candidate > 0) => Next::Wait { stage: moving, after: Some(every) },
            Self::Returning(cause) => Next::Undone(cause),
        }
    }
}

impl fmt::Display for Rollout {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Advancing { weight, analysis: None, .. } => write!(out, "advances to {weight}"),
            Self::Advancing { weight, analysis: Some(Analysis { since, progress }), .. } => {
                write!(out, "compares both versions at {weight} since {since}")?;
                match progress {
                    Progress::Comparing => Ok(()),
                    Progress::Paused(pause) => write!(out, ", {pause}"),
                    Progress::Promoted => out.write_str(", passed on request"),
                }
            }
            Self::Returning(cause) => write!(out, "returns to the former version, {cause}"),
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

fn has_former<Key, Id>(fleet: &[Workload<Key, Id>]) -> bool { fleet.iter().any(|workload| workload.only != Some(Version::Candidate)) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use strategy::{Bake, Steps, Strategy, StrategyError};
pub use zirbana_monitoring::comparison::{Gap, Limits, Measure, Sample, Share, Verdict};
