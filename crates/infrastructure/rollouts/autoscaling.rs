use core::cmp::Reverse;
use core::mem::discriminant;
use core::num::NonZero;
use core::time::Duration;

use itertools::Itertools;
use jiff::Timestamp;
use nonempty_collections::{NEVec, NonEmptyIterator};
use serde::de::Error;
use serde::{Deserialize, Deserializer, Serialize};

use crate::copies::Weight;

// --- [VALUES] --------------------------------------------------------------------------

const STABILIZATION: Duration = Duration::from_mins(5);
const TOLERANCE: f64 = 0.1;
const MOST_USED: f64 = 1.0 - TOLERANCE;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [POLICIES]

#[derive(Debug, Clone, Copy, PartialEq, thiserror::Error)]
pub enum PolicyError {
    #[error("the fewest copies are more than the most")]
    Range,
    #[error("a waiting job alone wakes a program without copies, so a range from 0 takes a target for the age of its queue")]
    Asleep,
    #[error("each measure has one target")]
    Repeated,
    #[error("the age of a queue is above zero")]
    Age,
    #[error("no copy uses more than its limit, so a target above {MOST_USED} would never ask for another one")]
    Unreachable,
    #[error("a rate of requests is above zero, and {0} is not")]
    Rate(f64),
}

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, Deserialize, Serialize, derive_more::Display, derive_more::Into)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(description = "Requests per second above zero, such as `50` or `0.2`.", extend("exclusiveMinimum" = 0)))]
#[serde(try_from = "f64", into = "f64")]
pub struct RequestRate(f64);

impl Eq for RequestRate {}

impl TryFrom<f64> for RequestRate {
    type Error = PolicyError;

    fn try_from(rate: f64) -> Result<Self, Self::Error> { (rate > 0.0 && rate.is_finite()).then_some(Self(rate)).ok_or(PolicyError::Rate(rate)) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "ScalingTarget", description = "Use of the copies of a program, and the value to keep it at."))]
#[serde(rename_all = "camelCase")]
pub enum Target<Time = Duration> {
    #[cfg_attr(feature = "schema", schemars(description = "Part of its CPU limit that a copy uses, at most 0.9."))]
    #[display("{_0} of the CPU limit per copy")]
    Cpu(Weight),
    #[cfg_attr(feature = "schema", schemars(description = "Part of its memory limit that a copy uses, at most 0.9."))]
    #[display("{_0} of the memory limit per copy")]
    Memory(Weight),
    #[cfg_attr(feature = "schema", schemars(description = "Requests per second that a copy gets."))]
    #[display("{_0} requests per second and copy")]
    Requests(RequestRate),
    #[cfg_attr(feature = "schema", schemars(description = "Age that the oldest job ready for the program may reach."))]
    #[display("the age of the oldest ready job")]
    QueueAge(Time),
}

impl<Time: Copy + Into<Duration>> Target<Time> {
    fn resolved(self) -> Target {
        match self {
            Self::Cpu(part) => Target::Cpu(part),
            Self::Memory(part) => Target::Memory(part),
            Self::Requests(rate) => Target::Requests(rate),
            Self::QueueAge(age) => Target::QueueAge(age.into()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "Autoscale", description = "Range of copies whose count follows the use of a program."))]
#[serde(rename_all = "camelCase", deny_unknown_fields, bound(serialize = "Time: Clone + Serialize"))]
pub struct Policy<Time = Duration> {
    #[cfg_attr(feature = "schema", schemars(description = "Fewest copies. With `0`, the program has no copy until a job waits for it, which takes a `queueAge` target."))]
    min: u16,
    #[cfg_attr(feature = "schema", schemars(description = "Most copies."))]
    max: NonZero<u16>,
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Vec<Target<Time>>", length(min = 1), description = "Use that the copies should have on average. The target that takes the most copies decides their count.")
    )]
    targets: NEVec<Target<Time>>,
    #[cfg_attr(feature = "schema", schemars(description = "Time for which fewer copies have to suffice before any stops. Defaults to 5 minutes. More copies start at once."))]
    #[serde(skip_serializing_if = "Option::is_none")]
    stabilization: Option<Time>,
}

