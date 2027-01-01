use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use nonempty_collections::NEBTreeSet;
use serde::{Deserialize, Serialize};
use url::Host;
use zirbana::errors::Site;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::Name;
use zirbana::quantities::{Cpus, Size};
use zirbana::reference::{Address, ComputeTarget, Id, Kind, Segment};
use zirbana::values::SettingValue;
use zirbana_postgres::installation::{Installation, InvalidSettings, POOLER, POOLER_PORT};
use zirbana_reachability::paths::{Binding, Endpoint, Listener, Transport, Trust};

use self::names::server_name;
use crate::candidates::{Assignment, Candidates, Located};
use crate::catalog::{ServiceEngine, instance, interface};
use crate::inventory::FailureDomain;
use crate::postgres::installation;

// --- [MODULES] -------------------------------------------------------------------------

mod instances;
mod names;
mod requests;
mod shares;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait ServicePlacement {
    fn engine(&self) -> Option<ServiceEngine>;
    fn provider(&self) -> Option<&HostedService>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[expect(unevaluated_default_field_value, reason = "Each default names no type parameter, so every instance evaluates it alike")]
pub struct Instance<H = ServiceEngine> {
    pub name: Name,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub declared: Option<Id<{ Kind::Instance }>> = None,
    pub category: ServiceKind,
    pub shares: Vec<Share> = Vec::new(),
    pub hosting: H,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<Size> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpus: Option<Cpus> = None,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub volume: Option<Id<{ Kind::Volume }>> = None,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, SettingValue> = BTreeMap::new(),
}

impl<H> Instance<H> {
    pub const fn name(&self) -> &Name { &self.name }
    pub fn address(&self) -> Address { self.declared.as_ref().map_or_else(|| Segment::Instance(self.name.clone()).into(), Address::from) }

    pub(crate) fn site(&self, within: &Address) -> Site {
        let owner = self.declared.as_ref().map(Address::from).or_else(|| self.shares.first().map(|share| share.owner.clone()));
        Site::from(owner.unwrap_or_else(|| within.clone()))
    }
}

impl<H: ServicePlacement> Instance<H> {
    pub fn postgres_installation(&self) -> Result<Option<Installation>, InvalidSettings> {
        (self.hosting.engine() == Some(ServiceEngine::Postgres)).then(|| installation(self.shares.iter().filter_map(Share::database))).transpose()
    }

