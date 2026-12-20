use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use serde::Serialize;
use zirbana_docker::guest::Guest;
use zirbana_docker::project::{Label, labelled};
use zirbana_docker::rollout::{ProjectObservation, Steps};
use zirbana_image::acquisition::Image;
use zirbana_supervisor::housekeeping::Install;

use super::{Local, ObservedContainer};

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
pub enum Resource { Engine, Timer, Container, Service, Daemon, Network, Volume, Image }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Action {
    Create, Recreate, Replace, Start, Restart, Update, Probe, Remove, Unchanged, Pull, Load, Reload, Write,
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

pub(super) fn observed(seen: &ProjectObservation) -> BTreeMap<String, ObservedContainer> {
    seen.containers
        .iter()
        .filter_map(|container| {
            let labels = container.config.as_ref().and_then(|config| config.labels.as_ref());
            let identity = labelled(labels, Label::Application).or_else(|| labelled(labels, Label::Name))?;
            let state = container.state.as_ref();
            let running = state.and_then(|state| state.running);
            let ports = container.network_settings.as_ref().and_then(|settings| settings.ports.as_ref());
            let ports = ports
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
                    (running == Some(true) && !addresses.is_empty()).then_some((port.clone(), addresses))
                })
                .collect();
            let status = state.and_then(|state| state.status).filter(|status| *status != ContainerStateStatusEnum::EMPTY);
            let health = state.and_then(|state| state.health.as_ref()).and_then(|health| health.status).filter(|value| *value != HealthStatusEnum::EMPTY);
            let exit_code = state.filter(|state| state.status == Some(ContainerStateStatusEnum::EXITED)).and_then(|state| state.exit_code);
            Some((identity.to_owned(), ObservedContainer { status, health, exit_code, ports }))
        })
        .collect()
}

pub(super) fn effects<C>(local: &Local<C>) -> Effects
where for<'any> &'any C: Into<Option<&'any Steps>> {
    let Local { guest, restarted, install, acquisitions, containers, services, deferred_services, daemons } = local;
    let row = |kind, name, change| Effect { kind, name, change };
    let action = |act: &zirbana_supervisor::jobs::Act| match act {
        zirbana_supervisor::jobs::Act::Load(_) => Action::Load,
        zirbana_supervisor::jobs::Act::Reload(_) => Action::Reload,
        zirbana_supervisor::jobs::Act::Write(_) => Action::Write,
        zirbana_supervisor::jobs::Act::Unchanged => Action::Unchanged,
        zirbana_supervisor::jobs::Act::Remove(_) => Action::Remove,
        zirbana_supervisor::jobs::Act::Blocked(_) => Action::Blocked,
    };
    let engine = install
        .iter()
        .flat_map(|Install { version, differs, timer }| {
            [row(Resource::Engine, format!("{version} {}", timer.job.scope), if *differs { Action::Write } else { Action::Unchanged }), row(Resource::Timer, timer.job.name.clone(), action(&timer.act))]
        })
        .collect();
    let guest = guest.as_ref().map(|guest| match guest {
        Guest::Made { running: true, edits: Some(_) } => Action::Restart,
        Guest::Made { running: true, edits: None } => Action::Unchanged,
        Guest::Made { running: false, edits: Some(_) } => Action::EditAndStart,
        Guest::Make | Guest::Made { running: false, edits: None } => Action::Start,
    });
    let restarted = restarted.iter().map(|name| row(Resource::Container, name.clone(), Action::Restart)).collect();
    let actions = containers.into().map(|steps| actions(acquisitions, steps));
    let services = services.iter().map(|name| row(Resource::Service, name.to_string(), if *deferred_services { Action::Deferred } else { Action::Reconcile })).collect();
    let daemons = daemons.stages().flatten().map(|change| row(Resource::Daemon, change.job.name.clone(), action(&change.act))).collect();
    Effects { guest, restarted, engine, containers: actions, services, daemons }
}

fn actions(acquisitions: &[Image], Steps { prepared, waves, cleared, .. }: &Steps) -> Vec<Effect> {
    let row = |kind, name, change| Effect { kind, name, change };
        let changes = prepared.iter().chain(waves.iter().flatten()).chain(cleared).map(|change| {
            use zirbana_docker::rollout::Change;
            let (kind, name, act) = match change {
                Change::Group(group) => return row(Resource::Service, group.name().to_owned(), Action::Replace),
                Change::CreateNetwork(network) => (Resource::Network, &network.name, Action::Create),
                Change::RemoveNetwork { name, .. } => (Resource::Network, name, Action::Remove),
                Change::CreateVolume { name, .. } => (Resource::Volume, name, Action::Create),
                Change::Create(made) => (Resource::Container, &made.name, Action::Create),
                Change::Recreate { wanted, .. } => (Resource::Container, &wanted.name, Action::Recreate),
                Change::Start { wanted, .. } => (Resource::Container, &wanted.name, Action::Start),
                Change::Update { name, .. } => (Resource::Container, name, Action::Update),
                Change::Unchanged { name } => (Resource::Container, name, Action::Unchanged),
                Change::Probe { name, .. } => (Resource::Container, name, Action::Probe),
                Change::Remove { name, .. } => (Resource::Container, name, Action::Remove),
            };
            row(kind, name.clone(), act)
        });
        acquisitions.iter().map(|image| row(Resource::Image, image.source.to_string(), Action::Pull)).chain(changes).collect()

}

// --- [DISPLAY] -------------------------------------------------------------------------

impl<C> fmt::Display for Local<C>
where for<'local> &'local C: Into<Option<&'local Steps>>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { effects(self).fmt(f) }
}

impl Effects {
    pub(super) fn executing(&mut self, operations: &crate::services::Operations) {
        self.containers = Some(actions(&operations.images, &operations.steps));
    }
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
