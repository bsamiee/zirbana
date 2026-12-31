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
#[expect(clippy::same_name_method, reason = "serde gives the functions of a `remote` type the names of its traits' methods")]
mod strategy;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REASONS]

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
#[schemars(description = "Why the former version returns.")]
#[serde(rename_all = "camelCase")]
pub enum Cause {
    Exceeded(#[schemars(with = "Vec<Measure>")] NEVec<Measure>),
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, schemars::JsonSchema)]
#[schemars(description = "Whether the former version can serve again, and what prevents it.")]
#[serde(rename_all = "camelCase")]
pub enum Rollback {
    Possible,
    Blocked(#[schemars(with = "Vec<String>")] NEVec<String>),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
#[schemars(description = "Why a step waits for a person.")]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Pause {
    Inconclusive(#[schemars(with = "Vec<Gap>")] NEVec<Gap>),
    Irreversible {
        #[schemars(with = "Vec<Measure>")]
        measures: NEVec<Measure>,
        #[schemars(with = "Vec<String>")]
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    Starting,
    Obstructed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Until {
    Change,
    Time(Duration),
    Person,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Next {
    Stage(Rollout),
    Wait { stage: Rollout, until: Until },
    Complete,
    Undone(Cause),
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
#[schemars(description = "What a step does at its weight: its copies change, both versions are compared, or it passes on request.")]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Progress {
    Shifting,
    Comparing {
        #[schemars(with = "String")]
        since: Timestamp,
        #[serde(skip_serializing_if = "Option::is_none")]
        pause: Option<Pause>,
    },
    Promoted,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize, schemars::JsonSchema)]
#[schemars(description = "How far a new version has taken over from the former one.")]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub enum Rollout {
    Advancing { weight: Weight, rollback: Rollback, progress: Progress },
    Returning(Cause),
}

impl Rollout {
    pub fn begin<'fleet, Time, Key: Ord + 'fleet, Id: Ord + 'fleet>(strategy: &Strategy<Time>, rollback: Rollback, fleet: impl IntoIterator<Item = &'fleet Workload<Key, Id>>) -> Option<Self> {
        strategy.weights(fleet).first().map(|&weight| Self::Advancing { weight, rollback, progress: Progress::Shifting })
    }

    pub const fn split(&self) -> Split {
        match self {
            Self::Advancing { weight, .. } => Split::Both(*weight),
            Self::Returning(_) => Split::Stable,
        }
    }

    pub const fn since(&self) -> Option<Timestamp> { if let Self::Advancing { progress: Progress::Comparing { since, .. }, .. } = self { Some(*since) } else { None } }

    pub const fn pause(&self) -> Option<&Pause> { if let Self::Advancing { progress: Progress::Comparing { pause: Some(pause), .. }, .. } = self { Some(pause) } else { None } }

    pub const fn rollback(&self) -> Option<&Rollback> { if let Self::Advancing { rollback, .. } = self { Some(rollback) } else { None } }

    pub fn with_rollback(self, rollback: Rollback) -> Self {
        match self {
            Self::Advancing { weight, progress, .. } => Self::Advancing { weight, rollback, progress },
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

    pub fn promote(self) -> Option<Self> {
        match self {
            Self::Advancing { weight, progress: Progress::Shifting, .. } if weight == Weight::WHOLE => None,
            Self::Advancing { weight, rollback, .. } => Some(Self::Advancing { weight, rollback, progress: Progress::Promoted }),
            Self::Returning(_) => None,
        }
    }

    pub fn next<'fleet, Time: Copy + Into<Duration>, Key: Ord + 'fleet, Id: Ord + 'fleet>(
        self,
        strategy: &Strategy<Time>,
        fleet: impl IntoIterator<Item = &'fleet Workload<Key, Id>>,
        hold: Option<Hold>,
        verdict: Option<Verdict>,
        now: Timestamp,
    ) -> Next {
        let (split, fleet) = (self.split(), fleet.into_iter().collect_vec());
        let (is_reached, is_short) = (fleet.iter().all(|workload| workload.is_reached(split)), fleet.iter().any(|workload| workload.is_short()));
        let Self::Advancing { weight, rollback, progress } = self else {
            let is_over = is_reached && fleet.iter().all(|workload| workload.serving().candidate == 0);
            return if is_over && let Self::Returning(cause) = self { Next::Undone(cause) } else { Next::Wait { stage: self, until: Until::Change } };
        };
        let wait = |progress: Progress, until: Until| Next::Wait { stage: Self::Advancing { weight, rollback: rollback.clone(), progress }, until };
        let next = |weight: Weight| Next::Stage(Self::Advancing { weight, rollback: rollback.clone(), progress: Progress::Shifting });
        let is_held = is_short || hold.is_some();
        let pass = |progress: Progress| if is_held { wait(progress, Until::Change) } else { strategy.following(split, &fleet).first().copied().map_or(Next::Complete, next) };
        match (progress, verdict, &rollback) {
            (Progress::Promoted, ..) => pass(Progress::Promoted),
            (Progress::Shifting, ..) if !is_reached || is_held => wait(Progress::Shifting, Until::Change),
            (Progress::Shifting, ..) if strategy.bake.is_some() && has_former(&fleet) =>
                Next::Stage(Self::Advancing { weight, rollback: rollback.clone(), progress: Progress::Comparing { since: now, pause: None } }),
            (Progress::Shifting, ..) => pass(Progress::Shifting),
            (Progress::Comparing { .. }, Some(Verdict::Exceeded(measures)), Rollback::Possible) => Next::Stage(Self::Returning(Cause::Exceeded(measures))),
            (Progress::Comparing { since, .. }, Some(Verdict::Exceeded(measures)), Rollback::Blocked(obstacles)) => {
                let pause = Pause::Irreversible { measures, obstacles: obstacles.clone() };
                wait(Progress::Comparing { since, pause: Some(pause) }, Until::Person)
            }
            (Progress::Comparing { since, pause: pause @ Some(Pause::Irreversible { .. }) }, ..) => wait(Progress::Comparing { since, pause }, Until::Person),
            (Progress::Comparing { since, pause }, ..) if !is_reached || is_short => {
                let is_starting = hold == Some(Hold::Starting);
                wait(if is_starting { Progress::Comparing { since, pause } } else { Progress::Shifting }, Until::Change)
            }
            (Progress::Comparing { since, pause }, verdict, _) => {
                let served = Duration::try_from(now.duration_since(since)).unwrap_or_default();
                let left = |time: &Time| (*time).into().checked_sub(served).filter(|left| !left.is_zero());
                let has_candidate = || fleet.iter().any(|workload| workload.outlook(split).copies.candidate > 0);
                match (strategy.bake.as_ref().and_then(|bake| left(bake.time())), verdict) {
                    (Some(least), _) => wait(Progress::Comparing { since, pause: None }, Until::Time(least)),
                    (None, None) => wait(Progress::Comparing { since, pause }, Until::Change),
                    (None, Some(Verdict::Inconclusive(gaps))) if has_candidate() => {
                        let is_coarse = gaps.iter().any(|gap| matches!(gap, Gap::Coarse(_)));
                        match strategy.bake.as_ref().filter(|_| !is_coarse).and_then(|bake| left(bake.within())) {
                            Some(most) => wait(Progress::Comparing { since, pause: None }, Until::Time(most)),
                            None => wait(Progress::Comparing { since, pause: Some(Pause::Inconclusive(gaps)) }, Until::Person),
                        }
                    }
                    (None, Some(Verdict::Within(_) | Verdict::Inconclusive(_) | Verdict::Exceeded(_))) => pass(Progress::Comparing { since, pause }),
                }
            }
        }
    }
}

impl fmt::Display for Rollout {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Advancing { weight, progress: Progress::Shifting, .. } => write!(out, "advances to {weight}"),
            Self::Advancing { weight, progress: Progress::Promoted, .. } => write!(out, "passes {weight} on request"),
            Self::Advancing { weight, progress: Progress::Comparing { since, pause }, .. } => {
                write!(out, "compares both versions at {weight} since {since}")?;
                pause.iter().try_for_each(|pause| write!(out, ", {pause}"))
            }
            Self::Returning(cause) => write!(out, "returns to the former version, {cause}"),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn has_former<Key, Id>(fleet: &[&Workload<Key, Id>]) -> bool { fleet.iter().any(|workload| workload.only != Some(Version::Candidate)) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use strategy::{Bake, Steps, Strategy, StrategyError};
pub use zirbana_monitoring::comparison::{Gap, Limits, Measure, Sample, Share, Verdict};