impl<Time: Copy + Into<Duration>> Policy<Time> {
    pub fn new(min: u16, max: NonZero<u16>, targets: NEVec<Target<Time>>, stabilization: Option<Time>) -> Result<Self, PolicyError> {
        let ages = || targets.iter().filter_map(|&target| if let Target::QueueAge(age) = target { Some(age.into()) } else { None });
        let refusals = [
            (min > max.get(), PolicyError::Range),
            (min == 0 && ages().next().is_none(), PolicyError::Asleep),
            (!targets.iter().map(discriminant).all_unique(), PolicyError::Repeated),
            (ages().any(|age: Duration| age.is_zero()), PolicyError::Age),
            (targets.iter().any(|target| matches!(*target, Target::Cpu(part) | Target::Memory(part) if f64::from(part) > MOST_USED)), PolicyError::Unreachable),
        ];
        let refused = refusals.into_iter().find_map(|(is_refused, refusal)| is_refused.then_some(refusal));
        refused.map_or(Ok(Self { min, max, targets, stabilization }), Err)
    }

    fn resolved(&self) -> Policy {
        let targets = self.targets.nonempty_iter().map(|target| target.resolved()).collect();
        Policy { min: self.min, max: self.max, targets, stabilization: Some(self.stabilization.map_or(STABILIZATION, Into::into)) }
    }
}

impl<Time> Policy<Time> {
    #[must_use]
    pub const fn min(&self) -> u16 { self.min }

    #[must_use]
    pub const fn max(&self) -> NonZero<u16> { self.max }

    #[must_use]
    pub const fn targets(&self) -> &NEVec<Target<Time>> { &self.targets }

    fn bounded(&self, copies: usize) -> usize { copies.clamp(self.min.into(), self.max.get().into()) }
}

impl<'de, Time: Copy + Deserialize<'de> + Into<Duration>> Deserialize<'de> for Policy<Time> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Declared<Time> {
            min: u16,
            max: NonZero<u16>,
            targets: NEVec<Target<Time>>,
            stabilization: Option<Time>,
        }
        let Declared { min, max, targets, stabilization } = Declared::deserialize(deserializer)?;
        Self::new(min, max, targets, stabilization).map_err(D::Error::custom)
    }
}

