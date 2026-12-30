use core::num::NonZero;
use core::time::Duration;
use core::{fmt, iter};
use std::collections::{BTreeMap, BTreeSet};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(transparent)]
pub struct StoreTime(#[cfg_attr(feature = "schema", schemars(with = "String"))] pub Timestamp);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Attempt {
    Answered { boot: Option<Uuid> },
    Failed,
}

// --- [OBSERVATIONS]

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Round<Subject: Ord> {
    pub subjects: BTreeSet<Subject>,
    pub attempts: BTreeMap<Subject, Attempt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observations<Subject: Ord> {
    attempts: BTreeMap<Subject, Attempt>,
    history: BTreeMap<Subject, History>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    first: StoreTime,
    answered: Option<(StoreTime, Option<Uuid>)>,
}

impl History {
    fn following(former: Option<Self>, received: StoreTime, attempt: Attempt) -> Self {
        let Self { first, answered } = former.unwrap_or(Self { first: received, answered: None });
        match attempt {
            Attempt::Answered { boot } => Self { first, answered: Some((received, boot)) },
            Attempt::Failed => Self { first, answered },
        }
    }
}

impl<Subject: Ord> Default for Observations<Subject> {
    fn default() -> Self { Self { attempts: BTreeMap::new(), history: BTreeMap::new() } }
}

impl<Subject: Ord + Clone> Observations<Subject> {
    #[must_use]
    pub fn following(previous: Option<(StoreTime, Self)>, round: Option<Round<Subject>>) -> Self {
        let history = previous.map_or_else(BTreeMap::new, |(received, Self { attempts, history })| {
            let latest = attempts.into_iter().map(|(subject, attempt)| (subject.clone(), History::following(history.get(&subject).copied(), received, attempt))).collect::<Vec<_>>();
            history.into_iter().chain(latest).collect()
        });
        match round {
            None => Self { attempts: BTreeMap::new(), history },
            Some(Round { subjects, attempts }) => Self { attempts, history: history.into_iter().filter(|(subject, _)| subjects.contains(subject)).collect() },
        }
    }

    pub fn narrowed<Narrow: Ord>(&self, read: impl Fn(&Subject) -> Option<Narrow>) -> Observations<Narrow> {
        Observations {
            attempts: self.attempts.iter().filter_map(|(subject, attempt)| Some((read(subject)?, *attempt))).collect(),
            history: self.history.iter().filter_map(|(subject, history)| Some((read(subject)?, *history))).collect(),
        }
    }
}

// --- [VERDICTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Contact<Location: Ord, Subject> {
    Reachable { boot: Option<Uuid>, at: StoreTime, missed_by: BTreeSet<Location> },
    Silent { since: StoreTime, observers: NonZero<usize>, of: NonZero<usize> },
    Unknown { reason: Unobserved<Subject> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "camelCase")]
pub enum Unobserved<Subject> {
    #[display("no location that is heard has looked at it")]
    Unwatched,
    #[display("the locations that looked at it reach nothing themselves")]
    Isolated,
    #[display("the way to it leads through {_0}, which does not answer")]
    Behind(Subject),
}

impl<Location: Ord + fmt::Display, Subject: fmt::Display> fmt::Display for Contact<Location, Subject> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Reachable { at, missed_by, .. } => {
                write!(out, "reachable at {at}")?;
                missed_by.iter().try_for_each(|location| write!(out, ", missed by {location}"))
            }
            Self::Silent { since, observers, of } => write!(out, "silent since {since}, seen from {observers} of {of} locations"),
            Self::Unknown { reason } => write!(out, "unknown, as {reason}"),
        }
    }
}

// --- [LOCATIONS]

#[derive(Debug, Clone)]
pub struct Locations<Location, Subject> {
    pub enrolled: BTreeMap<Location, Option<Subject>>,
    pub gateways: BTreeMap<Subject, Subject>,
    pub fresh_for: Duration,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Location: Ord + Clone, Subject: Ord + Clone> Locations<Location, Subject> {
    #[must_use]
    pub fn contacts(&self, records: &BTreeMap<Location, (StoreTime, Observations<Subject>)>, now: StoreTime) -> BTreeMap<Subject, Contact<Location, Subject>> {
        let records = records.iter().filter_map(|(location, (received, observations))| Some((location, self.enrolled.get(location)?.as_ref(), *received, observations))).collect::<Vec<_>>();
        let subjects = records.iter().flat_map(|(_, own, _, observations)| observations.attempts.keys().chain(observations.history.keys()).chain(*own)).collect::<BTreeSet<_>>();
        let observed = subjects.into_iter().map(|subject| (subject, self.observe(subject, &records, now))).collect::<BTreeMap<_, _>>();
        let is_reachable = |subject: &Subject| matches!(observed.get(subject), Some(Contact::Reachable { .. }));
        let judged = observed.iter().map(|(&subject, contact)| {
            let gateways = iter::successors(self.gateways.get(subject), |gateway| self.gateways.get(*gateway)).take(self.gateways.len());
            let closed = gateways.filter(|_| !is_reachable(subject)).find(|gateway| !is_reachable(gateway));
            (subject.clone(), closed.map_or_else(|| contact.clone(), |gateway| Contact::Unknown { reason: Unobserved::Behind(gateway.clone()) }))
        });
        judged.collect()
    }

    fn observe(&self, subject: &Subject, records: &[(&Location, Option<&Subject>, StoreTime, &Observations<Subject>)], now: StoreTime) -> Contact<Location, Subject> {
        let is_fresh = |at: StoreTime| now.0.duration_since(at.0).unsigned_abs() <= self.fresh_for;
        let attempt = |own: Option<&Subject>, observations: &Observations<Subject>| {
            let stated = observations.attempts.get(subject).copied();
            stated.or_else(|| (own == Some(subject)).then_some(Attempt::Answered { boot: None }))
        };
        let histories = records.iter().filter_map(|&(_, own, received, observations)| {
            let former = observations.history.get(subject).copied();
            attempt(own, observations).map(|attempt| History::following(former, received, attempt)).or(former)
        });
        let (first, answered) = (histories.clone().map(|history| history.first).min(), histories.filter_map(|history| history.answered).max());
        let missing = records.iter().filter(|(_, own, received, observations)| is_fresh(*received) && attempt(*own, observations) == Some(Attempt::Failed)).collect::<Vec<_>>();
        let has_contact = |own: Option<&Subject>, observations: &Observations<Subject>| observations.attempts.iter().any(|(other, attempt)| own != Some(other) && *attempt != Attempt::Failed);
        let observers = missing.iter().filter(|(_, own, _, observations)| has_contact(*own, observations)).map(|(location, ..)| Location::clone(location)).collect::<BTreeSet<_>>();
        let since = answered.map(|(at, _)| at).or(first);
        match (answered.filter(|(at, _)| is_fresh(*at)), since, NonZero::new(observers.len()), NonZero::new(self.enrolled.len())) {
            (Some((at, boot)), ..) => Contact::Reachable { boot, at, missed_by: observers },
            (None, Some(since), Some(observers), Some(of)) => Contact::Silent { since, observers, of },
            (None, ..) => Contact::Unknown { reason: if missing.is_empty() { Unobserved::Unwatched } else { Unobserved::Isolated } },
        }
    }
}
