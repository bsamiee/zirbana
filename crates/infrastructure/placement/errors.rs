use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use bytesize::ByteSize;
use itertools::{Either, Itertools};
use nonempty_collections::NEVec;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use url::ParseError;
use zirbana::errors::{InvalidValue, Refusal, Site, Subject};
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::resource::connection::Property;

use crate::inventory::Resource;
use crate::links::Link;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlanError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("no service instance serves `{owner}`")]
    Unbound { owner: Address },
    #[error("{subject} {reason}")]
    Unconnected { subject: Box<Subject>, reason: UnconnectedReason },
    #[error("`{producer}` has yet to issue its {}", values.iter().format(" and "))]
    Unissued { producer: Address, values: BTreeSet<IssuedValue> },
    #[error("{}", .0.iter().format("\n"))]
    Conflicts(NEVec<PlacementConflict>),
    #[error("{_0} ended the search before every workload had a machine")]
    Interrupted(Interruption),
    #[error("cannot solve the placement")]
    Solver(#[from] microlp::Error),
}

impl From<InvalidValue> for PlanError {
    fn from(value: InvalidValue) -> Self { Self::Refused(NEVec::new(value.into())) }
}

impl PlanError {
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::Refused(_) | Self::Unbound { .. } | Self::Unconnected { .. } | Self::Conflicts(_) => ErrorKind::InvalidInput,
            Self::Unissued { .. } => ErrorKind::NotFound,
            Self::Interrupted { .. } => ErrorKind::TimedOut,
            Self::Solver(_) => ErrorKind::Other,
        }
    }

    pub(crate) fn unconnected(subject: Subject, reason: UnconnectedReason) -> Self { Self::Unconnected { subject: Box::new(subject), reason } }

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
    pub fn unrecorded(instance: &Name) -> Self { Self::unconnected(Segment::Instance(instance.clone()).into(), UnconnectedReason::Unrecorded) }

    #[must_use]
    pub fn unpublished(instance: &Name, ports: &[NonZero<u16>]) -> Self { Self::unconnected(Segment::Instance(instance.clone()).into(), UnconnectedReason::Unpublished(ports.to_vec())) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "SearchInterruption")]
pub enum Interruption {
    #[display("the solver's time limit")]
    Time,
    #[display("the solver's node limit")]
    Nodes,
}

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
pub enum UnconnectedReason {
    #[display("supplies no {_0} value")]
    Property(Property),
    #[display("has an address no URL can hold: {_0}")]
    Url(ParseError),
    #[display("needs an `entry`")]
    Entry,
    #[display("is not recorded as deployed")]
    Unrecorded,
    #[display("publishes no port{}", _0.iter().format_with(",", |port, out| out(&format_args!(" {port}"))))]
    Unpublished(Vec<NonZero<u16>>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum IssuedValue {
    Address,
    Endpoint,
    Login,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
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
    #[display("{workload} has its data on {at}, and nothing moves it to {to}{}", if workload.kind() == Kind::Volume { ". Archive it, remove it and restore it there" } else { "" })]
    Stored { workload: Address, at: Address, to: String },
    #[display(
        "{workload} runs {}, and {volume}, which it mounts, stands {}. Place both together. To move the files, archive {volume}, remove it and restore it there",
        placed(cluster.as_ref()),
        placed(held.as_ref())
    )]
    Apart { workload: Address, cluster: Option<Id<{ Kind::Cluster }>>, volume: Address, held: Option<Id<{ Kind::Cluster }>> },
    #[display("no open path joins {workload} on {machine} and {destination}")]
    Unreachable { workload: Address, machine: Name, destination: String },
    #[display("{}", fmt::from_fn(|out| {
        let sum = |amounts: &BTreeMap<Address, u64>| resource.amount(amounts.values().copied().fold(0, u64::saturating_add));
        let (wanted, shares) = (sum(needed), resource.shares(needed));
        match observed {
            None => write!(out, "the {resource} of {machine} could not be read, and the definition states {wanted}{shares}"),
            Some(amount) => {
                let (taken, holders) = (sum(held), resource.shares(held));
                write!(out, "{machine} is short of {resource}: {wanted} needed{shares}, {taken} held by its other workloads{holders}, {} observed", resource.amount(*amount))?;
                others.iter().try_for_each(|&bytes| write!(out, " beside {} of other projects and programs", resource.amount(bytes)))
            }
        }
    }))]
    Capacity { machine: Name, resource: Resource, needed: BTreeMap<Address, u64>, held: BTreeMap<Address, u64>, observed: Option<u64>, others: Option<u64> },
    #[display("{machine} has TCP port {port} once, and each of these takes it: {}", claims.iter().format(", "))]
    Port { machine: Name, port: NonZero<u16>, claims: Vec<Site> },
    #[display("{claim} needs TCP port {port} of {machine}, where another project or a program of the host listens on it")]
    Taken { machine: Name, port: NonZero<u16>, claim: Site },
    #[display("quota {name} in {scope} has {remaining} left, and the orders need {required}")]
    Quota { scope: String, name: String, required: u64, remaining: u64 },
    #[display("{pool} has no member left that nobody uses, as {members} is its most")]
    Members { pool: Id<{ Kind::MachinePool }>, members: usize },
    #[display("the limit on what {pool} may cost pays for {members} of its members")]
    Spend { pool: Id<{ Kind::MachinePool }>, members: usize },
    #[display("{machine} has no known price in {currency}, in which {pool} limits what its members may cost")]
    Unpriced { pool: Id<{ Kind::MachinePool }>, machine: Name, currency: String },
    #[display("{database} has connections for {most} copies at once, and {copies} would run")]
    Connections { database: Address, copies: usize, most: usize },
    #[display("no assignment places all of these at once: {}", _0.iter().format(", "))]
    Joint(#[schemars(with = "Vec<Address>", length(min = 1))] NEVec<Address>),
    #[display("{_0} ended the search before this was tried")]
    Untried(Interruption),
}

