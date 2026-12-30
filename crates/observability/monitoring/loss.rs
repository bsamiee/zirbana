use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;

use jiff::Timestamp;

use crate::contact::{Contact, StoreTime, Unobserved};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loss {
    pub since: Timestamp,
    pub observers: NonZero<usize>,
    pub of: NonZero<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum Doubt<Subject> {
    #[display("{_0}")]
    Unobserved(Unobserved<Subject>),
    #[display("{observers} of {of} locations miss it, and a loss needs most of them, at least two")]
    Outvoted { observers: NonZero<usize>, of: NonZero<usize> },
    #[display("it is silent since {_0}, which is too short for a verdict")]
    Recent(Timestamp),
    #[display("it is one of {_0} that are silent at once, as after a failure of the network")]
    Joint(usize),
    #[display("it still serves requests, so only the way its locations look at it has failed")]
    Serving,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn judge<Location: Ord, Subject: Ord + Clone>(
    is_serving: impl Fn(&Subject) -> bool,
    after: Duration,
    contacts: &BTreeMap<Subject, Contact<Location, Subject>>,
    StoreTime(now): StoreTime,
) -> BTreeMap<Subject, Result<Loss, Doubt<Subject>>> {
    let is_missed = |observers: NonZero<usize>, of: NonZero<usize>| observers.get() > 1 && observers.get() > of.get() / 2;
    let silent = contacts.iter().filter(|(subject, contact)| matches!(contact, &&Contact::Silent { observers, of, .. } if is_missed(observers, of)) && !is_serving(subject)).count();
    let has_lasted = |since: Timestamp| Duration::try_from(now.duration_since(since)).is_ok_and(|silence| silence >= after);
    let judged = contacts.iter().filter_map(|(subject, contact)| {
        let verdict = match contact {
            Contact::Reachable { .. } => None,
            Contact::Unknown { reason } => Some(Err(Doubt::Unobserved(reason.clone()))),
            Contact::Silent { .. } if is_serving(subject) => Some(Err(Doubt::Serving)),
            &Contact::Silent { observers, of, .. } if !is_missed(observers, of) => Some(Err(Doubt::Outvoted { observers, of })),
            &Contact::Silent { since: StoreTime(since), .. } if !has_lasted(since) => Some(Err(Doubt::Recent(since))),
            Contact::Silent { .. } if silent > 1 => Some(Err(Doubt::Joint(silent))),
            &Contact::Silent { since: StoreTime(since), observers, of } => Some(Ok(Loss { since, observers, of })),
        };
        Some((subject.clone(), verdict?))
    });
    judged.collect()
}