    pub fn listener<Project: Ord>(
        &self,
        binding: Binding<Project>,
        proxy: Option<&Name>,
        published: &BTreeMap<NonZero<u16>, NonZero<u16>>,
        trust: Option<&Trust>,
        named: impl Fn(&str) -> String,
    ) -> Option<Listener<Project>> {
        let engine = self.hosting.engine()?;
        let tls_port = trust.and_then(|_| engine.tls_port());
        let server = engine.port().into_iter().map(|inside| (inside, engine.to_string(), self.name.to_string()));
        let pooler = published.contains_key(&POOLER_PORT).then(|| (POOLER_PORT, POOLER.to_owned(), format!("{}-{POOLER}", self.name)));
        let ports = server.chain(pooler).map(|(inside, name, container)| {
            let (host, port) = match &binding {
                Binding::Bridge { .. } if interface(self.category).is_proxied => (proxy.map(|proxy| named(proxy.as_ref())), published.get(&inside).copied()),
                Binding::Bridge { .. } => (Some(named(&container)), Some(inside)),
                Binding::Loopback | Binding::Address { .. } | Binding::Internet { .. } => (None, published.get(&tls_port.unwrap_or(inside)).copied()),
            };
            (name, Endpoint { transport: trust.cloned().map_or(Transport::Plain, Transport::Tls), host: host.map(Host::Domain), port, .. })
        });
        let ports = ports.collect();
        Some(Listener::new(binding, ports))
    }
}

impl Instance<Hosting> {
    pub fn on(&self, machine: &Name) -> Option<Instance> {
        let hosting = self.hosting.engine().filter(|_| self.hosting.runs_on(machine))?;
        Some(Instance { hosting, ..self.clone() })
    }
}

impl Instance<Hosting<Candidates>> {
    pub(crate) fn assigned(self, machines: impl FnOnce(&Address) -> BTreeSet<Id<{ Kind::Machine }>>) -> Option<Instance<Hosting>> {
        let address = self.address();
        let hosting = match self.hosting {
            Hosting::Machines { engine, .. } => Hosting::Machines { engine, on: NEBTreeSet::try_from_set(machines(&address))? },
            Hosting::Provider { offering, major } => Hosting::Provider { offering, major },
            Hosting::Unserved(engine) => Hosting::Unserved(engine),
        };
        Some(Instance { hosting, ..self })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Hosting<Members = NEBTreeSet<Id<{ Kind::Machine }>>> {
    Machines { engine: ServiceEngine, on: Members },
    Provider { offering: HostedService, major: Option<NonZero<u16>> },
    Unserved(ServiceEngine),
}

impl<Members> Hosting<Members> {
    pub fn self_hosted(engine: ServiceEngine, on: Members) -> Self { if engine.is_runnable() { Self::Machines { engine, on } } else { Self::Unserved(engine) } }

    pub fn major(&self) -> Option<NonZero<u16>> {
        match self {
            Self::Machines { engine, .. } => Some(engine.major()),
            Self::Provider { major, .. } => *major,
            Self::Unserved(_) => None,
        }
    }
}

impl Hosting {
    pub fn machines(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> + Clone {
        let members = if let Self::Machines { on, .. } = self { Some(on) } else { None };
        members.into_iter().flatten()
    }

    pub fn sole_machine(&self) -> Option<&Id<{ Kind::Machine }>> { self.machines().exactly_one().ok() }
    pub fn runs_on(&self, machine: &Name) -> bool { self.machines().any(|on| on.name() == machine) }

    pub fn outside<'domains>(&self, machine: &Name, domain: impl Fn(&Name) -> Option<&'domains FailureDomain>) -> impl Iterator<Item = &Id<{ Kind::Machine }>> {
        let lost = domain(machine);
        self.machines().filter(move |other| other.name() != machine && lost.zip(domain(other.name())).is_some_and(|(lost, other)| lost != other))
    }

    pub fn exposed<'domains>(&self, count: usize, domain: impl Fn(&Name) -> Option<&'domains FailureDomain>) -> Vec<&Id<{ Kind::Machine }>> {
        self.machines().filter(|machine| self.outside(machine.name(), &domain).count() < count).collect()
    }
}

impl<Members: Located> Located for Hosting<Members> {
    fn places(&self) -> Assignment {
        match self {
            Self::Machines { on, .. } => on.places(),
            Self::Provider { .. } | Self::Unserved(_) => Assignment::default(),
        }
    }
}

impl<Members> ServicePlacement for Hosting<Members> {
    fn engine(&self) -> Option<ServiceEngine> {
        match self {
            Self::Machines { engine, .. } | Self::Unserved(engine) => Some(*engine),
            Self::Provider { .. } => None,
        }
    }

    fn provider(&self) -> Option<&HostedService> {
        match self {
            Self::Provider { offering, .. } => Some(offering),
            Self::Machines { .. } | Self::Unserved(_) => None,
        }
    }
}

impl<Members: Located> From<&Hosting<Members>> for Hosting<BTreeSet<Id<{ Kind::Machine }>>> {
    fn from(hosting: &Hosting<Members>) -> Self {
        match hosting {
            Hosting::Machines { engine, on } => Self::Machines { engine: *engine, on: on.places().occupied().into_keys().filter_map(ComputeTarget::try_as_machine).collect() },
            Hosting::Provider { offering, major } => Self::Provider { offering: offering.clone(), major: *major },
            Hosting::Unserved(engine) => Self::Unserved(*engine),
        }
    }
}

impl From<&ServiceEngine> for Hosting<BTreeSet<Id<{ Kind::Machine }>>> {
    fn from(&engine: &ServiceEngine) -> Self { Self::self_hosted(engine, BTreeSet::new()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn reverse_proxy<H>(machine: Option<&Name>, hosting: impl FnOnce(ServiceEngine) -> H) -> Instance<H> {
    let name = machine.map_or_else(|| instance(ServiceKind::ReverseProxy), |machine| server_name(ServiceKind::ReverseProxy, machine.as_ref()));
    Instance { name, category: ServiceKind::ReverseProxy, hosting: hosting(ServiceEngine::Traefik), .. }
}

impl ServicePlacement for ServiceEngine {
    fn engine(&self) -> Option<ServiceEngine> { Some(*self) }
    fn provider(&self) -> Option<&HostedService> { None }
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub(crate) use instances::instances;
pub(crate) use names::collisions;
pub use names::{NativeNames, resource_name};
pub use shares::{BucketPolicy, DatabaseShare, Delivery, DirectSender, MessageBinding, Share, ShareKind};
