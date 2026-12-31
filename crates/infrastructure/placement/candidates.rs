use core::{fmt, iter, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use zirbana::cluster::Cluster;
use zirbana::environment::Environment;
use zirbana::errors::{Refusal, Site};
use zirbana::hosting::{ComputeTargets, Replicas};
use zirbana::machine::Machine;
use zirbana::reference::{ComputeTarget, Id, Kind};

use crate::catalog::ServiceEngine;
use crate::services::{Hosting, ServicePlacement};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [STAGES]

pub trait Located {
    fn places(&self) -> Assignment;
}

pub trait Stage: Located + fmt::Debug + Clone + Eq {
    type Program: Located + fmt::Debug + Clone + Eq;
    type Server: Located + ServicePlacement + fmt::Debug + Clone + Eq;
}

impl Located for () {
    fn places(&self) -> Assignment { Assignment::default() }
}

impl Stage for () {
    type Program = Self;
    type Server = ServiceEngine;
}

impl Located for ServiceEngine {
    fn places(&self) -> Assignment { Assignment::default() }
}

impl Located for Id<{ Kind::Machine }> {
    fn places(&self) -> Assignment { iter::once((self.clone(), 1)).collect() }
}

impl Located for NEBTreeSet<Id<{ Kind::Machine }>> {
    fn places(&self) -> Assignment { self.iter().map(|machine| (machine.clone(), 1)).collect() }
}

// --- [CANDIDATES]

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidates {
    pub targets: NEBTreeSet<ComputeTarget>,
    pub copies: Copies,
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

    pub const fn per_target(self) -> NonZero<usize> {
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
    pub(crate) fn on(target: impl Into<ComputeTarget>) -> Self { Self { targets: NEBTreeSet::new(target.into()), copies: Copies::ONE } }

    pub fn count(&self) -> usize {
        match self.copies {
            Copies::Each => self.targets.len().get(),
            Copies::Count(count) | Copies::Apart(count) | Copies::Between { most: count, .. } => count.get(),
        }
    }

    pub fn machines(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> + Clone { self.targets.iter().filter_map(ComputeTarget::try_as_machine_ref) }
}

impl Located for Candidates {
    fn places(&self) -> Assignment { self.targets.iter().map(|target| (target.clone(), 0)).collect() }
}

impl Stage for Candidates {
    type Program = Self;
    type Server = Hosting<Self>;
}

// --- [ASSIGNMENTS]

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(transparent)]
pub struct Assignment(pub BTreeMap<ComputeTarget, usize>);

impl Assignment {
    pub fn copies(&self) -> usize { self.0.values().sum() }

    pub fn on(&self, target: &ComputeTarget) -> Option<NonZero<usize>> { self.0.get(target).copied().and_then(NonZero::new) }

    pub fn running(&self) -> impl Iterator<Item = (&ComputeTarget, NonZero<usize>)> + Clone { self.0.iter().filter_map(|(target, &copies)| Some((target, NonZero::new(copies)?))) }

    pub fn occupied(&self) -> BTreeMap<ComputeTarget, usize> { self.running().map(|(target, copies)| (target.clone(), copies.get())).collect() }

    pub fn machines(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> + Clone { self.0.keys().filter_map(ComputeTarget::try_as_machine_ref) }

    pub fn clusters(&self) -> impl Iterator<Item = &Id<{ Kind::Cluster }>> + Clone { self.0.keys().filter_map(ComputeTarget::try_as_cluster_ref) }

    pub fn or(self, earlier: Self) -> Self { Self(earlier.0.into_iter().chain(self.0).collect()) }
}

impl<Target: Into<ComputeTarget>> Extend<(Target, usize)> for Assignment {
    fn extend<Places: IntoIterator<Item = (Target, usize)>>(&mut self, places: Places) { places.into_iter().for_each(|(target, copies)| *self.0.entry(target.into()).or_default() += copies); }
}

impl<Target: Into<ComputeTarget>> FromIterator<(Target, usize)> for Assignment {
    fn from_iter<Places: IntoIterator<Item = (Target, usize)>>(places: Places) -> Self {
        let mut sum = Self::default();
        sum.extend(places);
        sum
    }
}

impl Located for Assignment {
    fn places(&self) -> Self { self.clone() }
}

impl Stage for Assignment {
    type Program = Id<{ Kind::Machine }>;
    type Server = Hosting;
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn candidates(environment: &Environment, workload: &impl fmt::Display, targets: Option<&ComputeTargets>, copies: Copies, takes: impl Fn(&Machine) -> bool) -> Result<Candidates, Refusal> {
    let reserved = environment.clusters.iter().flat_map(Cluster::members).collect::<BTreeSet<_>>();
    let machines = |includes: &dyn Fn(&Machine) -> bool| environment.machines.iter().filter(|machine| includes(machine)).map(|machine| machine.id.clone().into()).collect::<BTreeSet<ComputeTarget>>();
    let targets = match targets {
        Some(ComputeTargets::Cluster(cluster)) => BTreeSet::from([cluster.clone().into()]),
        Some(ComputeTargets::Machines(references)) => machines(&|machine| references.iter().any(|reference| reference.includes(machine))),
        None => machines(&|machine| takes(machine) && !environment.builds.reserves(machine) && !reserved.contains(&machine.id)),
    };
    let refusal = || Site::from(&environment.id).key("machines").refuse(format!("no machine runs {workload}"));
    NEBTreeSet::try_from_set(targets).map(|targets| Candidates { targets, copies }).ok_or_else(refusal)
}
