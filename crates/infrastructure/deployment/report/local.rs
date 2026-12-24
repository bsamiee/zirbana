use core::net::SocketAddr;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, HealthStatusEnum, PortBinding};
use itertools::Itertools;
use serde::Serialize;
use zirbana_docker::Label;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{self, Change, Plan, Run};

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

#[derive(Debug, Serialize, derive_more::Display)]
#[display("{kind} {name}: {change}")]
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
    #[display("settle an unfinished replacement")]
    Settle,
    #[display("reconcile shares")]
    Reconcile,
    #[display("reconcile once Docker and published ports are known")]
    Deferred,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn observed(seen: &Observation) -> BTreeMap<String, ObservedContainer> {
    let named = seen.containers.iter().filter_map(|container| {
        let identity = labelled(labels(container), WorkloadLabel::Application).or_else(|| labelled(labels(container), Label::Name)).filter(|name| !name.is_empty())?;
        Some((identity, container))
    });
    let copies = named.clone().counts_by(|(identity, _)| identity);
    let distinct = |(identity, container): (&str, &ContainerInspectResponse)| match name_of(container).filter(|_| copies.get(identity).is_some_and(|&copies| copies > 1)) {
        Some(name) => (format!("{identity} ({name})"), container.into()),
        None => (identity.to_owned(), container.into()),
    };
    named.map(distinct).collect()
}

impl From<&ContainerInspectResponse> for ObservedContainer {
    fn from(container: &ContainerInspectResponse) -> Self {
        let state = container.state.as_ref();
        let published = container.network_settings.as_ref().and_then(|settings| settings.ports.as_ref()).filter(|_| state.and_then(|state| state.running) == Some(true));
        let address = |binding: &PortBinding| {
            let port = binding.host_port.as_deref()?.parse::<NonZero<u16>>().ok()?;
            Some(SocketAddr::new(binding.host_ip.as_deref()?.parse().ok()?, port.get()))
        };
        let ports = published.into_iter().flatten().map(|(port, bindings)| (port.clone(), bindings.iter().flatten().filter_map(address).collect::<Vec<_>>()));
        let ended = |held: &&ContainerState| matches!(held.status, Some(ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::DEAD | ContainerStateStatusEnum::STOPPED));
        Self {
            status: state.and_then(|state| state.status).filter(|status| *status != ContainerStateStatusEnum::EMPTY),
            health: state.and_then(|state| state.health.as_ref()?.status).filter(|health| *health != HealthStatusEnum::EMPTY),
            exit_code: state.filter(ended).and_then(|state| state.exit_code),
            ports: ports.filter(|(_, addresses)| !addresses.is_empty()).collect(),
        }
    }
}

pub(super) fn effects(local: &Local) -> Effects {
    let Local { guest, restarted, install, containers, services, deferred_services, daemons } = local;
    let engine = |Installation { version, scope, differs, timer }: &Installation| {
        let copy = Effect::new(Resource::Engine, format_args!("{version} {scope}"), if *differs { Action::Write } else { Action::Unchanged });
        iter::chain([copy], timer.stages().flatten().map(|change| Effect::new(Resource::Timer, &change.service.name, (&change.action).into()))).collect::<Vec<_>>()
    };
    let reconcile = if *deferred_services { Action::Deferred } else { Action::Reconcile };
    Effects {
        guest: guest.as_ref().map(Action::from),
        restarted: restarted.iter().map(|name| Effect::new(Resource::Container, name, Action::Restart)).collect(),
        engine: install.iter().flat_map(engine).collect(),
        containers: containers.as_ref().map(actions),
        services: services.iter().map(|name| Effect::new(Resource::Service, name, reconcile)).collect(),
        daemons: daemons.stages().flatten().map(|change| Effect::new(Resource::Daemon, &change.service.name, (&change.action).into())).collect(),
    }
}

fn actions(plan: &Plan) -> Vec<Effect> { plan.steps.iter().map(|step| (&step.change).into()).collect() }

impl Effect {
    fn new(kind: Resource, name: impl fmt::Display, change: Action) -> Self { Self { kind, name: name.to_string(), change } }
}

impl From<&Change> for Effect {
    fn from(change: &Change) -> Self {
        let (kind, name, act): (_, &dyn fmt::Display, _) = match change {
            Change::Pull(image) => (Resource::Image, image, Action::Pull),
            Change::CreateNetwork(network) => (Resource::Network, &network.name, Action::Create),
            Change::CreateVolume(volume) => (Resource::Volume, &volume.name.as_deref().unwrap_or_default(), Action::Create),
            Change::Install(members) => {
                let is_set = members.len() > NonZero::<usize>::MIN;
                let replaced = if is_set { Action::Replace } else { Action::Recreate };
                let act = if members.iter().any(|member| member.predecessor.is_some()) { replaced } else { Action::Create };
                (if is_set { Resource::Service } else { Resource::Container }, &members.first().spec.name, act)
            }
            Change::Keep { spec, update, run, .. } => {
                let act = match (run, update) {
                    (Some(Run::Start), _) => Action::Start,
                    (_, Some(_)) => Action::Update,
                    (Some(Run::Probe), None) => Action::Probe,
                    (None, None) => Action::Unchanged,
                };
                (Resource::Container, &spec.name, act)
            }
            Change::Settle { name, .. } => (Resource::Container, name, Action::Settle),
            Change::Remove { resource: plan::Resource::Network(name), .. } => (Resource::Network, name, Action::Remove),
            Change::Remove { resource: plan::Resource::Container(name) | plan::Resource::Image(name) | plan::Resource::Replacement(name) | plan::Resource::Volume(name), .. } =>
                (Resource::Container, name, Action::Remove),
        };
        Self::new(kind, name, act)
    }
}

impl From<&zirbana_lima::Change> for Action {
    fn from(change: &zirbana_lima::Change) -> Self {
        match change {
            zirbana_lima::Change::Edit { running: true, .. } => Self::Restart,
            zirbana_lima::Change::Edit { running: false, .. } => Self::EditAndStart,
            zirbana_lima::Change::Create | zirbana_lima::Change::Start => Self::Start,
            zirbana_lima::Change::Unchanged => Self::Unchanged,
        }
    }
}

impl From<&zirbana_service_manager::plan::Action> for Action {
    fn from(action: &zirbana_service_manager::plan::Action) -> Self {
        match action {
            zirbana_service_manager::plan::Action::Start(_) => Self::Load,
            zirbana_service_manager::plan::Action::Restart(_) => Self::Reload,
            zirbana_service_manager::plan::Action::Install(_) => Self::Write,
            zirbana_service_manager::plan::Action::Unchanged => Self::Unchanged,
            zirbana_service_manager::plan::Action::Remove(_) => Self::Remove,
            zirbana_service_manager::plan::Action::Overridden(_) => Self::Blocked,
        }
    }
}

impl Effects {
    pub(super) fn executing(&mut self, operations: &crate::services::ports::Operations) { self.containers = Some(actions(&operations.plan)); }
}

// --- [DISPLAY] -------------------------------------------------------------------------

impl fmt::Display for Effects {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.guest.iter().try_for_each(|change| writeln!(f, "guest: {change}"))?;
        self.restarted.iter().chain(&self.engine).try_for_each(|effect| writeln!(f, "{effect}"))?;
        match &self.containers {
            Some(effects) => effects.iter().try_for_each(|effect| writeln!(f, "{effect}"))?,
            None => writeln!(f, "containers: planned once Docker answers")?,
        }
        self.services.iter().chain(&self.daemons).try_for_each(|effect| writeln!(f, "{effect}"))
    }
}
