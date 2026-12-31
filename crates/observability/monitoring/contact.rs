use core::hash::Hash;
use core::{fmt, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    attempt: Option<Attempt>,
    first: Option<StoreTime>,
    answered: Option<(StoreTime, Option<Uuid>)>,
}

impl Observation {
    fn received(self, at: StoreTime) -> Self {
        let answered = self.attempt.and_then(|attempt| if let Attempt::Answered { boot } = attempt { Some((at, boot)) } else { None });
        Self { attempt: None, first: self.first.or_else(|| self.attempt.map(|_| at)), answered: answered.or(self.answered) }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Observations<Subject: Ord>(BTreeMap<Subject, Observation>);

impl<Subject: Ord> Observations<Subject> {
    pub fn following(previous: Option<(StoreTime, Self)>, round: Option<BTreeMap<Subject, Option<Attempt>>>) -> Self {
        let former = previous.into_iter().flat_map(|(at, Self(observations))| observations.into_iter().map(move |(subject, observation)| (subject, observation.received(at))));
        let former = former.collect::<BTreeMap<_, _>>();
        let Some(round) = round else { return Self(former) };
        let observations = round.into_iter().map(|(subject, attempt)| {
            let observation = Observation { attempt, ..former.get(&subject).copied().unwrap_or_default() };
            (subject, observation)
        });
        Self(observations.collect())
    }

    pub fn narrowed<Narrow: Ord>(&self, read: impl Fn(&Subject) -> Option<Narrow>) -> Observations<Narrow> {
        Observations(self.0.iter().filter_map(|(subject, observation)| Some((read(subject)?, *observation))).collect())
    }
}

// --- [VERDICTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Contact<Location: Ord, Subject> {
    Reachable { boot: Option<Uuid>, at: StoreTime, missed_by: BTreeSet<Location> },
    Silent(Silence),
    Unknown { reason: Unobserved<Subject> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema), schemars(rename = "ContactSilence"))]
