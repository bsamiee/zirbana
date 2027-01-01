use core::fmt;
use core::time::Duration;

use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::NEVec;
use serde::{Deserialize, Serialize};

use crate::copies::{Split, Weight, Workload};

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
    Beginning,
    Advancing { weight: Weight, progress: Progress },
    Returning(Cause),
}

impl Rollout {
    pub const fn split(&self) -> Split {
        match self {
            Self::Advancing { weight, .. } => Split::Both(*weight),
            Self::Beginning | Self::Returning(_) => Split::Stable,
        }
    }

    pub const fn since(&self) -> Option<Timestamp> { if let Self::Advancing { progress: Progress::Comparing { since, .. }, .. } = self { Some(*since) } else { None } }
    pub const fn pause(&self) -> Option<&Pause> { if let Self::Advancing { progress: Progress::Comparing { pause: Some(pause), .. }, .. } = self { Some(pause) } else { None } }

    pub fn undo(self, cause: Cause, obstacles: &[String]) -> Option<Self> {
        match self {
            Self::Advancing { .. } if !obstacles.is_empty() => None,
            Self::Beginning | Self::Advancing { .. } => Some(Self::Returning(cause)),
            Self::Returning(_) => Some(self),
        }
    }

    pub fn promote(self) -> Option<Self> {
        match self {
            Self::Advancing { weight, progress: Progress::Shifting } if weight == Weight::WHOLE => None,
            Self::Advancing { weight, .. } => Some(Self::Advancing { weight, progress: Progress::Promoted }),
            Self::Beginning | Self::Returning(_) => None,
        }
    }

    pub fn next<'fleet, Time: Copy + Into<Duration>, Key: Ord + 'fleet, Id: Ord + 'fleet>(
        self,
        strategy: &Strategy<Time>,
        fleet: impl IntoIterator<Item = &'fleet Workload<Key, Id>>,
        obstacles: &[String],
        hold: Option<Hold>,
        verdict: Option<Verdict>,
        now: Timestamp,
    ) -> Next {
        let (split, fleet) = (self.split(), fleet.into_iter().collect_vec());
        let (is_reached, is_short) = (fleet.iter().all(|workload| workload.is_reached(split)), fleet.iter().any(|workload| workload.is_short()));
        let following = || strategy.following(split, &fleet).first().map_or(Next::Complete, |&weight| Next::Stage(Self::Advancing { weight, progress: Progress::Shifting }));
        let (weight, progress) = match self {
            Self::Advancing { weight, progress } => (weight, progress),
            Self::Beginning => return following(),
            Self::Returning(cause) if is_reached && fleet.iter().all(|workload| workload.serving().candidate == 0) => return Next::Undone(cause),
            Self::Returning(_) => return Next::Wait { stage: self, until: Until::Change },
        };
        let wait = |progress: Progress, until: Until| Next::Wait { stage: Self::Advancing { weight, progress }, until };
        let is_held = is_short || hold.is_some();
        let pass = |progress: Progress| if is_held { wait(progress, Until::Change) } else { following() };
        match (progress, verdict) {
            (Progress::Promoted, ..) => pass(Progress::Promoted),
            (Progress::Shifting, ..) if !is_reached || is_held => wait(Progress::Shifting, Until::Change),
            (Progress::Shifting, ..) if strategy.bake.is_some() && fleet.iter().any(|workload| workload.has_former()) =>
                Next::Stage(Self::Advancing { weight, progress: Progress::Comparing { since: now, pause: None } }),
            (Progress::Shifting, ..) => pass(Progress::Shifting),
            (Progress::Comparing { since, .. }, Some(Verdict::Exceeded(measures))) => match NEVec::try_from_vec(obstacles.to_vec()) {
                Some(obstacles) => wait(Progress::Comparing { since, pause: Some(Pause::Irreversible { measures, obstacles }) }, Until::Person),
                None => Next::Stage(Self::Returning(Cause::Exceeded(measures))),
            },
            (Progress::Comparing { since, pause: pause @ Some(Pause::Irreversible { .. }) }, ..) => wait(Progress::Comparing { since, pause }, Until::Person),
            (Progress::Comparing { since, pause }, ..) if !is_reached || is_short => {
                let is_starting = hold == Some(Hold::Starting);
                wait(if is_starting { Progress::Comparing { since, pause } } else { Progress::Shifting }, Until::Change)
            }
            (Progress::Comparing { since, pause }, verdict) => {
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
            Self::Beginning => out.write_str("begins"),
            Self::Advancing { weight, progress: Progress::Shifting } => write!(out, "advances to {weight}"),
            Self::Advancing { weight, progress: Progress::Promoted } => write!(out, "passes {weight} on request"),
            Self::Advancing { weight, progress: Progress::Comparing { since, pause } } => {
                write!(out, "compares both versions at {weight} since {since}")?;
                pause.iter().try_for_each(|pause| write!(out, ", {pause}"))
            }
            Self::Returning(cause) => write!(out, "returns to the former version, {cause}"),
        }
    }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use zirbana_monitoring::comparison::{Gap, Limits, Measure, Sample, Share, Verdict};

pub use crate::strategy::{Bake, Steps, Strategy, StrategyError};
