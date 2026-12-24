use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, ContainerStateStatusEnum, HealthStatusEnum};
use serde::Serialize;
use zirbana::errors::grouped;
use zirbana_docker::Label;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_registry::PinnedImage;

use super::{Local, ObservedContainer};
use crate::development::cleanup::Installation;
use crate::ownership::{WorkloadLabel, labelled};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub struct Effects {
    pub guest: Option<Action>,
    pub restarted: Vec<Effect>,
    pub engine: Vec<Effect>,
    pub containers: Option<Vec<Effect>>,
    pub services: Vec<Effect>,
    pub daemons: Vec<Effect>,
}

#[derive(Debug, Serialize)]
pub struct Effect {
    pub kind: Resource,
    pub name: String,
    pub change: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum Resource {
    Engine,
    Timer,
    Container,
    Service,
    Daemon,
    Network,
    Volume,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Action {
    Create,
    Recreate,
    Replace,
    Start,
    Restart,
    Update,
    Probe,
    Remove,
    Unchanged,
    Pull,
    Load,
    Reload,
    Write,
    #[display("edit and start")]
    EditAndStart,
    #[display("blocked by supervisor overrides")]
    Blocked,
    #[display("reconcile shares")]
    Reconcile,
    #[display("reconcile once Docker and published ports are known")]
    Deferred,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn observed(seen: &Observation) -> BTreeMap<String, ObservedContainer> {
    let snapshot = |container: &ContainerInspectResponse| {
        let state = container.state.as_ref();
        let ports = (state.and_then(|state| state.running) == Some(true))
            .then(|| container.network_settings.as_ref().and_then(|settings| settings.ports.as_ref()))
            .flatten()
            .into_iter()
            .flatten()
            .filter_map(|(port, bindings)| {
                let addresses = bindings
                    .as_ref()?
                    .iter()
                    .filter_map(|binding| {
                        let address = binding.host_ip.as_deref()?.parse::<core::net::IpAddr>().ok()?;
                        let published = binding.host_port.as_deref()?.parse::<NonZero<u16>>().ok()?;
                        Some(core::net::SocketAddr::new(address, published.get()))
                    })
                    .collect::<Vec<_>>();
                (!addresses.is_empty()).then_some((port.clone(), addresses))
            })
            .collect();
        let status = state.and_then(|state| state.status).filter(|status| *status != ContainerStateStatusEnum::EMPTY);
        let health = state.and_then(|state| state.health.as_ref()).and_then(|health| health.status).filter(|value| *value != HealthStatusEnum::EMPTY);
        let exit_code =
            state.filter(|state| matches!(state.status, Some(ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::DEAD | ContainerStateStatusEnum::STOPPED))).and_then(|state| state.exit_code);
        ObservedContainer { status, health, exit_code, ports }
    };
    let named = seen.containers.iter().filter_map(|container| {
        let labels = container.config.as_ref()?.labels.as_ref();
        let identity = labelled(labels, WorkloadLabel::Application).or_else(|| labelled(labels, Label::Name)).filter(|name| !name.is_empty())?;
        Some((identity, [container]))
    });
    grouped::<_, _, Vec<_>>(named)
        .into_iter()
        .flat_map(|(identity, mut containers)| {
            let multiple = containers.len() > 1;
            containers.sort_unstable_by_key(|container| (&container.name, &container.id));
            containers.into_iter().enumerate().map(move |(index, container)| {
                let key = match (multiple, container.name.as_deref()) {
                    (false, _) => identity.to_owned(),
                    (true, Some(name)) if !name.is_empty() => format!("{identity} ({})", name.trim_start_matches('/')),
                    (true, _) => format!("{identity} (#{})", index + 1),
                };
                (key, snapshot(container))
            })
        })
        .collect()
}

pub(super) fn effects<C>(local: &Local<C>) -> Effects
where for<'any> &'any C: Into<Option<&'any Plan>> {
    let Local { guest, restarted, install, acquisitions, containers, services, deferred_services, daemons } = local;
    let row = |kind, name, change| Effect { kind, name, change };
    let action = |act: &zirbana_service_manager::plan::Action| match act {
        zirbana_service_manager::plan::Action::Start(_) => Action::Load,
        zirbana_service_manager::plan::Action::Restart(_) => Action::Reload,
        zirbana_service_manager::plan::Action::Install(_) => Action::Write,
        zirbana_service_manager::plan::Action::Unchanged => Action::Unchanged,
        zirbana_service_manager::plan::Action::Remove(_) => Action::Remove,
        zirbana_service_manager::plan::Action::Overridden(_) => Action::Blocked,
    };
    let engine = install
        .iter()
        .flat_map(|Installation { version, scope, differs, timer }| {
            let copy = row(Resource::Engine, format!("{version} {scope}"), if *differs { Action::Write } else { Action::Unchanged });
            iter::chain([copy], timer.stages().flatten().map(|change| row(Resource::Timer, change.service.name.clone(), action(&change.action))))
        })
        .collect();
    let guest = guest.as_ref().map(|change| match change {
        zirbana_lima::Change::Edit { running: true, .. } => Action::Restart,
        zirbana_lima::Change::Edit { running: false, .. } => Action::EditAndStart,
        zirbana_lima::Change::Create | zirbana_lima::Change::Start => Action::Start,
        zirbana_lima::Change::Unchanged => Action::Unchanged,
    });
    let restarted = restarted.iter().map(|name| row(Resource::Container, name.clone(), Action::Restart)).collect();
    let actions = containers.into().map(|plan| actions(acquisitions, plan));
    let services = services.iter().map(|name| row(Resource::Service, name.to_string(), if *deferred_services { Action::Deferred } else { Action::Reconcile })).collect();
    let daemons = daemons.stages().flatten().map(|change| row(Resource::Daemon, change.service.name.clone(), action(&change.action))).collect();
    Effects { guest, restarted, engine, containers: actions, services, daemons }
}

fn actions(acquisitions: &[PinnedImage], Plan { create, levels, remove, .. }: &Plan) -> Vec<Effect> {
    let row = |kind, name, change| Effect { kind, name, change };
    let changes = create.iter().chain(levels.iter().flatten()).chain(remove).map(|change| {
        let (kind, name, act) = match change {
            Change::Replace { name, members } if members.iter().all(|unit| matches!(unit, Change::Create(_))) => (Resource::Service, name.as_str(), Action::Create),
            Change::Replace { name, .. } => (Resource::Service, name.as_str(), Action::Replace),
            Change::CreateNetwork(network) => (Resource::Network, network.name.as_str(), Action::Create),
            Change::RemoveNetwork { name, .. } => (Resource::Network, name.as_str(), Action::Remove),
            Change::CreateVolume { name, .. } => (Resource::Volume, name.as_str(), Action::Create),
            Change::Create(made) => (Resource::Container, made.name.as_str(), Action::Create),
            Change::Recreate { spec, .. } => (Resource::Container, spec.name.as_str(), Action::Recreate),
            Change::Start { spec, .. } => (Resource::Container, spec.name.as_str(), Action::Start),
            Change::Update { name, .. } => (Resource::Container, name.as_str(), Action::Update),
            Change::Unchanged { name } => (Resource::Container, name.as_str(), Action::Unchanged),
            Change::Probe { spec, .. } => (Resource::Container, spec.name.as_str(), Action::Probe),
            Change::Remove { name, .. } => (Resource::Container, name.as_str(), Action::Remove),
        };
        row(kind, name.to_owned(), act)
    });
    acquisitions.iter().map(|image| row(Resource::Image, image.to_string(), Action::Pull)).chain(changes).collect()
}

// --- [DISPLAY] -------------------------------------------------------------------------

impl<C> fmt::Display for Local<C>
where for<'local> &'local C: Into<Option<&'local Plan>>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { effects(self).fmt(f) }
}

impl Effects {
    pub(super) fn executing(&mut self, operations: &crate::services::ports::Operations) { self.containers = Some(actions(&operations.images, &operations.plan)); }
}

impl fmt::Display for Effects {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let line = |out: &mut fmt::Formatter<'_>, Effect { kind, name, change }: &Effect| writeln!(out, "{kind} {name}: {change}");
        self.guest.iter().try_for_each(|change| writeln!(f, "guest: {change}"))?;
        self.restarted.iter().chain(&self.engine).try_for_each(|change| line(f, change))?;
        match &self.containers {
            Some(changes) => changes.iter().try_for_each(|change| line(f, change))?,
            None => writeln!(f, "containers: planned once Docker answers")?,
        }
        self.services.iter().chain(&self.daemons).try_for_each(|change| line(f, change))
    }
}