#[display("silent since {since}, seen from {observers} of {of} locations")]
pub struct Silence {
    pub since: StoreTime,
    pub observers: NonZero<usize>,
    pub of: NonZero<usize>,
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
            Self::Silent(silence) => write!(out, "{silence}"),
            Self::Unknown { reason } => write!(out, "unknown, as {reason}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Doubt<Subject> {
    #[display("{_0}")]
    Unobserved(Unobserved<Subject>),
    #[display("{observers} of {of} locations miss it, and a loss needs most of them, at least two")]
    Outvoted { observers: NonZero<usize>, of: NonZero<usize> },
    #[display("it is silent since {_0}, which is too short for a verdict")]
    Recent(StoreTime),
    #[display("it is one of {_0} that are silent at once, as after a failure of the network")]
    Joint(usize),
    #[display("it still serves requests, so only the way its locations look at it has failed")]
    Serving,
}

// --- [LOCATIONS]

#[derive(Debug, Clone)]
pub struct Locations<Location, Subject> {
    pub enrolled: BTreeMap<Location, Option<Subject>>,
    pub gateways: BTreeMap<Subject, Subject>,
    pub fresh_for: Duration,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Location: Ord + Clone, Subject: Ord + Hash + Clone> Locations<Location, Subject> {
    pub fn contacts(&self, records: &BTreeMap<Location, (StoreTime, Observations<Subject>)>, now: StoreTime) -> BTreeMap<Subject, Contact<Location, Subject>> {
        let is_fresh = |at: StoreTime| now.0.duration_since(at.0).unsigned_abs() <= self.fresh_for;
        let enrolled = records.iter().filter_map(|(location, record)| Some((location, self.enrolled.get(location)?.as_ref(), record)));
        let evidence = enrolled.flat_map(|(location, own, (received, Observations(observations)))| {
            let has_contact = observations.iter().any(|(subject, observation)| own != Some(subject) && matches!(observation.attempt, Some(Attempt::Answered { .. })));
            let is_unasked = |own: &&Subject| observations.get(*own).is_none_or(|observation| observation.attempt.is_none());
            let arrival = own.filter(is_unasked).map(|own| (own, (*received, Some((*received, None)), BTreeMap::new())));
            let looked = observations.iter().filter_map(move |(subject, observation)| {
                let missing = (observation.attempt == Some(Attempt::Failed) && is_fresh(*received)).then(|| (location.clone(), has_contact));
                let Observation { first, answered, .. } = observation.received(*received);
                Some((subject, (first?, answered, missing.into_iter().collect::<BTreeMap<_, _>>())))
            });
            looked.chain(arrival)
        });
        let joined =
            evidence.into_grouping_map().reduce(|(first, answered, missing), _, (began, latest, others)| (first.min(began), answered.max(latest), missing.into_iter().chain(others).collect()));
        let contacts = joined.into_iter().map(|(subject, (first, answered, missing))| {
            let is_unwatched = missing.is_empty();
            let missed_by = missing.into_iter().filter_map(|(location, has_contact)| has_contact.then_some(location)).collect::<BTreeSet<_>>();
            let silence = NonZero::new(missed_by.len()).zip(NonZero::new(self.enrolled.len())).map(|(observers, of)| Silence { since: answered.map_or(first, |(at, _)| at), observers, of });
            let contact = match (answered.filter(|(at, _)| is_fresh(*at)), silence) {
                (Some((at, boot)), _) => Contact::Reachable { boot, at, missed_by },
                (None, Some(silence)) => Contact::Silent(silence),
                (None, None) => Contact::Unknown { reason: if is_unwatched { Unobserved::Unwatched } else { Unobserved::Isolated } },
            };
            (subject, contact)
        });
        let contacts = contacts.collect::<BTreeMap<_, _>>();
        let is_reachable = |subject: &Subject| matches!(contacts.get(subject), Some(Contact::Reachable { .. }));
        let judged = contacts.iter().map(|(&subject, contact)| {
            let mut gateways = iter::successors(self.gateways.get(subject), |gateway| self.gateways.get(*gateway)).take(self.gateways.len());
            let closed = gateways.find(|gateway| !is_reachable(gateway)).filter(|_| !is_reachable(subject));
            (subject.clone(), closed.map_or_else(|| contact.clone(), |gateway| Contact::Unknown { reason: Unobserved::Behind(gateway.clone()) }))
        });
        judged.collect()
    }
}

pub fn losses<'contact, Location: Ord + 'contact, Subject: Clone + 'contact>(
    contacts: impl IntoIterator<Item = (&'contact Subject, &'contact Contact<Location, Subject>)>,
    is_serving: impl Fn(&Subject) -> bool,
    after: Duration,
    now: StoreTime,
) -> impl Iterator<Item = (&'contact Subject, Result<Silence, Doubt<Subject>>)> {
    let missed = contacts.into_iter().filter_map(|(subject, contact)| {
        let missed = match contact {
            Contact::Reachable { .. } => return None,
            Contact::Unknown { reason } => Err(Doubt::Unobserved(reason.clone())),
            Contact::Silent(_) if is_serving(subject) => Err(Doubt::Serving),
            Contact::Silent(silence) if silence.observers.get() > (silence.of.get() / 2).max(1) => Ok(*silence),
            &Contact::Silent(Silence { observers, of, .. }) => Err(Doubt::Outvoted { observers, of }),
        };
        Some((subject, missed))
    });
    let missed = missed.collect::<Vec<_>>();
    let joint = missed.iter().filter(|(_, missed)| missed.is_ok()).count();
    let has_lasted = move |since: StoreTime| Duration::try_from(now.0.duration_since(since.0)).is_ok_and(|silence| silence >= after);
    missed.into_iter().map(move |(subject, missed)| {
        let lasting = missed.and_then(|silence| has_lasted(silence.since).then_some(silence).ok_or(Doubt::Recent(silence.since)));
        (subject, lasting.and_then(|silence| (joint == 1).then_some(silence).ok_or(Doubt::Joint(joint))))
    })
}
