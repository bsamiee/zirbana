use core::fmt;
use core::num::NonZero;
use std::collections::BTreeMap;

use bollard::models::{ContainerStateStatusEnum, HealthStatusEnum};
use serde::Serialize;
use zirbana_docker::{Guest, Label, ProjectObservation, Steps, labelled};
use zirbana_image::Image;
use zirbana_supervisor::Install;

use super::{Local, ObservedContainer};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub(super) struct Effects {
    guest: Option<&'static str>,
    restarted: Vec<Effect>,
    engine: Vec<Effect>,
    containers: Option<Vec<Effect>>,
    services: Vec<Effect>,
    daemons: Vec<Effect>,
}

#[derive(Debug, Serialize)]
struct Effect {
    kind: &'static str,
    name: String,
    change: &'static str,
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

pub(super) fn effects<C>(local: &Local<C>, operations: Option<&crate::services::Operations>) -> Effects
where for<'any> &'any C: Into<Option<&'any Steps>> {
    let Local { guest, restarted, install, acquisitions, containers, services, deferred_services, daemons } = local;
    let row = |kind, name, change| Effect { kind, name, change };
    let action = |act: &zirbana_supervisor::Act| match act {
        zirbana_supervisor::Act::Load(_) => "load",
        zirbana_supervisor::Act::Reload(_) => "reload",
        zirbana_supervisor::Act::Write(_) => "write",
        zirbana_supervisor::Act::Unchanged => "unchanged",
        zirbana_supervisor::Act::Remove(_) => "remove",
    };
    let engine = install
        .iter()
        .flat_map(|Install { version, differs, timer }| {
            [row("engine", format!("{version} {}", timer.scope), if *differs { "write" } else { "unchanged" }), row("timer", timer.name.clone(), action(&timer.act))]
        })
        .collect();
    let guest = guest.as_ref().map(|guest| match guest {
        Guest::Made { running: true, edits: Some(_) } => "restart",
        Guest::Made { running: true, edits: None } => "unchanged",
        Guest::Made { running: false, edits: Some(_) } => "edit and start",
        Guest::Make | Guest::Made { running: false, edits: None } => "start",
    });
    let restarted = restarted.iter().map(|name| row("container", name.clone(), "restart")).collect();
    let (acquisitions, stepped): (&[Image], Option<&Steps>) = operations.map_or_else(|| (acquisitions.as_slice(), containers.into()), |running| (running.images.as_slice(), Some(&running.steps)));
    let actions = stepped.map(|Steps { prepared, waves, cleared, .. }| {
        let changes = prepared.iter().chain(waves.iter().flatten()).chain(cleared).map(|change| {
            use zirbana_docker::Change;
            let (kind, name, act) = match change {
                Change::Group(group) => return row("service", group.name().to_owned(), "replace"),
                Change::CreateNetwork(network) => ("network", &network.name, "create"),
                Change::RemoveNetwork { name, .. } => ("network", name, "remove"),
                Change::CreateVolume { name, .. } => ("volume", name, "create"),
                Change::Create(made) => ("container", &made.name, "create"),
                Change::Recreate { wanted, .. } => ("container", &wanted.name, "recreate"),
                Change::Start { wanted, .. } => ("container", &wanted.name, "start"),
                Change::Update { name, .. } => ("container", name, "update"),
                Change::Unchanged { name } | Change::Probe { name, .. } => ("container", name, "unchanged"),
                Change::Remove { name, .. } => ("container", name, "remove"),
            };
            row(kind, name.clone(), act)
        });
        acquisitions.iter().map(|image| row("image", image.source.to_string(), "pull")).chain(changes).collect()
    });
    let services = services.iter().map(|name| row("service", name.to_string(), if *deferred_services { "reconcile once Docker and published ports are known" } else { "reconcile shares" })).collect();
    let daemons = daemons.iter().flatten().map(|change| row("daemon", change.name.clone(), action(&change.act))).collect();
    Effects { guest, restarted, engine, containers: actions, services, daemons }
}

// --- [DISPLAY] -------------------------------------------------------------------------

impl<C> fmt::Display for Local<C>
where for<'local> &'local C: Into<Option<&'local Steps>>
{
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { effects(self, None).fmt(f) }
}

impl Local {
    pub(crate) fn applying(&self, operations: &crate::services::Operations) -> impl fmt::Display { effects(self, Some(operations)) }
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
