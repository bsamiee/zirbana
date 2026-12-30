use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::HealthStatusEnum;
use itertools::Itertools;
use serde_json::Value;
use zirbana::errors::grouped;
use zirbana_docker::Resource;
use zirbana_docker::containers::Container;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{self, Change, Run};
use zirbana_docker::projects::replacement::Member;
use zirbana_machine::docker;
use zirbana_provisioning::graph::{self, Interruption, Reason};
use zirbana_service_manager::plan::{Action, Plan, Process};

use super::ObservedContainer;
use crate::host::ownership::Component;
use crate::host::paths::LIMA_INSTANCE;
use crate::machines::bootstrap::Installation;
use crate::state::work::Infrastructure;
use crate::state::work::sessions::{HostAction, HostEffects};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Effect {
    pub action: HostAction,
    pub subject: String,
    pub reason: Reason = Reason::Requested,
    pub interruption: Interruption = Interruption::None,
}

impl Effect {
    #[must_use]
    pub fn of(change: &Change) -> Vec<Self> {
        let effect = |action, interruption| Self { action, subject: change.resources().first().to_string(), interruption, .. };
        match change {
            Change::Pull(image) => vec![Self { action: HostAction::Pull, subject: format!("image {image}"), .. }],
            Change::Install(members) => members.iter().map(Self::container).collect(),
            Change::CreateNetwork(_) | Change::CreateVolume(_) => vec![effect(HostAction::Create, Interruption::None)],
            Change::Keep { update, networks, files, run, interruption: severed, .. } => {
                let run = run.map(|run| match run {
                    Run::Start => HostAction::Start,
                    Run::Probe => HostAction::Probe,
                });
                update
                    .iter()
                    .map(|_| effect(HostAction::Update, Interruption::None))
                    .chain(networks.iter().map(|_| effect(HostAction::Connect, interruption(*severed))))
                    .chain(files.iter().map(|_| HostAction::Upload).chain(run).map(|action| effect(action, Interruption::None)))
                    .collect()
            }
            Change::Settle { .. } => vec![effect(HostAction::Settle, interruption(change.interruption()))],
            Change::Remove(_) => vec![effect(HostAction::Remove, interruption(change.interruption()))],
        }
    }

