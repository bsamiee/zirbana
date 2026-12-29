use std::collections::BTreeMap;

use bollard::models::{ContainerInspectResponse, ContainerState, ContainerStateStatusEnum, HealthStatusEnum};
use itertools::Itertools;
use serde_json::Value;
use zirbana::errors::grouped;
use zirbana_docker::containers::ports::served;
use zirbana_docker::containers::{labels, name_of};
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Resource, Run};
use zirbana_docker::projects::replacement::Member;
use zirbana_machine::docker;
use zirbana_provisioning::graph::{self, Interruption, Reason};
use zirbana_service_manager::plan::{Action, Plan};

use super::ObservedContainer;
use crate::host::ownership::Component;
use crate::host::paths::LIMA_INSTANCE;
use crate::machines::bootstrap::Installation;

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

impl Effect {
    #[must_use]
    pub fn of(change: &Change) -> Vec<Self> {
        let effect = |action, interruption| Self { action, subject: change.resources().first().to_string(), interruption, .. };
        match change {
            Change::Pull(image) => vec![Self { action: "pull", subject: format!("image {image}"), .. }],
            Change::Install(members) => members.iter().map(Self::container).collect(),
            Change::CreateNetwork(_) | Change::CreateVolume(_) => vec![effect("create", Interruption::None)],
            Change::Keep { update, networks, files, run, .. } => {
                let run = run.map(|run| match run {
                    Run::Start => "start",
                    Run::Probe => "probe",
                });
                update
                    .iter()
                    .map(|_| "update")
                    .chain(networks.iter().map(|_| "change networks of"))
                    .chain(files.iter().map(|_| "update files of"))
                    .chain(run)
                    .map(|action| effect(action, Interruption::None))
                    .collect()
            }
            Change::Settle { .. } => vec![effect("settle", Interruption::Unknown)],
            Change::Remove { .. } => vec![effect("remove", Interruption::Service)],
        }
    }

