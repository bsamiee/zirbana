use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;

use bytesize::ByteSize;
use itertools::Itertools;
use nonempty_collections::NEVec;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use url::ParseError;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::HostedService;
use zirbana::names::Name;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::resource::connection::Property;
use zirbana_costs::rates::Currency;

use crate::inventory::Resource;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PlanError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("no service instance serves `{owner}`")]
    Unbound { owner: Address },
    #[error("`{subject}` {reason}")]
    Unconnected { subject: Box<Address>, reason: UnconnectedReason },
    #[error("`{producer}` has yet to issue its {}", values.iter().format(" and "))]
    Unissued { producer: Address, values: BTreeSet<IssuedValue> },
    #[error("{}", .0.iter().format("\n"))]
    Conflicts(NEVec<PlacementConflict>),
    #[error("{_0} ended the search before every workload had a machine")]
    Interrupted(Interruption),
    #[error("cannot solve the placement")]
    Solver(#[from] microlp::Error),
}

impl PlanError {
    pub fn unissued(producer: Address, value: IssuedValue) -> Self { Self::Unissued { producer, values: BTreeSet::from([value]) } }
    pub fn unrecorded(instance: &Name) -> Self { Self::unconnected(Segment::Instance(instance.clone()).into(), UnconnectedReason::Unrecorded) }

    pub(crate) fn unconnected(subject: Address, reason: UnconnectedReason) -> Self { Self::Unconnected { subject: Box::new(subject), reason } }

    pub const fn kind(&self) -> ErrorKind {
        match self {
            Self::Refused(_) | Self::Unbound { .. } | Self::Unconnected { .. } | Self::Conflicts(_) => ErrorKind::InvalidInput,
            Self::Unissued { .. } => ErrorKind::NotFound,
            Self::Interrupted { .. } => ErrorKind::TimedOut,
            Self::Solver(_) => ErrorKind::Other,
        }
    }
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
    #[display("{_0}")]
    Invalid(Refusal),
    #[display("{name} {conflict}")]
    Machine { name: Name, conflict: MachineConflict },
    #[display("{assigned} of {copies} copies of {workload} fit on its machines")]
    Count { workload: Address, copies: usize, assigned: usize },
    #[display("{workload} has its data on {at}, and nothing moves it to {to}{}", if workload.kind() == Kind::Volume { ". Archive it, remove it and restore it there" } else { "" })]
    Stored { workload: Address, at: Address, to: Location },
    #[display("{workload} runs on {on}, and {volume}, which it mounts, stands on {held}. Place both together. To move the files, archive {volume}, remove it and restore it there")]
    Apart { workload: Address, on: Location, volume: Address, held: Location },
    #[display("quota {name} in {scope} has {remaining} left, and the orders need {required}")]
    Quota { scope: String, name: String, required: u64, remaining: u64 },
    #[display("{pool} has no member left that nobody uses, as {members} is its most")]
    Members { pool: Id<{ Kind::MachinePool }>, members: usize },
    #[display("the limit on what {pool} may cost pays for {members} of its members")]
    Spend { pool: Id<{ Kind::MachinePool }>, members: usize },
    #[display("{database} has connections for {most} copies at once, and {copies} would run")]
    Connections { database: Address, copies: usize, most: usize },
    #[display("no assignment places all of these at once: {}", _0.iter().format(", "))]
    Joint(#[schemars(with = "Vec<Address>", length(min = 1))] NEVec<Address>),
    #[display("{_0} ended the search before this was tried")]
    Untried(Interruption),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum MachineConflict {
    #[display("is unsuitable for {workload}: {reason}")]
    Unsuitable { workload: Address, reason: UnsuitableReason },
    #[display("has no open path between {workload} and {destination}{}", if *is_running { "" } else { " (not running)" })]
    Unreachable { workload: Address, destination: Address, is_running: bool },
    #[display("{}", fmt::from_fn(|out| {
        let (wanted, shares, taken, holders) = (resource.total(needed), resource.shares(needed), resource.total(held), resource.shares(held));
        match observed {
            None => write!(out, "gave no reading of its {resource}, and the definition states {wanted:#}{shares}"),
            Some(amount) => {
                write!(out, "is short of {resource}: {wanted:#} needed{shares}, {taken:#} held by its other workloads{holders}, {:#} observed", resource.amount(*amount))?;
                others.iter().try_for_each(|&bytes| write!(out, " beside {:#} of other projects and programs", resource.amount(bytes)))
            }
        }
    }))]
    Capacity { resource: Resource, needed: BTreeMap<Address, u64>, held: BTreeMap<Address, u64>, observed: Option<u64>, others: Option<u64> },
    #[display("has TCP port {port} once, and each of these takes it: {}", claims.iter().format(", "))]
    Port { port: NonZero<u16>, claims: Vec<Site> },
    #[display("has another project or a program of its host on TCP port {port}, which {claim} needs")]
    Taken { port: NonZero<u16>, claim: Site },
    #[display("has no known price in {currency}, in which {pool} limits what its members may cost")]
    Unpriced { pool: Id<{ Kind::MachinePool }>, currency: Currency },
}

impl MachineConflict {
    pub fn on(self, machine: &Name) -> PlacementConflict { PlacementConflict::Machine { name: machine.clone(), conflict: self } }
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
