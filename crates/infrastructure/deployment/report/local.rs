use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, HealthStatusEnum, PortBinding};
use itertools::Itertools;
use serde_json::Value;
use zirbana::errors::grouped;
use zirbana::project::Document;
use zirbana_docker::Label;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Run};
use zirbana_placement::{PlanError, resources};
use zirbana_provisioning::graph::{self, Interruption, Reason};
use zirbana_service_manager::plan as supervisor;

use super::ObservedContainer;
use crate::development::guest::Needed;
use crate::host::paths::LIMA_INSTANCE;
use crate::machines::bootstrap::Installation;
use crate::ownership::{WorkloadLabel, labelled};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const BLOCKED: &str = "blocked by supervisor overrides";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    pub action: &'static str,
    pub subject: String,
    pub reason: Reason = Reason::Requested,
    pub interruption: Interruption = Interruption::None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EFFECTS]

impl Effect {
    #[must_use]
    pub fn of(change: &Change) -> Option<Self> {
        let subject = change.resources().first().to_string();
        let (action, interruption) = match change {
            Change::Pull(image) => return Some(Self { action: "pull", subject: format!("image {image}"), .. }),
            Change::CreateNetwork(_) | Change::CreateVolume(_) => ("create", Interruption::None),
            Change::Install(members) if members.iter().all(|member| member.predecessor.is_none()) => ("create", Interruption::None),
            Change::Install(members) if members.len() > NonZero::<usize>::MIN => ("replace", Interruption::Service),
            Change::Install(_) => ("recreate", Interruption::Service),
            Change::Keep { run: Some(Run::Start), .. } => ("start", Interruption::None),
            Change::Keep { update: Some(_), .. } => ("update", Interruption::None),
            Change::Keep { run: Some(Run::Probe), .. } => ("probe", Interruption::None),
            Change::Keep { update: None, run: None, .. } => return None,
            Change::Settle { .. } => ("settle", Interruption::Unknown),
            Change::Remove { .. } => ("remove", Interruption::Service),
        };
        Some(Self { action, subject, interruption, .. })
    }

    fn supervised(kind: &str, change: &supervisor::Change) -> Option<Self> {
        let (action, interruption) = match change.action {
            supervisor::Action::Start(_) => ("start", Interruption::None),
            supervisor::Action::Restart(_) => ("restart", Interruption::Service),
            supervisor::Action::Install(_) => ("install", Interruption::None),
            supervisor::Action::Remove(_) => ("remove", Interruption::Service),
            supervisor::Action::Overridden(_) => (BLOCKED, Interruption::None),
            supervisor::Action::Unchanged => return None,
        };
        Some(Self { action, subject: format!("{kind} {}", change.service.name), interruption, .. })
    }
}

pub fn supervised<'plan>(kind: &str, plan: &'plan supervisor::Plan) -> impl Iterator<Item = (&'plan str, Effect)> {
    plan.stages().flatten().filter_map(move |change| Some((change.service.name.as_str(), Effect::supervised(kind, change)?)))
}

#[must_use]
pub fn installed(Installation { version, scope, differs, timer }: &Installation) -> Vec<Effect> {
    let copy = differs.then(|| Effect { action: "install", subject: format!("engine {version} {scope}"), .. });
    copy.into_iter().chain(supervised("timer", timer).map(|(_, effect)| effect)).collect()
}

#[must_use]
pub fn guest(Needed { needs_tools, change }: &Needed, restarted: &[String]) -> Vec<Effect> {
    let subject = || format!("guest {LIMA_INSTANCE}");
    let declared = |settings: &serde_json::Map<String, Value>| Reason::Declared(settings.keys().cloned().collect());
    let tools = needs_tools.then(|| Effect { action: "install", subject: "program Lima".to_owned(), reason: Reason::Missing, .. });
    let guest = match change {
        Some(zirbana_lima::Change::Create) => Some(Effect { action: "create", subject: subject(), reason: Reason::Missing, .. }),
        Some(zirbana_lima::Change::Start) => Some(Effect { action: "start", subject: subject(), reason: Reason::Stopped, .. }),
        Some(zirbana_lima::Change::Restart(settings)) if settings.is_empty() => Some(Effect { action: "restart", subject: subject(), reason: Reason::Unfinished, interruption: Interruption::Service }),
        Some(zirbana_lima::Change::Edit(settings)) => Some(Effect { action: "edit and start", subject: subject(), reason: declared(settings), .. }),
        Some(zirbana_lima::Change::Restart(settings)) => Some(Effect { action: "restart", subject: subject(), reason: declared(settings), interruption: Interruption::Service }),
        None if *needs_tools => Some(Effect { action: "planned once its programs are installed", subject: subject(), .. }),
        Some(zirbana_lima::Change::Unchanged) | None => None,
    };
    let containers = restarted.iter().map(|container| Effect { action: "restart", subject: format!("container `{container}`"), interruption: Interruption::Service, .. });
    guest.into_iter().chain(tools).chain(containers).collect()
}

#[must_use]
pub fn stated<Address>(change: graph::Change<Address, Value>, effects: &[Effect]) -> graph::Change<Address, Value> {
    let Some(first) = effects.first() else { return change };
    let work = grouped::<_, _, Vec<_>>(effects.iter().map(|effect| (effect.action.to_owned(), [effect.subject.clone()]))).into_iter().collect();
    let interruption = [Interruption::Service, Interruption::Unknown].into_iter().find(|held| effects.iter().any(|effect| effect.interruption == *held));
    graph::Change { action: graph::Action::Update, reason: first.reason.clone(), work, interruption: interruption.unwrap_or(Interruption::None), ..change }
}

// --- [OBSERVATION]

pub(crate) fn runs(document: &Document) -> Result<Vec<resources::Run<()>>, PlanError> {
    document.apps.iter().flat_map(|app| app.processes().map(move |(name, process)| resources::Run::local(app, name, process))).collect()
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
