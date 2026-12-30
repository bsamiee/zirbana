use core::{fmt, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::{Either, Itertools};
use nonempty_collections::NEBTreeSet;
use serde::Serialize;
use zirbana::cluster::Cluster;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::{ComputeTargets, Replicas};
use zirbana::machine::Machine;
use zirbana::reference::{ComputeTarget, Id, Kind};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CANDIDATES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidates {
    pub places: Places,
    pub copies: Copies,
}

#[derive(Debug, Clone, PartialEq, Eq, strum::EnumTryAs)]
pub enum Places {
    Machines(NEBTreeSet<Id<{ Kind::Machine }>>),
    Cluster(Id<{ Kind::Cluster }>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Copies {
    Each,
    Count(NonZero<usize>),
    Apart(NonZero<usize>),
    Between { least: usize, most: NonZero<usize> },
}

impl Copies {
    pub(crate) const ONE: Self = Self::Count(NonZero::<usize>::MIN);

    #[must_use]
    pub const fn per_machine(self) -> NonZero<usize> {
        match self {
            Self::Each | Self::Apart(_) => NonZero::<usize>::MIN,
            Self::Count(count) | Self::Between { most: count, .. } => count,
        }
    }
}

impl From<&Replicas> for Copies {
    fn from(replicas: &Replicas) -> Self {
        match replicas {
            Replicas::Each => Self::Each,
            Replicas::Count(count) => Self::Count((*count).into()),
            Replicas::Autoscale(range) => Self::Between { least: range.min().into(), most: range.max().into() },
        }
    }
}

impl Candidates {
    pub(crate) fn on(machine: Id<{ Kind::Machine }>) -> Self { Self { places: Places::Machines(NEBTreeSet::new(machine)), copies: Copies::ONE } }

    #[must_use]
    pub fn count(&self) -> usize {
        match self.copies {
            Copies::Each => self.machines().count().max(1),
            Copies::Count(count) | Copies::Apart(count) | Copies::Between { most: count, .. } => count.get(),
        }
    }

    pub fn machines(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> + Clone { self.places.try_as_machines_ref().into_iter().flatten() }

    #[must_use]
    pub const fn cluster(&self) -> Option<&Id<{ Kind::Cluster }>> { self.places.try_as_cluster_ref() }
}

// --- [ASSIGNMENTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, strum::EnumTryAs, schemars::JsonSchema)]
#[serde(untagged)]
pub enum Assignment {
    Machines(BTreeMap<Id<{ Kind::Machine }>, usize>),
    Cluster { cluster: Id<{ Kind::Cluster }>, copies: usize },
}

impl Assignment {
    #[must_use]
    pub fn copies(&self) -> usize {
        match self {
            Self::Machines(machines) => machines.values().sum(),
            Self::Cluster { copies, .. } => *copies,
        }
    }

    pub fn hosts(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> + Clone { self.try_as_machines_ref().into_iter().flat_map(BTreeMap::keys) }

    pub fn machines(&self) -> impl Iterator<Item = (&Id<{ Kind::Machine }>, NonZero<usize>)> + Clone {
        self.try_as_machines_ref().into_iter().flatten().filter_map(|(machine, &copies)| Some((machine, NonZero::new(copies)?)))
    }

    pub fn targets(&self) -> impl Iterator<Item = (ComputeTarget, NonZero<usize>)> {
        let cluster = if let Self::Cluster { cluster, copies } = self { NonZero::new(*copies).map(|copies| (cluster.clone().into(), copies)) } else { None };
        self.machines().map(|(machine, copies)| (machine.clone().into(), copies)).chain(cluster)
    }

    #[must_use]
    pub fn on(&self, machine: &Id<{ Kind::Machine }>) -> Option<NonZero<usize>> { self.try_as_machines_ref()?.get(machine).copied().and_then(NonZero::new) }
}

impl<'places> FromIterator<(&'places ComputeTarget, &'places usize)> for Assignment {
    fn from_iter<T: IntoIterator<Item = (&'places ComputeTarget, &'places usize)>>(places: T) -> Self {
        let (machines, clusters): (BTreeMap<_, _>, Vec<_>) = places.into_iter().partition_map(|(on, &copies)| match on {
            ComputeTarget::Machine(machine) => Either::Left((machine.clone(), copies)),
            ComputeTarget::Cluster(cluster) => Either::Right((cluster.clone(), copies)),
        });
        clusters.into_iter().next().map_or(Self::Machines(machines), |(cluster, copies)| Self::Cluster { cluster, copies })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn candidates(environment: &Environment, workload: &impl fmt::Display, targets: Option<&ComputeTargets>, copies: Copies, takes: impl Fn(&Machine) -> bool) -> Result<Candidates, Refusal> {
    let reserved = environment.clusters.iter().flat_map(Cluster::members).collect::<BTreeSet<_>>();
    let machines = |includes: &dyn Fn(&Machine) -> bool| {
        let machines = environment.machines.iter().filter(|machine| includes(machine)).map(|machine| machine.id.clone());
        NEBTreeSet::try_from_set(machines.collect()).map(Places::Machines)
    };
    let places = match targets {
        Some(ComputeTargets::Cluster(cluster)) => Some(Places::Cluster(cluster.clone())),
        Some(ComputeTargets::Machines(references)) => machines(&|machine| references.iter().any(|reference| reference.includes(machine))),
        None => machines(&|machine| takes(machine) && !environment.builds.reserves(machine) && !reserved.contains(&machine.id)),
    };
    places.map(|places| Candidates { places, copies }).ok_or_else(|| Site::from(&environment.id).key("machines").refuse(format!("no machine runs {workload}")))
}
