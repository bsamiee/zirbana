use core::{future::ready, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join, join_all};
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use zirbana::{machine::Machine, names::Name};
use zirbana_docker::{Docker, Host};
use zirbana_machine::docker::{Daemon, GROUP, Installation};
use zirbana_machine::{firewall, sysctl};
use zirbana_service_manager::ServiceManager;

use super::report::{Effect, Outcome, Reason, Target};
use super::{RemovalError, discovery::Inputs, observation::Runtime};
use crate::errors::both;
use crate::ownership::owner;
use crate::upkeep::configuration;
use crate::{DeploymentError, changes, machines::daemons::manager, machines::removal::Emptying, state::Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Departure {
    pub(super) services: BTreeMap<Name, ServiceManager>,
    pub(super) runtimes: BTreeMap<Name, Runtime>,
    pub(super) settled: Vec<Result<(Target, Effect), Outcome>>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn is_docker_absent(host: &zirbana_machine::Machine) -> Result<bool, DeploymentError> {
    Ok(matches!(Installation::observe(host, GROUP).await?, Installation { release: None, cli: false, daemon: Daemon::Stopped, .. }))
}

impl Inputs<'_> {
    pub(super) async fn depart(&self, state: &Snapshot, reached: &BTreeMap<Name, Runtime>, is_unread: bool, bound: NonZero<usize>) -> Departure {
        let connections = self.operator.connections(&self.recorded);
        let open = async |machine: &Machine| {
            (!is_unread).ok_or_else(|| RemovalError::refused("a machine of the definition did not answer, and it can be the same server"))?;
            let client = connections.open(machine, state.into()).await?;
            let host = zirbana_machine::Machine::from(client.clone());
            let runtime = match self.runtime(Docker::connect(Host::from(&client))?, ready(Ok(BTreeSet::new())), bound).await {
                Ok(runtime) => Some(runtime),
                Err(_) if is_docker_absent(&host).await? => None,
                Err(error) => return Err(error),
            };
            let home = host.home().await?;
            Ok::<_, DeploymentError>((manager(host, &home), runtime))
        };
        let opened = stream::iter(self.departing()).map(async |machine| (machine.id.name(), open(machine).await)).buffered(bound.get()).collect::<Vec<_>>().await;
        let (read, lost): (Vec<_>, Vec<_>) = opened.into_iter().partition_map(|(name, opened)| match opened {
            Ok((services, runtime)) => Either::Left((name.clone(), services, runtime)),
            Err(error) => Either::Right(Err(unread(name, error))),
        });
        let engines = read.iter().filter_map(|(name, _, runtime)| Some((name.clone(), runtime.as_ref()?.engine.clone()))).collect::<Vec<_>>();
        let is_known = |name: &Name, engine: &str| reached.values().any(|held| held.engine == engine) || engines.iter().any(|(other, held)| held == engine && other < name);
        let (known, standing): (Vec<_>, Vec<_>) = read.into_iter().partition(|(name, _, runtime)| runtime.as_ref().is_some_and(|runtime| is_known(name, &runtime.engine)));
        let shared = known.iter().map(|(name, ..)| {
            let data = state.volumes.on(name).cloned().collect::<BTreeSet<_>>();
            data.is_empty().then(|| abandoned(name)).ok_or_else(|| Outcome::kept(changes::machine_address(name, None), Reason::Data(data)))
        });
        let settled = self.forgotten.iter().map(|name| Ok(abandoned(name))).chain(shared).chain(lost).collect();
        let (services, runtimes): (BTreeMap<_, _>, Vec<_>) = standing.into_iter().map(|(name, services, runtime)| ((name.clone(), services), runtime.map(|runtime| (name, runtime)))).unzip();
        Departure { services, runtimes: runtimes.into_iter().flatten().collect(), settled }
    }

    pub(super) async fn emptying(
        &self,
        state: &Snapshot,
        (hosts, machines): (&BTreeMap<Name, ServiceManager>, &BTreeMap<Name, Runtime>),
        leaving: &[(Target, Effect)],
        kept: &[Outcome],
        emptied: &BTreeMap<&Name, BTreeSet<&str>>,
    ) -> Vec<Result<(Target, Effect), Outcome>> {
        let judging = hosts.iter().map(async |(name, services)| {
            let address = changes::machine_address(name, None);
            let is_here = |target: &Target| matches!(target, Target::Container { machine, .. } | Target::Network { machine, .. } if machine.name() == name);
            let mut staying = kept.iter().map(|outcome| &outcome.target).filter(|target| is_here(target)).peekable();
            staying.peek().is_none().ok_or_else(|| Outcome::kept(address.clone(), Reason::Stated(format!("{} stays, and with it the units, the engine and Docker", staying.format(", ")))))?;
            let containers = leaving.iter().filter(|(target, _)| is_here(target)).filter_map(|(target, effect)| match (target, effect) {
                (Target::Container { id, .. }, Effect::Container { volumes, .. }) => Some((id, volumes)),
                _ => None,
            });
            let runtime = machines.get(name);
            let helpers = runtime.into_iter().flat_map(|runtime| &runtime.view.helpers);
            let gone = containers.clone().map(|(id, _)| id).chain(helpers).map(String::as_str).collect();
            let removed = containers.flat_map(|(_, volumes)| volumes).map(String::as_str).chain(emptied.get(name).into_iter().flatten().copied()).collect::<BTreeSet<_>>();
            let stored = state.volumes.0.iter().filter(|(point, held)| point.replica.machine.as_ref() == Some(name) && !removed.contains(held.volume.as_str()));
            let stored = stored
                .flat_map(|(point, _)| {
                    let owner = &point.replica.owner;
                    state.services.server(owner).map_or_else(|| BTreeSet::from([owner.clone()]), |(service, instance)| instance.data(service))
                })
                .collect::<BTreeSet<_>>();
            let observed = Emptying::observe(services, &self.operator.project, runtime.map(|runtime| &runtime.docker), (&gone, &removed)).await.map_err(|error| unread(name, error))?;
            let effect = self.cleanup(state, name, services, observed).await.map_err(|error| unread(name, error))?;
            match effect {
                Effect::Host { emptying, firewall: false, sysctls: false } if emptying.is_done() && !stored.is_empty() => Err(Outcome::kept(address, Reason::Data(stored))),
                effect => Ok((address.into(), effect)),
            }
        });
        join_all(judging).await
    }

    async fn cleanup(&self, state: &Snapshot, name: &Name, services: &ServiceManager, emptying: Emptying) -> Result<Effect, DeploymentError> {
        let managed = configuration::managed(state, name)?;
        let owner = owner(&self.operator.project);
        let profile = owner.simple().to_string();
        let rules = OptionFuture::from(managed.tracks_firewall().then(|| firewall::observe(&services.machine, owner)));
        let settings = OptionFuture::from(managed.profile.then(|| sysctl::observe(&services.machine, &profile, [])));
        let (rules, settings) = join(rules, settings).await;
        let (rules, settings) = both(rules.transpose().map_err(DeploymentError::from), settings.transpose().map_err(DeploymentError::from))?;
        Ok(Effect::Host { emptying, firewall: rules.is_some_and(|held| !held.policy.is_empty()), sysctls: settings.is_some_and(|held| held.profile.is_some()) })
    }
}

fn abandoned(name: &Name) -> (Target, Effect) {
    let address = changes::machine_address(name, None);
    (address.clone().into(), Effect::Abandoned(address))
}

fn unread(name: &Name, error: DeploymentError) -> Outcome {
    let address = changes::machine_address(name, None);
    let reason = format!("the definition dropped it, and it was not read: {}. Run `destroy` once it answers, or forget it with `--delete {address}`", Report::new(error));
    Outcome::kept(address, Reason::Unnamed(reason))
}