// --- [READINGS]

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Load {
    pub serving: usize,
    pub cpu: Option<Vec<f64>> = None,
    pub memory: Option<Vec<f64>> = None,
    pub requests: Option<Requests> = None,
    pub queues: Option<Vec<Backlog>> = None,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Requests {
    pub per_second: f64,
    pub is_complete: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Backlog {
    pub ready: u64 = 0,
    pub leased: u64 = 0,
    pub arrivals_per_second: f64 = 0.0,
    pub oldest_ready: Option<Duration> = None,
    pub next_ready: Option<Duration> = None,
    pub worker: Option<Worker> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Worker {
    pub slots: NonZero<u16>,
    pub attempt: Duration,
}

#[derive(Clone, Copy)]
struct Estimate {
    least: f64,
    most: f64,
}

#[derive(Clone, Copy)]
struct Need {
    copies: usize,
    is_whole: bool,
}

// --- [COUNTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "DesiredCopies", description = "Number of copies that should serve, since when and why."))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[display("{copies} copies since {since} for {cause}")]
pub struct Desired {
    pub copies: usize,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub since: Timestamp,
    pub cause: Cause,
}

impl Desired {
    const fn changed(self, next: Self) -> Self { if next.copies == self.copies { self } else { next } }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "ScalingCause"))]
#[serde(rename_all = "camelCase")]
pub enum Cause {
    #[display("the declared number")]
    Declared,
    #[display("{_0}")]
    Target(Target),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Autoscaler {
    policy: Policy,
    desired: Desired,
    recommendations: Vec<Desired>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Autoscaler {
    #[must_use]
    pub fn new<Time: Copy + Into<Duration>>(policy: &Policy<Time>, recorded: Option<Desired>, serving: usize, now: Timestamp) -> Self {
        let recorded = recorded.unwrap_or(Desired { copies: serving, since: now, cause: Cause::Declared });
        let desired = recorded.changed(Desired { copies: policy.bounded(recorded.copies), since: now, cause: Cause::Declared });
        Self { policy: policy.resolved(), desired, recommendations: vec![Desired { since: now, ..desired }] }
    }

    #[must_use]
    pub const fn desired(&self) -> Desired { self.desired }

    #[must_use]
    pub fn advance(self, load: &Load, now: Timestamp) -> Self {
        let Self { policy, desired, recommendations } = self;
        let needs = policy.targets.iter().map(|&target| (target, load.need(target, desired.copies))).collect_vec();
        let may_fall = needs.iter().all(|(_, need)| need.is_some_and(|need| need.is_whole));
        let needs = needs.into_iter().filter_map(|(target, need)| Some(Desired { copies: policy.bounded(need?.copies), since: now, cause: Cause::Target(target) }));
        let needed = needs.min_by_key(|need| Reverse(need.copies));
        let oldest = now.saturating_sub(policy.stabilization.unwrap_or(STABILIZATION)).unwrap_or(Timestamp::MIN);
        let larger = recommendations.into_iter().filter(|former| former.since > oldest && needed.is_none_or(|needed| former.copies > needed.copies));
        let recommendations = larger.chain(needed).collect_vec();
        let largest = recommendations.first().copied().filter(|largest| may_fall || largest.copies > desired.copies).unwrap_or(desired);
        Self { policy, desired: desired.changed(Desired { since: now, ..largest }), recommendations }
    }
}

// --- [NEEDS]

impl Load {
    fn need(&self, target: Target, desired: usize) -> Option<Need> {
        match target {
            Target::QueueAge(age) => Some(Need { copies: self.queues.as_ref()?.iter().map(|backlog| backlog.copies(age, self.serving)).max().unwrap_or_default(), is_whole: true }),
            Target::Cpu(_) | Target::Memory(_) | Target::Requests(_) if desired == 0 => Some(Need { copies: 0, is_whole: true }),
            Target::Cpu(part) => self.utilized(self.cpu.as_deref()?, part.into(), 1.0, desired),
            Target::Memory(part) => self.utilized(self.memory.as_deref()?, part.into(), self.duplication(desired), desired),
            Target::Requests(RequestRate(rate)) => {
                let Requests { per_second, is_complete } = self.requests?;
                let least = per_second / rate;
                Some(Estimate { least, most: if is_complete && self.serving > 0 { least } else { f64::INFINITY } }.settled(desired))
            }
        }
    }

    #[expect(clippy::cast_precision_loss, reason = "Copies are counted in thousands at most")]
    fn duplication(&self, desired: usize) -> f64 { (self.serving as f64 / desired as f64).max(1.0) }

    #[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, clippy::cast_sign_loss, reason = "Copies are counted in thousands at most")]
    fn utilized(&self, readings: &[f64], part: f64, duplication: f64, desired: usize) -> Option<Need> {
        let (used, read) = (readings.iter().sum::<f64>(), readings.len() as f64);
        let unread = self.serving.saturating_sub(readings.len()) as f64;
        let need = Estimate { least: used / part / duplication, most: (used + unread) / part / duplication }.settled(desired);
        let is_exhausted = used >= read * MOST_USED && used / part > read;
        let doubled = if is_exhausted { desired.max((2.0 * read / duplication).ceil() as usize) } else { 0 };
        (!readings.is_empty()).then_some(Need { copies: need.copies.max(doubled), ..need })
    }
}

impl Backlog {
    #[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, clippy::cast_sign_loss, reason = "Copies are counted in thousands at most")]
    fn copies(&self, age: Duration, serving: usize) -> usize {
        let (jobs, seconds) = (self.ready.saturating_add(self.leased) as f64, age.as_secs_f64());
        let slots = self.worker.map_or(1, |worker| worker.slots.get().into());
        let working = match self.worker {
            Some(Worker { attempt, .. }) if !attempt.is_zero() => {
                let started = ((self.ready as f64 / seconds + self.arrivals_per_second) * attempt.as_secs_f64() / slots as f64).ceil() as usize;
                started.max(self.leased.div_ceil(slots) as usize)
            }
            Some(_) | None if self.oldest_ready.is_some_and(|oldest| oldest > age) => 2 * serving,
            Some(_) | None => serving,
        };
        let expected = self.arrivals_per_second.mul_add(seconds, jobs).floor() as u64;
        let is_awaited = self.next_ready.is_some_and(|next| next <= age);
        working.max(1).min(expected.div_ceil(slots) as usize).max(is_awaited.into())
    }
}

impl Estimate {
    #[expect(clippy::cast_possible_truncation, clippy::cast_precision_loss, clippy::cast_sign_loss, reason = "Copies are counted in thousands at most")]
    fn settled(self, desired: usize) -> Need {
        let [short, ample] = [1.0 + TOLERANCE, 1.0 - TOLERANCE].map(|factor| desired as f64 * factor);
        let (copies, is_whole) = match self {
            Self { least, .. } if least > short => (least.ceil() as usize, true),
            Self { most, .. } if most < ample => (most.ceil() as usize, true),
            Self { least, .. } if least >= ample => (desired, true),
            Self { least, .. } => (least.ceil() as usize, false),
        };
        Need { copies, is_whole }
    }
}