    fn container(Member { spec, predecessor, reasons, .. }: &Member) -> Self {
        let subject = Resource::Container(spec.name.clone()).to_string();
        match predecessor {
            None => Self { action: "create", subject, .. },
            Some(_) => Self { action: "recreate", subject: format!("{subject} ({})", reasons.iter().format(", ")), interruption: Interruption::Service, .. },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EFFECTS]

pub fn supervised(kind: &str, plan: &Plan) -> impl Iterator<Item = Effect> {
    plan.stages().flatten().filter_map(move |change| {
        let (action, interruption) = match change.action {
            Action::Start => ("start", Interruption::None),
            Action::Restart => ("restart", Interruption::Service),
            Action::Reload => ("reload", Interruption::None),
            Action::Stop => ("stop and install", Interruption::Service),
            Action::Install => ("install", Interruption::None),
            Action::Remove => ("remove", Interruption::Service),
            Action::Overridden(_) => (BLOCKED, Interruption::None),
            Action::Unchanged => return None,
        };
        Some(Effect { action, subject: format!("{kind} {}", change.service.name), interruption, .. })
    })
}

#[must_use]
pub fn installed(Installation { scope, engine, timer }: &Installation) -> Vec<Effect> {
    let engine = engine.as_ref().map(|version| Effect { action: "install", subject: format!("engine {version} {scope}"), .. });
    engine.into_iter().chain(supervised("timer", timer)).collect()
}

pub fn engine(missing: &[docker::Change]) -> impl Iterator<Item = Effect> {
    let subject = "Docker Engine";
    missing.iter().filter_map(move |change| {
        let (action, subject, reason) = match change {
            docker::Change::Install | docker::Change::Update => ("install", subject.to_owned(), Reason::Missing),
            docker::Change::Start => ("start", subject.to_owned(), Reason::Stopped),
            docker::Change::AddToGroup => ("add", format!("this user to the group `{}`", docker::GROUP), Reason::Missing),
            docker::Change::Reconnect => return None,
        };
        Some(Effect { action, subject, reason, .. })
    })
}

#[must_use]
pub fn guest(needs_tools: bool, change: Option<&zirbana_lima::Change>, restarted: &[String], shared: &[String]) -> Vec<Effect> {
    let subject = || format!("guest {LIMA_INSTANCE}");
    let declared = |settings: &serde_json::Map<String, Value>| if shared.is_empty() { Reason::Declared(settings.keys().cloned().collect()) } else { Reason::Required(shared.join(", ")) };
    let tools = needs_tools.then(|| Effect { action: "install", subject: "program Lima".to_owned(), reason: Reason::Missing, .. });
    let guest = match change {
        Some(zirbana_lima::Change::Create(_)) => Some(Effect { action: "create", subject: subject(), reason: Reason::Missing, .. }),
        Some(zirbana_lima::Change::Start) => Some(Effect { action: "start", subject: subject(), reason: Reason::Stopped, .. }),
        Some(zirbana_lima::Change::Restart(settings)) if settings.is_empty() => Some(Effect { action: "restart", subject: subject(), reason: Reason::Unfinished, interruption: Interruption::Service }),
        Some(zirbana_lima::Change::Edit(settings)) => Some(Effect { action: "edit and start", subject: subject(), reason: declared(settings), .. }),
        Some(zirbana_lima::Change::Restart(settings)) => Some(Effect { action: "restart", subject: subject(), reason: declared(settings), interruption: Interruption::Service }),
        None if needs_tools => Some(Effect { action: "planned once its programs are installed", subject: subject(), .. }),
        Some(zirbana_lima::Change::Unchanged) | None => None,
    };
    let containers = restarted.iter().map(|container| Effect { action: "restart", subject: format!("container `{container}`"), interruption: Interruption::Service, .. });
    guest.into_iter().chain(tools).chain(containers).collect()
}

#[must_use]
pub fn stated<Address>(change: graph::Change<Address, Value>, effects: &[Effect]) -> graph::Change<Address, Value> {
    let Some(first) = effects.first() else { return change };
    let work = grouped::<_, _, Vec<_>>(effects.iter().map(|effect| (effect.action, [effect.subject.as_str()]))).into_iter().collect();
    let interruption = effects.iter().map(|effect| effect.interruption).max_by_key(|&impact| (impact == Interruption::Service, impact));
    graph::Change { action: graph::Action::Update, reason: first.reason.clone(), work, interruption: interruption.unwrap_or(first.interruption), ..change }
}

// --- [OBSERVATION]

pub(super) fn observed(seen: &Observation) -> BTreeMap<String, ObservedContainer> {
    let named = seen.containers.iter().filter_map(|container| Some((Component::read(labels(container))?, container)));
    let copies = named.clone().counts_by(|(component, _)| component);
    let distinct = |(component, container): (Component, &ContainerInspectResponse)| match name_of(container).filter(|_| copies.get(&component).is_some_and(|&copies| copies > 1)) {
        Some(name) => (format!("{component} ({name})"), container.into()),
        None => (component.to_string(), container.into()),
    };
    named.map(distinct).collect()
}

impl From<&ContainerInspectResponse> for ObservedContainer {
    fn from(container: &ContainerInspectResponse) -> Self {
        let state = container.state.as_ref();
        let listening = served(container).filter(|_| state.and_then(|state| state.running) == Some(true));
        let ended = |held: &&ContainerState| matches!(held.status, Some(ContainerStateStatusEnum::EXITED | ContainerStateStatusEnum::DEAD | ContainerStateStatusEnum::STOPPED));
        Self {
            status: state.and_then(|state| state.status).filter(|status| *status != ContainerStateStatusEnum::EMPTY),
            health: state.and_then(|state| state.health.as_ref()?.status).filter(|health| *health != HealthStatusEnum::EMPTY),
            exit_code: state.filter(ended).and_then(|state| state.exit_code),
            ports: grouped(listening.filter_map(|published| Some((published.container.to_string(), [published.socket()?])))),
        }
    }
}