impl PlacementConflict {
    #[must_use]
    pub const fn machine(&self) -> Option<&Name> {
        match self {
            Self::Unknown(_)
            | Self::Stranded(_)
            | Self::Invalid(_)
            | Self::Count { .. }
            | Self::Stored { .. }
            | Self::Apart { .. }
            | Self::Quota { .. }
            | Self::Members { .. }
            | Self::Spend { .. }
            | Self::Connections { .. }
            | Self::Joint(_)
            | Self::Untried(_) => None,
            Self::Unsuitable { machine, .. }
            | Self::Unreachable { machine, .. }
            | Self::Capacity { machine, .. }
            | Self::Port { machine, .. }
            | Self::Taken { machine, .. }
            | Self::Unpriced { machine, .. } => Some(machine),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn placed(cluster: Option<&Id<{ Kind::Cluster }>>) -> String { cluster.map_or_else(|| "on a machine".to_owned(), |cluster| format!("in {cluster}")) }

pub(crate) fn require_empty<T>(faults: impl IntoIterator<Item = T>) -> Result<(), NEVec<T>> { NEVec::try_from_vec(faults.into_iter().collect()).map_or(Ok(()), Err) }

fn cpus(thousandths: u64) -> Decimal { Decimal::from(thousandths) / Decimal::ONE_THOUSAND }

impl Resource {
    fn shares(self, held: &BTreeMap<Address, u64>) -> impl fmt::Display {
        let share = move |amount: u64| match self {
            Self::Memory | Self::Disk => Either::Left(ByteSize(amount)),
            Self::Cpu => Either::Right(Either::Left(cpus(amount))),
            Self::Gpu => Either::Right(Either::Right(amount)),
        };
        fmt::from_fn(move |out| {
            let listed = held.iter().format_with(", ", |(workload, &amount), item| item(&format_args!("{workload} {}", share(amount))));
            if held.is_empty() { Ok(()) } else { write!(out, " ({listed})") }
        })
    }

    fn amount(self, amount: u64) -> impl fmt::Display {
        fmt::from_fn(move |out| match self {
            Self::Memory | Self::Disk => write!(out, "{} ({amount} bytes)", ByteSize(amount)),
            Self::Cpu => write!(out, "{}", cpus(amount)),
            Self::Gpu => write!(out, "{amount}"),
        })
    }
}
