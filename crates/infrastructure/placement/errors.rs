use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use bytesize::ByteSize;
use itertools::Itertools;
use nonempty_collections::NEVec;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use url::ParseError;
use zirbana::errors::{InvalidValue, Refusal, Site, Subject};
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::resource::connection::Property;
use zirbana_costs::rates::Currency;

use crate::dependencies::Link;
use crate::inventory::Resource;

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
    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::Refused(_) | Self::Unbound { .. } | Self::Unconnected { .. } | Self::Conflicts(_) => ErrorKind::InvalidInput,
            Self::Unissued { .. } => ErrorKind::NotFound,
            Self::Interrupted { .. } => ErrorKind::TimedOut,
            Self::Solver(_) => ErrorKind::Other,
        }
    }

    pub(crate) fn unconnected(subject: Subject, reason: UnconnectedReason) -> Self { Self::Unconnected { subject: Box::new(subject), reason } }

    pub fn unissued(producer: Address, value: IssuedValue) -> Self { Self::Unissued { producer, values: BTreeSet::from([value]) } }

    pub fn unrecorded(instance: &Name) -> Self { Self::unconnected(Segment::Instance(instance.clone()).into(), UnconnectedReason::Unrecorded) }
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
    Unsuitable { workload: Address, machine: Name, reason: UnsuitableReason },
    #[display("{workload} has its data on {at}, and nothing moves it to {to}{}", if workload.kind() == Kind::Volume { ". Archive it, remove it and restore it there" } else { "" })]
    Stored { workload: Address, at: Address, to: Location },
    #[display("{workload} runs on {on}, and {volume}, which it mounts, stands on {held}. Place both together. To move the files, archive {volume}, remove it and restore it there")]
    Apart { workload: Address, on: Location, volume: Address, held: Location },
    #[display("no open path joins {workload} on {machine} and {destination}{}", if *is_running { "" } else { " (not running)" })]
    Unreachable { workload: Address, machine: Name, destination: Address, is_running: bool },
    #[display("{}", fmt::from_fn(|out| {
        let (wanted, shares, taken, holders) = (resource.total(needed), resource.shares(needed), resource.total(held), resource.shares(held));
        match observed {
            None => write!(out, "the {resource} of {machine} could not be read, and the definition states {wanted:#}{shares}"),
            Some(amount) => {
                write!(out, "{machine} is short of {resource}: {wanted:#} needed{shares}, {taken:#} held by its other workloads{holders}, {:#} observed", resource.amount(*amount))?;
                others.iter().try_for_each(|&bytes| write!(out, " beside {:#} of other projects and programs", resource.amount(bytes)))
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
    Unpriced { pool: Id<{ Kind::MachinePool }>, machine: Name, currency: Currency },
    #[display("{database} has connections for {most} copies at once, and {copies} would run")]
    Connections { database: Address, copies: usize, most: usize },
    #[display("no assignment places all of these at once: {}", _0.iter().format(", "))]
    Joint(#[schemars(with = "Vec<Address>", length(min = 1))] NEVec<Address>),
    #[display("{_0} ended the search before this was tried")]
    Untried(Interruption),
}

impl PlacementConflict {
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum UnsuitableReason {
    #[display("nobody observed it")]
    Unobserved,
    #[display("it is unavailable")]
    Unavailable,
    #[display("it is cordoned, so it keeps the copies it has and takes no other")]
    Cordoned,
    #[display("it cannot meet the requirements of {_0}")]
    Incompatible(Address),
    #[display("its cluster leaves room for {copies} copies there")]
    Shared { copies: usize },
    #[display("the retained data is on {}", _0.iter().format(", "))]
    Stored(BTreeSet<Id<{ Kind::Machine }>>),
    #[display("several machines have it, and one is expected: {}", _0.iter().format(", "))]
    Ambiguous(BTreeSet<Id<{ Kind::Machine }>>),
    #[display("the recorded copies conflict with the placement rules")]
    Recorded,
    #[display("the volume stands there, outside its placement. Include it and its consumers to move it")]
    Outside,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "camelCase")]
#[schemars(rename = "PlacementLocation")]
pub enum Location {
    #[display("a machine")]
    Machine,
    Cluster(Id<{ Kind::Cluster }>),
    Supplier(Box<HostedService>),
}

impl From<Option<Id<{ Kind::Cluster }>>> for Location {
    fn from(cluster: Option<Id<{ Kind::Cluster }>>) -> Self { cluster.map_or(Self::Machine, Self::Cluster) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn require_empty<T>(faults: impl IntoIterator<Item = T>) -> Result<(), NEVec<T>> { NEVec::try_from_vec(faults.into_iter().collect()).map_or(Ok(()), Err) }

impl Resource {
    fn amount(self, amount: u64) -> impl fmt::Display {
        fmt::from_fn(move |out| match self {
            Self::Memory | Self::Disk if out.alternate() => write!(out, "{} ({amount} bytes)", ByteSize(amount)),
            Self::Memory | Self::Disk => write!(out, "{}", ByteSize(amount)),
            Self::Cpu => write!(out, "{}", Decimal::from(amount) / Decimal::ONE_THOUSAND),
            Self::Gpu => write!(out, "{amount}"),
        })
    }

    fn total(self, amounts: &BTreeMap<Address, u64>) -> impl fmt::Display { self.amount(amounts.values().copied().fold(0, u64::saturating_add)) }

    fn shares(self, amounts: &BTreeMap<Address, u64>) -> impl fmt::Display {
        fmt::from_fn(move |out| {
            let listed = amounts.iter().format_with(", ", |(workload, &amount), item| item(&format_args!("{workload} {}", self.amount(amount))));
            if amounts.is_empty() { Ok(()) } else { write!(out, " ({listed})") }
        })
    }
}
