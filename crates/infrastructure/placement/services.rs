use core::{iter, num::NonZero};

use serde::Serialize;
use zirbana::environment::Environment;
use zirbana::errors::{Site, Subject};
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::{names::Name, project::Document};
use zirbana_postgres::installation::{Installation, InvalidSettings};

use self::names::derived;
use crate::catalog::{ServiceEngine, instance};
use crate::{placement::Candidates, postgres::installation};

// --- [MODULES] -------------------------------------------------------------------------

mod assignment;
mod names;
mod requests;
mod shares;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Instance<P = ServiceEngine> {
    pub name: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared: Option<Id<{ Kind::Instance }>>,
    pub category: ServiceKind,
    pub shares: Vec<Share>,
    pub placed: P,
}

impl<P> Instance<P> {
    #[must_use]
    pub const fn name(&self) -> &Name { &self.name }

    #[must_use]
    pub fn address(&self) -> Address { self.declared.as_ref().map_or_else(|| Segment::Instance(self.name.clone()).into(), Address::from) }

    pub(crate) fn site(&self, within: &Subject) -> Site {
        let owner = self.declared.as_ref().map(Address::from).or_else(|| self.shares.first().map(|share| share.owner.clone()));
        Site::from(owner.map_or_else(|| within.clone(), Subject::from))
    }
}

impl Instance<InstancePlacement<Candidates>> {
    pub(crate) fn assigned(self, machine: impl FnOnce(&Address) -> Option<Id<{ Kind::Machine }>>) -> Option<Instance<InstancePlacement>> {
        let address = self.address();
        let hosting = match self.placed.hosting {
            Hosting::Provider(offering) => Hosting::Provider(offering),
            Hosting::Machine { engine, .. } => Hosting::Machine { engine, on: machine(&address)? },
            Hosting::Unserved(engine) => Hosting::Unserved(engine),
        };
        Some(Instance { placed: InstancePlacement { hosting, ..self.placed }, ..self })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstancePlacement<Machine = Id<{ Kind::Machine }>> {
    #[serde(flatten)]
    pub hosting: Hosting<Machine>,
    pub major: Option<NonZero<u16>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Hosting<Machine = Id<{ Kind::Machine }>> {
    Machine { engine: ServiceEngine, on: Machine },
    Provider(HostedService),
    Unserved(ServiceEngine),
}

impl<Machine> Hosting<Machine> {
    #[must_use]
    pub fn run_by(engine: ServiceEngine, on: Machine) -> Self { if engine.is_runnable() { Self::Machine { engine, on } } else { Self::Unserved(engine) } }
}

impl<Machine> InstancePlacement<Machine> {
    #[must_use]
    pub const fn machine(&self) -> Option<&Machine> {
        match &self.hosting {
            Hosting::Machine { on, .. } => Some(on),
            Hosting::Provider(_) | Hosting::Unserved(_) => None,
        }
    }
}

pub trait ServicePlacement {
    fn engine(&self) -> Option<ServiceEngine>;

    fn provider(&self) -> Option<&HostedService> { None }
}

impl ServicePlacement for ServiceEngine {
    fn engine(&self) -> Option<ServiceEngine> { Some(*self) }
}

impl<Machine> ServicePlacement for InstancePlacement<Machine> {
    fn engine(&self) -> Option<ServiceEngine> {
        match self.hosting {
            Hosting::Machine { engine, .. } | Hosting::Unserved(engine) => Some(engine),
            Hosting::Provider(_) => None,
        }
    }

    fn provider(&self) -> Option<&HostedService> {
        match &self.hosting {
            Hosting::Machine { .. } | Hosting::Unserved(_) => None,
            Hosting::Provider(offering) => Some(offering),
        }
    }
}

impl<P: ServicePlacement> Instance<P> {
    pub fn postgres_installation(&self) -> Result<Option<Installation>, InvalidSettings> {
        (self.placed.engine() == Some(ServiceEngine::Postgres)).then(|| installation(self.shares.iter().filter_map(Share::database))).transpose()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn hosted_service<'scope>(document: &'scope Document, environment: &'scope Environment, category: ServiceKind) -> Option<&'scope HostedService> {
    iter::chain(&environment.hosted, &document.hosted).find(|offering| offering.terms().serves == category)
}

#[must_use]
pub fn reverse_proxy<P>(machine: Option<&Name>, placed: impl FnOnce(ServiceEngine) -> P) -> Instance<P> {
    let name = machine.map_or_else(|| instance(ServiceKind::ReverseProxy), |machine| derived(ServiceKind::ReverseProxy, machine.as_ref()));
    Instance { name, declared: None, category: ServiceKind::ReverseProxy, shares: Vec::new(), placed: placed(ServiceEngine::Traefik) }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use assignment::{instances, local_instances};
pub use names::{NativeNames, resource_name};
pub(crate) use names::{collisions, sender_role};
pub(crate) use requests::{connection_copies, owned};
pub use shares::{BucketPolicy, DeliveryMode, MessageBinding, Share, ShareKind};
