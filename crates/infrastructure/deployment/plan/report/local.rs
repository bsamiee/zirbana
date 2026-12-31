use core::fmt::Display;
use std::collections::{BTreeMap, BTreeSet};

use bollard::models::HealthStatusEnum;
use itertools::Itertools;
use serde_json::Value;
use zirbana::errors::grouped;
use zirbana_docker::containers::Container;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{self, Adjustment, Change, Step};
use zirbana_docker::projects::replacement::Member;
use zirbana_docker::{Resource, installation};
use zirbana_provisioning::graph::{self, Interruption, Reason};
use zirbana_service_manager::plan::{Action, Exchange, Plan, Process, Transition};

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
    pub fn of(step: &Step) -> Vec<Self> {
        let effect = |action, interruption| Self { action, subject: step.resources.first().to_string(), interruption, .. };
        let changed = match &step.change {
            Change::Pull(image) => vec![Self { action: HostAction::Pull, subject: format!("image {image}"), .. }],
            Change::CreateNetwork(_) | Change::CreateVolume(_) => vec![effect(HostAction::Create, Interruption::None)],
            Change::Install(members) => members.iter().map(Self::container).collect(),
            Change::Keep { adjustments, .. } => {
                let adjusting = adjustments.iter().map(|adjustment| match adjustment {
                    Adjustment::Limits(_) => effect(HostAction::Update, Interruption::None),
                    Adjustment::Networks(_) => effect(HostAction::Connect, interruption(step.interruption)),
                    Adjustment::Files(_) => effect(HostAction::Upload, Interruption::None),
                    Adjustment::Start => effect(HostAction::Start, Interruption::None),
                    Adjustment::Probe => effect(HostAction::Probe, Interruption::None),
                });
                adjusting.collect()
            }
            Change::RemoveContainer(_) | Change::RemoveNetwork { .. } | Change::RemoveVolume(_) => vec![effect(HostAction::Remove, interruption(step.interruption))],
        };
        step.settles.iter().map(|_| effect(HostAction::Settle, interruption(step.interruption))).chain(changed).collect()
    }

    fn container(Member { spec, predecessor, order, reasons }: &Member) -> Self {
        let subject = Resource::Container(spec.name.clone()).to_string();
        match predecessor {
            None => Self { action: HostAction::Create, subject, .. },
            Some(_) => Self { action: HostAction::Recreate, subject: format!("{subject} ({})", reasons.iter().format(", ")), interruption: interruption((*order).into()), .. },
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

pub(crate) fn supervised(kind: &str, plan: &Plan) -> impl Iterator<Item = Effect> {
    plan.changes().filter_map(move |change| {
        let action = match &change.action {
            Action::Update(Exchange { transition: Transition { ending, process, .. }, .. }) => match process {
                Process::Keep => ending.map_or(HostAction::Install, |_| HostAction::StopAndInstall),
                Process::Start => HostAction::Start,
                Process::Restart => HostAction::Restart,
                Process::Reload { .. } => HostAction::Reload,
            },
            Action::Remove(_) => HostAction::Remove,
            Action::Overridden(_) => HostAction::Overridden,
            Action::Unchanged => return None,
        };
        let is_interrupted = change.exchange().is_some_and(|exchange| exchange.interrupts);
        let interruption = if is_interrupted { Interruption::Service } else { Interruption::None };
        Some(Effect { action, subject: format!("{kind} {}", change.service.name), interruption, .. })
    })
}

pub(crate) fn installed(Installation { scope, engine, timer }: &Installation) -> Vec<Effect> {
    let engine = engine.as_ref().map(|version| Effect { action: HostAction::Install, subject: format!("engine {version} {scope}"), .. });
    engine.into_iter().chain(supervised("timer", timer)).collect()
}

pub(crate) fn engine(missing: &[installation::Change]) -> impl Iterator<Item = Effect> {
    let subject = "Docker Engine";
    missing.iter().filter_map(move |change| {
        let (action, subject, reason) = match change {
            installation::Change::Install | installation::Change::Update => (HostAction::Install, subject.to_owned(), Reason::Missing),
            installation::Change::AddClient => (HostAction::Install, "Docker client".to_owned(), Reason::Missing),
            installation::Change::Start => (HostAction::Start, subject.to_owned(), Reason::Stopped),
            installation::Change::AddToGroup => (HostAction::Add, format!("this user to the group `{}`", installation::GROUP), Reason::Missing),
            installation::Change::Reconnect => return None,
        };
        Some(Effect { action, subject, reason, .. })
    })
}

pub(crate) fn registries(action: HostAction, missing: &BTreeSet<String>, restarted: Option<impl Display>) -> impl Iterator<Item = Effect> {
    let reason = Reason::Declared(BTreeSet::from(["registries".to_owned()]));
    let restarting = restarted.map(|engine| Effect { action: HostAction::Restart, subject: engine.to_string(), reason: reason.clone(), interruption: Interruption::Service });
    missing.iter().map(move |host| Effect { action, subject: host.clone(), reason: reason.clone(), .. }).chain(restarting)
}

pub fn guest(needs_tools: bool, change: Option<&zirbana_lima::Change>, restarted: &[String], shared: &[String]) -> Vec<Effect> {
    let reason = |settings: &serde_json::Map<String, Value>, unstated: Reason| match shared {
        _ if settings.is_empty() => unstated,
        [] => Reason::Declared(settings.keys().cloned().collect()),
        shared => Reason::Required(shared.join(", ")),
    };
    let effect = |action, reason, interruption| Some(Effect { action, subject: format!("guest {LIMA_INSTANCE}"), reason, interruption });
    let guest = match change {
        Some(zirbana_lima::Change::Create(_)) => effect(HostAction::Create, Reason::Missing, Interruption::None),
        Some(zirbana_lima::Change::Start(settings)) => effect(if settings.is_empty() { HostAction::Start } else { HostAction::Edit }, reason(settings, Reason::Stopped), Interruption::None),
        Some(zirbana_lima::Change::Restart(settings)) => effect(HostAction::Restart, reason(settings, Reason::Unfinished), Interruption::Service),
        None if needs_tools => effect(HostAction::Prepare, Reason::Requested, Interruption::None),
        Some(zirbana_lima::Change::Unchanged) | None => None,
    };
    let tools = needs_tools.then(|| Effect { action: HostAction::Install, subject: "program Lima".to_owned(), reason: Reason::Missing, .. });
    let containers = restarted.iter().map(|container| Effect { action: HostAction::Restart, subject: format!("container `{container}`"), interruption: Interruption::Service, .. });
    guest.into_iter().chain(tools).chain(containers).collect()
}

pub fn stated(change: graph::Change<Infrastructure>, effects: &[Effect]) -> graph::Change<Infrastructure> {
    let Some(first) = effects.first() else { return change };
    let work = HostEffects(grouped(effects.iter().map(|effect| (effect.action, [effect.subject.clone()])))).into();
    let interruption = effects.iter().map(|effect| effect.interruption).max_by_key(|&impact| (impact == Interruption::Service, impact));
    graph::Change { action: graph::Action::Update, reason: first.reason.clone(), work, interruption: interruption.unwrap_or(first.interruption), ..change }
}

// --- [OBSERVATION]

pub(crate) fn observed(seen: &Observation) -> BTreeMap<String, ObservedContainer> {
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
