use core::net::SocketAddr;
use core::num::NonZero;
use core::{fmt, iter};
use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, HealthStatusEnum, PortBinding};
use itertools::Itertools;
use serde_json::Value;
use zirbana::errors::grouped;
use zirbana::project::Document;
use zirbana_docker::Label;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{self, Change, Run};
use zirbana_placement::{PlanError, resources};

use super::ObservedContainer;
use crate::development::guest::Needed;
use crate::machines::bootstrap::Installation;
use crate::ownership::{WorkloadLabel, labelled};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::Display)]
#[display("{kind} {name}")]
pub struct Effect {
    pub kind: Resource,
    pub name: String,
    pub change: Action,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum Resource {
    Program,
    Guest,
    Engine,
    Timer,
    Container,
    Service,
    Daemon,
    Network,
    Volume,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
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
    Install,
    Load,
    Reload,
    Write,
    #[display("edit and start")]
    EditAndStart,
    #[display("blocked by supervisor overrides")]
    Blocked,
    #[display("settle an unfinished replacement")]
    Settle,
    #[display("planned once its programs are installed")]
    Deferred,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn runs(document: &Document) -> Result<Vec<resources::Run<()>>, PlanError> {
    document.apps.iter().flat_map(|app| app.processes().map(move |(name, process)| resources::Run::local(app, name, process))).collect()
}

#[must_use]
pub fn work<'effect>(effects: impl IntoIterator<Item = &'effect Effect>) -> Value {
    let changing = effects.into_iter().filter(|effect| effect.is_changing()).map(|effect| (effect.change.to_string(), [effect.to_string()]));
    grouped::<_, _, Vec<_>>(changing).into_iter().collect()
}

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

pub(crate) fn guest(name: &str, Needed { needs_tools, change }: &Needed, restarted: &[String]) -> Vec<Effect> {
    let tools = needs_tools.then(|| Effect::new(Resource::Program, "Lima", Action::Install));
    let change = change.as_ref().map(Action::from).or_else(|| needs_tools.then_some(Action::Deferred)).map(|change| Effect::new(Resource::Guest, name, change));
    tools.into_iter().chain(change).chain(restarted.iter().map(|container| Effect::new(Resource::Container, container, Action::Restart))).collect()
}

#[must_use]
pub fn installed(Installation { version, scope, differs, timer }: &Installation) -> Vec<Effect> {
    let copy = Effect::new(Resource::Engine, format_args!("{version} {scope}"), if *differs { Action::Write } else { Action::Unchanged });
    iter::once(copy).chain(supervised(Resource::Timer, timer)).collect()
}

#[must_use]
pub fn supervised(kind: Resource, plan: &zirbana_service_manager::plan::Plan) -> Vec<Effect> {
    plan.stages().flatten().map(|change| Effect::new(kind, &change.service.name, (&change.action).into())).collect()
}

impl Effect {
    pub(crate) fn is_changing(&self) -> bool { self.change != Action::Unchanged }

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
