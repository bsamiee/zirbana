use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use bytesize::ByteSize;
use itertools::{Either, Itertools};
use microlp::{Stats, TerminationReason};
use nonempty_collections::NEVec;
use rust_decimal::Decimal;
use zirbana::errors::{InvalidValue, Refusal, Subject};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};

use crate::dependencies::Link;
use crate::scheduling::Resource;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum PlanError {
    #[error("{}", _0.iter().format("\n"))]
    Refused(NEVec<Refusal>),
    #[error("no service instance serves `{owner}`")]
    Unbound { owner: Address },
    #[error("{subject} {reason}")]
    Unconnected { subject: Box<Subject>, reason: String },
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
    pub fn unrecorded(instance: &Name) -> Self { Self::unconnected(service(instance), "is not recorded as deployed") }

    #[must_use]
    pub fn unpublished(instance: &Name, ports: &[NonZero<u16>]) -> Self {
        Self::unconnected(service(instance), format!("publishes no port{}", ports.iter().format_with(",", |port, out| out(&format_args!(" {port}")))))
    }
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
        "{machine} is short of {resource}: {} needed{}, {} held by its other workloads{}, {} observed",
        resource.amount(Some(needed.values().sum())),
        resource.shares(needed),
        resource.amount(Some(held.values().sum())),
        resource.shares(held),
        resource.amount(observed.map(u128::from))
    )]
    Capacity { machine: Name, resource: Resource, needed: BTreeMap<Address, u128>, held: BTreeMap<Address, u128>, observed: Option<u64> },
    #[display("{machine} can publish TCP port {port} for one workload, and each of these states it: {}", workloads.iter().format(", "))]
    Port { machine: Name, port: NonZero<u16>, workloads: NEVec<Address> },
    #[display("quota {name} in {scope} has {remaining} left, and the machines need {required}")]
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
            Self::Unsuitable { machine, .. } | Self::Unreachable { machine, .. } | Self::Capacity { machine, .. } | Self::Port { machine, .. } => Some(machine),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn none<T>(faults: impl IntoIterator<Item = T>) -> Result<(), NEVec<T>> { NEVec::try_from_vec(faults.into_iter().collect()).map_or(Ok(()), Err) }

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
        let listed = held.iter().map(move |(workload, &amount)| format!("{workload} {}", share(amount))).join(", ");
        fmt::from_fn(move |out| if listed.is_empty() { Ok(()) } else { write!(out, " ({listed})") })
    }

    fn amount(self, amount: Option<u128>) -> impl fmt::Display {
        fmt::from_fn(move |out| match (self, amount) {
            (_, None) => out.write_str("none"),
            (Self::Memory | Self::Disk, Some(bytes)) => write!(out, "{} ({bytes} bytes)", ByteSize(u64::try_from(bytes).unwrap_or(u64::MAX))),
            (Self::Cpu, Some(count)) => write!(out, "{}", cpus(count)),
            (Self::Gpu, Some(count)) => write!(out, "{count}"),
        })
    }
}