    fn container(member @ Member { spec, predecessor, reasons, .. }: &Member) -> Self {
        let subject = Resource::Container(spec.name.clone()).to_string();
        match predecessor {
            None => Self { action: HostAction::Create, subject, .. },
            Some(_) => Self { action: HostAction::Recreate, subject: format!("{subject} ({})", reasons.iter().format(", ")), interruption: interruption(member.interruption()), .. },
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [EFFECTS]

const fn interruption(impact: plan::Interruption) -> Interruption {
    match impact {
        plan::Interruption::None => Interruption::None,
        plan::Interruption::Connections => Interruption::Connections,
        plan::Interruption::Service => Interruption::Service,
    }
}

pub fn supervised(kind: &str, plan: &Plan) -> impl Iterator<Item = Effect> {
    plan.changes().filter_map(move |change| {
        let (action, interruption) = match &change.action {
            Action::Update(update) => match update.process {
                Process::Keep => (HostAction::Install, Interruption::None),
                Process::Stop => (HostAction::StopAndInstall, Interruption::Service),
                Process::Start { .. } => (HostAction::Start, Interruption::None),
                Process::Restart { .. } => (HostAction::Restart, Interruption::Service),
                Process::Reload { .. } => (HostAction::Reload, Interruption::None),
            },
            Action::Remove(_) => (HostAction::Remove, Interruption::Service),
            Action::Overridden(_) => (HostAction::Overridden, Interruption::None),
            Action::Unchanged(_) => return None,
        };
        Some(Effect { action, subject: format!("{kind} {}", change.service.name), interruption, .. })
    })
}

#[must_use]
pub fn installed(Installation { scope, engine, timer }: &Installation) -> Vec<Effect> {
    let engine = engine.as_ref().map(|version| Effect { action: HostAction::Install, subject: format!("engine {version} {scope}"), .. });
    engine.into_iter().chain(supervised("timer", timer)).collect()
}

pub fn engine(missing: &[docker::Change]) -> impl Iterator<Item = Effect> {
    let subject = "Docker Engine";
    missing.iter().filter_map(move |change| {
        let (action, subject, reason) = match change {
            docker::Change::Install | docker::Change::Update => (HostAction::Install, subject.to_owned(), Reason::Missing),
            docker::Change::AddClient => (HostAction::Install, "Docker client".to_owned(), Reason::Missing),
            docker::Change::Start => (HostAction::Start, subject.to_owned(), Reason::Stopped),
            docker::Change::AddToGroup => (HostAction::Add, format!("this user to the group `{}`", docker::GROUP), Reason::Missing),
            docker::Change::Reconnect => return None,
        };
        Some(Effect { action, subject, reason, .. })
    })
}

pub fn registries(action: HostAction, missing: &docker::Registries, restarted: Option<impl Display>) -> impl Iterator<Item = Effect> {
    let reason = Reason::Declared(BTreeSet::from(["registries".to_owned()]));
    let restarting = restarted.map(|engine| Effect { action: HostAction::Restart, subject: engine.to_string(), reason: reason.clone(), interruption: Interruption::Service });
    missing.hosts().map(move |host| Effect { action, subject: host.clone(), reason: reason.clone(), .. }).chain(restarting)
}

#[must_use]
pub fn guest(needs_tools: bool, change: Option<&zirbana_lima::Change>, restarted: &[String], shared: &[String]) -> Vec<Effect> {
    let subject = || format!("guest {LIMA_INSTANCE}");
    let declared = |settings: &serde_json::Map<String, Value>| if shared.is_empty() { Reason::Declared(settings.keys().cloned().collect()) } else { Reason::Required(shared.join(", ")) };
    let tools = needs_tools.then(|| Effect { action: HostAction::Install, subject: "program Lima".to_owned(), reason: Reason::Missing, .. });
    let guest = match change {
        Some(zirbana_lima::Change::Create(_)) => Some(Effect { action: HostAction::Create, subject: subject(), reason: Reason::Missing, .. }),
        Some(zirbana_lima::Change::Start(settings)) if settings.is_empty() => Some(Effect { action: HostAction::Start, subject: subject(), reason: Reason::Stopped, .. }),
        Some(zirbana_lima::Change::Start(settings)) => Some(Effect { action: HostAction::Edit, subject: subject(), reason: declared(settings), .. }),
        Some(zirbana_lima::Change::Restart(settings)) if settings.is_empty() =>
            Some(Effect { action: HostAction::Restart, subject: subject(), reason: Reason::Unfinished, interruption: Interruption::Service }),
        Some(zirbana_lima::Change::Restart(settings)) => Some(Effect { action: HostAction::Restart, subject: subject(), reason: declared(settings), interruption: Interruption::Service }),
        None if needs_tools => Some(Effect { action: HostAction::Prepare, subject: subject(), .. }),
        Some(zirbana_lima::Change::Unchanged) | None => None,
    };
    let containers = restarted.iter().map(|container| Effect { action: HostAction::Restart, subject: format!("container `{container}`"), interruption: Interruption::Service, .. });
    guest.into_iter().chain(tools).chain(containers).collect()
}

#[must_use]
pub fn stated(change: graph::Change<Infrastructure>, effects: &[Effect]) -> graph::Change<Infrastructure> {
    let Some(first) = effects.first() else { return change };
    let work = HostEffects(grouped(effects.iter().map(|effect| (effect.action, [effect.subject.clone()])))).into();
    let interruption = effects.iter().map(|effect| effect.interruption).max_by_key(|&impact| (impact == Interruption::Service, impact));
    graph::Change { action: graph::Action::Update, reason: first.reason.clone(), work, interruption: interruption.unwrap_or(first.interruption), ..change }
}

// --- [OBSERVATION]

pub(super) fn observed(seen: &Observation) -> BTreeMap<String, ObservedContainer> {
    let named = seen.containers.iter().filter_map(|container| Some((Component::read(container.labels())?, container)));
    let copies = named.clone().counts_by(|(component, _)| component);
    let distinct = |(component, container): (Component, &Container)| match copies.get(&component) {
        Some(2..) => (format!("{component} ({})", container.name), container.into()),
        Some(_) | None => (component.to_string(), container.into()),
    };
    named.map(distinct).collect()
}

impl From<&Container> for ObservedContainer {
    fn from(container: &Container) -> Self {
        let state = container.inspection.state.as_ref();
        let listening = container.served().filter(|_| container.is_active());
        Self {
            status: state.and_then(|state| state.status),
            health: state.and_then(|state| state.health.as_ref()?.status).filter(|health| *health != HealthStatusEnum::EMPTY),
            exit_code: container.exit().map(|exit| exit.status.into()),
            ports: grouped(listening.filter_map(|published| Some((published.container.to_string(), [published.socket()?])))),
        }
    }
}
