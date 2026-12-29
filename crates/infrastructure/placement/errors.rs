use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use bytesize::ByteSize;
use itertools::{Either, Itertools};
use microlp::{Stats, TerminationReason};
use nonempty_collections::NEVec;
use rust_decimal::Decimal;
use zirbana::errors::{InvalidValue, Refusal, Site, Subject};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};

use crate::{dependencies::Link, scheduling::Resource};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlanError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("no service instance serves `{owner}`")]
    Unbound { owner: Address },
    #[error("{subject} {reason}")]
    Unconnected { subject: Box<Subject>, reason: String },
    #[error("`{producer}` has yet to issue its {}", values.iter().format(" and "))]
    Unissued { producer: Address, values: BTreeSet<IssuedValue> },
    #[error("{}", .0.iter().format("\n"))]
    Conflicts(NEVec<PlacementConflict>),
    #[error("{} ended the search before every workload had a machine ({} nodes)", limit(*reason), stats.nodes_solved)]
    Interrupted { reason: TerminationReason, stats: Stats },
    #[error("cannot solve the placement")]
    Solver(#[from] microlp::Error),
}

impl From<InvalidValue> for PlanError {
    fn from(value: InvalidValue) -> Self { Self::Refused(NEVec::new(value.into())) }
}

impl PlanError {
    pub(crate) fn unconnected(subject: Subject, reason: impl Into<String>) -> Self { Self::Unconnected { subject: Box::new(subject), reason: reason.into() } }

    #[must_use]
    pub fn unissued(producer: Address, value: IssuedValue) -> Self { Self::Unissued { producer, values: BTreeSet::from([value]) } }

    pub(crate) fn both<Left, Right>(left: Result<Left, Self>, right: Result<Right, Self>) -> Result<(Left, Right), Self> {
        match (left, right) {
            (Ok(left), Ok(right)) => Ok((left, right)),
            (Err(Self::Unissued { producer, values }), Err(Self::Unissued { producer: other, values: more })) if producer == other => Err(Self::Unissued { producer, values: &values | &more }),
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    #[must_use]
    pub fn unrecorded(instance: &Name) -> Self { Self::unconnected(service(instance), "is not recorded as deployed") }

    #[must_use]
    pub fn unpublished(instance: &Name, ports: &[NonZero<u16>]) -> Self {
        Self::unconnected(service(instance), format!("publishes no port{}", ports.iter().format_with(",", |port, out| out(&format_args!(" {port}")))))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum IssuedValue {
    Address,
    Endpoint,
    Login,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum PlacementConflict {
    #[display("{_0} is not declared here")]
    Unknown(Address),
    #[display("{_0}, which the change removes")]
    Stranded(Link),
    #[display("{_0}")]
    Invalid(Refusal),
    #[display("{assigned} of {copies} copies of {workload} fit on its machines")]
    Count { workload: Address, copies: usize, assigned: usize },
    #[display("{workload} cannot use {machine}: {reason}")]
    Unsuitable { workload: Address, machine: Name, reason: String },
    #[display("no open path joins {workload} on {machine} and {destination}")]
    Unreachable { workload: Address, machine: Name, destination: String },
    #[display(
        "{sender} stays on {machine} and sends to {queue}, whose home would be {after}{}, not on that machine. Keep the home on {machine}, or move the sender with it",
        fmt::from_fn(|out| before.iter().try_for_each(|before| write!(out, " in place of {before}")))
    )]
    Parted { queue: Address, sender: Address, machine: Name, before: Option<Address>, after: Address },
    #[display("{}", fmt::from_fn(|out| {
        let (wanted, shares) = (resource.amount(needed.values().sum()), resource.shares(needed));
        match observed {
            None => write!(out, "the {resource} of {machine} could not be read, and the definition states {wanted}{shares}"),
            Some(amount) => {
                let (taken, holders) = (resource.amount(held.values().sum()), resource.shares(held));
                write!(out, "{machine} is short of {resource}: {wanted} needed{shares}, {taken} held by its other workloads{holders}, {} observed", resource.amount((*amount).into()))?;
                others.iter().try_for_each(|&bytes| write!(out, " beside {} of other projects and programs", resource.amount(bytes.into())))
            }
        }
    }))]
    Capacity { machine: Name, resource: Resource, needed: BTreeMap<Address, u128>, held: BTreeMap<Address, u128>, observed: Option<u64>, others: Option<u64> },
    #[display("{machine} has TCP port {port} once, and each of these takes it: {}", claims.iter().format(", "))]
    Port { machine: Name, port: NonZero<u16>, claims: NEVec<Site> },
    #[display("{claim} needs TCP port {port} of {machine}, where another project or a program of the host listens on it")]
    Taken { machine: Name, port: NonZero<u16>, claim: Site },
    #[display("quota {name} in {scope} has {remaining} left, and the orders need {required}")]
    Quota { scope: String, name: String, required: u128, remaining: u64 },
    #[display("no assignment places all of these at once: {}", _0.iter().format(", "))]
    Joint(NEVec<Address>),
    #[display("{}, which ended the search before this was tried", limit(*_0))]
    Untried(TerminationReason),
}

impl PlacementConflict {
    #[must_use]
    pub const fn machine(&self) -> Option<&Name> {
        match self {
            Self::Unknown(_) | Self::Stranded(_) | Self::Invalid(_) | Self::Count { .. } | Self::Quota { .. } | Self::Joint(_) | Self::Untried(_) => None,
            Self::Unsuitable { machine, .. }
            | Self::Unreachable { machine, .. }
            | Self::Parted { machine, .. }
            | Self::Capacity { machine, .. }
            | Self::Port { machine, .. }
            | Self::Taken { machine, .. } => Some(machine),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn require_empty<T>(faults: impl IntoIterator<Item = T>) -> Result<(), NEVec<T>> { NEVec::try_from_vec(faults.into_iter().collect()).map_or(Ok(()), Err) }

pub(crate) fn service(instance: &Name) -> Subject { Subject::from(Segment::Instance(instance.clone())) }

const fn limit(reason: TerminationReason) -> &'static str {
    match reason {
        TerminationReason::TimeLimit => "the solver's time limit",
        TerminationReason::NodeLimit => "the solver's node limit",
        _ => "the solver's own limit",
    }
}

#[must_use]
pub fn cpus(thousandths: u128) -> Decimal { Decimal::from(thousandths) / Decimal::ONE_THOUSAND }

impl Resource {
    fn shares(self, held: &BTreeMap<Address, u128>) -> impl fmt::Display {
        let share = move |amount: u128| match self {
            Self::Memory | Self::Disk => Either::Left(ByteSize(u64::try_from(amount).unwrap_or(u64::MAX))),
            Self::Cpu => Either::Right(Either::Left(cpus(amount))),
            Self::Gpu => Either::Right(Either::Right(amount)),
        };
        fmt::from_fn(move |out| {
            let listed = held.iter().format_with(", ", |(workload, &amount), item| item(&format_args!("{workload} {}", share(amount))));
            if held.is_empty() { Ok(()) } else { write!(out, " ({listed})") }
        })
    }

    fn amount(self, amount: u128) -> impl fmt::Display {
        fmt::from_fn(move |out| match self {
            Self::Memory | Self::Disk => write!(out, "{} ({amount} bytes)", ByteSize(u64::try_from(amount).unwrap_or(u64::MAX))),
            Self::Cpu => write!(out, "{}", cpus(amount)),
            Self::Gpu => write!(out, "{amount}"),
        })
    }
}
