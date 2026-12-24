use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use validated::Validated;
use zirbana::environment::Environment;
use zirbana::machine::Machine;
use zirbana::names::{Domain, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, ProcessReference, Segment};
use zirbana::route::Visibility;
use zirbana_docker::Docker;

use super::observation::{Observing, Runtime};
use super::report::{Effect, Outcome, Reason, Settlement, Target};
use super::{RemovalError, Selection, provider, unavailable};
use crate::DeploymentError;
use crate::accounts::Accounts;
use crate::accounts::requirements::{Scope, required};
use crate::host::{Host, Run};
use crate::ingress::dns;
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::operator::Operator;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default)]
pub(super) struct Desired {
    pub(super) applications: BTreeSet<ProcessReference>,
    pub(super) containers: BTreeSet<Id<{ Kind::Container }>>,
    pub(super) instances: BTreeSet<Name>,
    pub(super) declared: BTreeSet<Address>,
    pub(super) public_domains: BTreeSet<Domain>,
}

pub(super) struct Inputs<'definition> {
    pub(super) named: &'definition Environment,
    pub(super) operator: Operator<'definition>,
    pub(super) recorded: Environment,
    pub(super) accounts: Accounts,
    pub(super) desired: Desired,
    pub(super) state: Snapshot,
}

pub(super) struct Discovery {
    pub(super) machines: BTreeMap<Name, Runtime>,
    pub(super) actions: Vec<(Target, Effect)>,
    pub(super) outcomes: Vec<Outcome>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'definition> Inputs<'definition> {
    pub(super) async fn read(run: &Run, document: &'definition Document, environment: &Name, host: &'definition Host, selection: &Selection) -> Result<Self, DeploymentError> {
        let named = crate::plan::environment(document, environment)?;
        let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
        run.bounded(async || {
            let state = operator.state().await?;
            let is_whole = matches!(selection, Selection::Workloads);
            (!is_whole || named.retire_machines.is_empty()).ok_or_else(|| RemovalError::refused("workload retirement cannot retire a provider machine"))?;
            let is_hostless = !is_whole && named.machines.is_empty();
            (!is_hostless || named.routes.is_empty() && named.daemons.is_empty()).ok_or_else(|| RemovalError::refused("the environment still declares routes or supervisor jobs"))?;
            let is_empty = is_hostless && named.instances.is_empty() && named.place.is_empty() && named.hosted.is_empty() && document.hosted.is_empty();
            let desired = if is_empty { Desired::default() } else { Desired::read(document, named, &state, is_whole)? };
            let recorded = state.declared.as_deref().cloned().unwrap_or_else(|| Environment::new(named.id.clone()));
            let accounts = accounts(document, named, &recorded, &state, host).await?;
            Ok(Self { named, operator, recorded, accounts, desired, state })
        })
        .await
    }

    pub(super) fn retiring(&self) -> BTreeSet<Address> { self.named.retire_machines.iter().map(|request| Address::from(&request.machine)).collect() }

    pub(super) async fn discover(&self, state: &Snapshot, selection: &Selection, bound: NonZero<usize>) -> Result<Discovery, DeploymentError> {
        let is_whole = matches!(selection, Selection::Workloads);
        let (machines, mut outcomes) = self.reach(state, is_whole, bound).await;
        let mut actions = Vec::new();
        let routes = state.records.iter().filter(|(address, record)| {
            let is_obsolete = matches!(address.segments(), [Segment::Route(host)] if !self.desired.public_domains.contains(host));
            is_obsolete && !record.is_vacant() && state.protection(address).is_none()
        });
        let docker = |machine: &Id<{ Kind::Machine }>| machines.get(machine.name()).map(|runtime| &runtime.docker);
        let withdrawing = stream::iter(routes).map(async |(address, _)| {
            let records = dns::withdrawn(&self.recorded, &self.operator.project, &self.accounts, docker, address, state, is_whole).await;
            (Target::Resource(address.clone()), records.map(|records| records.map(Effect::Records)))
        });
        let retiring = stream::iter(self.named.retire_machines.iter().filter(|request| !provider::is_retired(request, state))).map(async |request| {
            let observed = if self.named.machines.iter().any(|machine| machine.id == request.machine) {
                Err(RemovalError::refused("the environment still assigns capacity to this machine").into())
            } else {
                provider::observe(request, &self.accounts, state).await
            };
            (Target::Resource((&request.machine).into()), observed.map(|impact| Some(Effect::Machine(impact))))
        });
        let (withdrawn, retired) = tokio::join!(withdrawing.buffered(bound.get()).collect::<Vec<_>>(), retiring.buffered(bound.get()).collect::<Vec<_>>());
        let read = withdrawn.into_iter().chain(retired).filter_map(|(target, read)| match read {
            Ok(effect) => Some(Either::Left((target, effect?))),
            Err(error) => Some(Either::Right(unavailable(target, error))),
        });
        let (found, failed): (Vec<_>, Vec<_>) = read.partition_map(core::convert::identity);
        (actions.extend(found), outcomes.extend(failed));
        let (kept, upstreams) = (crate::release::kept(state)?, machines.values().flat_map(|runtime| runtime.upstreams.iter().copied()).collect());
        let mut backends = if is_whole && machines.len() == self.named.machines.len() { BTreeMap::new() } else { crate::ingress::retained_backends(state)? };
        for machine in self.named.machines.iter().map(|machine| &machine.id) {
            let Some(runtime) = machines.get(machine.name()) else { continue };
            let needed = kept.iter().flat_map(|running| running.on(machine.name())).collect();
            let backends = backends.remove(machine.name()).unwrap_or_default();
            let observing = Observing { project: &self.operator.project, machine, runtime, desired: &self.desired, state, upstreams: &upstreams, needed, backends, is_whole };
            let (removed, left) = observing.read();
            actions.extend(is_whole.then(|| (Target::Resource(Address::from(machine).child(Segment::Daemons)), Effect::Units)));
            (actions.extend(removed), outcomes.extend(left));
        }
        if let Selection::Obsolete { data } = selection {
            let (objects, left) = Box::pin(self.objects(state, &machines, data, bound)).await?;
            (actions.extend(objects), outcomes.extend(left));
        } else if !outcomes.iter().any(Outcome::blocks_retirement) {
            let timers = machines.keys().map(|name| Address::from(Segment::Machine(name.clone())).child(Segment::Daemon(zirbana::literal!(Name, crate::continuity::schedule::TIMER))));
            actions.extend(timers.map(|timer| (Target::Resource(timer), Effect::Units)));
        }
        outcomes.extend(self.assigned(state));
        Ok(Discovery { machines, actions, outcomes })
    }

    fn assigned(&self, state: &Snapshot) -> Vec<Outcome> {
        let declared = self.named.machines.iter().map(|machine| Address::from(&machine.id)).collect::<BTreeSet<_>>();
        let held = state.records.iter().filter(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Machine(_)])).map(|(address, _)| address.clone());
        let used = state.hosts.keys().chain(state.volumes.values()).map(|name| Segment::Machine(name.clone()).into());
        let prior = held.chain(used).filter(|machine| !declared.contains(machine) && !self.retiring().contains(machine)).collect::<BTreeSet<Address>>();
        let kept = declared.into_iter().map(|machine| Outcome { target: Target::Resource(machine), settlement: Settlement::Kept(Reason::Declared) });
        let stranded = || RemovalError::refused("the prior allocation needs a machine declaration or a transfer before retirement");
        kept.chain(prior.into_iter().map(|machine| unavailable(Target::Resource(machine), stranded()))).collect()
    }

    async fn reach(&self, state: &Snapshot, is_whole: bool, bound: NonZero<usize>) -> (BTreeMap<Name, Runtime>, Vec<Outcome>) {
        let project = &self.operator.project;
        let connections = Connections::new(&self.operator.host.home, project, self.named, &self.accounts, &self.operator.held.names);
        let observe = async |machine: &Machine| {
            let access = servers::observe(&connections, machine, state).await?;
            let docker = Docker::connect(zirbana_docker::Host::from(&access.connected(machine.id.name())?))?;
            let live = async { if is_whole { Ok(BTreeSet::new()) } else { crate::ingress::live_backends(&docker, project).await } };
            let (identity, view, live) = tokio::join!(docker.api().info(), Box::pin(docker.observe_project(project, bound)), live);
            let unnamed = || RemovalError::refused("Docker engine did not provide an identity").into();
            let engine = identity.map_err(DeploymentError::from).and_then(|info| info.id.filter(|id| !id.is_empty()).ok_or_else(unnamed));
            let runtime = Validated::from(engine).map3(Validated::from(view.map_err(DeploymentError::from)), Validated::from(live), |engine, view, live| {
                let upstreams = live.into_iter().map(|address| (address.ip().to_canonical(), address.port()).into()).collect();
                Runtime { docker, engine, view, upstreams }
            });
            runtime.ok().map_err(DeploymentError::from)
        };
        let reached = stream::iter(&self.named.machines).map(async |machine| (&machine.id, observe(machine).await)).buffer_unordered(bound.get()).collect::<BTreeMap<_, _>>().await;
        let counts = reached.values().filter_map(|runtime| runtime.as_ref().ok()).map(|runtime| runtime.engine.clone()).counts();
        reached.into_iter().partition_map(|(machine, runtime)| match runtime {
            Ok(runtime) if counts.get(&runtime.engine) == Some(&1) => Either::Left((machine.name().clone(), runtime)),
            Ok(runtime) => Either::Right(unavailable(Target::Resource(machine.into()), RemovalError::refused(format!("several machines resolve to Docker engine {}", runtime.engine)))),
            Err(error) => Either::Right(unavailable(Target::Resource(machine.into()), error)),
        })
    }
}

impl Desired {
    fn read(document: &Document, named: &Environment, state: &Snapshot, is_whole: bool) -> Result<Self, DeploymentError> {
        let placed = crate::plan::placement(document, named, &state.native())?;
        let proxies = state.proxies(|address| placed.dependencies.declares(address) || state.protection(address).is_some());
        let published = placed.routes.iter().filter(|route| !is_whole && route.route.visibility == Visibility::Public);
        Ok(Self {
            public_domains: published.map(|route| route.address.fqdn.clone()).collect(),
            applications: placed.processes.into_iter().map(|placed| placed.process).collect(),
            containers: placed.resources.containers.into_iter().map(|container| container.id).collect(),
            instances: placed.resources.instances.iter().map(|instance| instance.name().clone()).chain(proxies).collect(),
            declared: placed.dependencies.declared().cloned().collect(),
        })
    }
}

async fn accounts(document: &Document, named: &Environment, recorded: &Environment, state: &Snapshot, host: &Host) -> Result<Accounts, DeploymentError> {
    let databases = state.records.keys().filter_map(|address| if let [Segment::Instance(name), Segment::Runtime] = address.segments() { Some((name, address)) } else { None });
    let offerings = databases.filter_map(|(name, address)| {
        let configuration = crate::hosted::configuration(state, address).transpose()?;
        Some(configuration.map(|spec| (name, zirbana::hosting::HostedService::DigitaloceanPostgres(spec.provider))))
    });
    let offerings = offerings.collect::<Result<Vec<_>, _>>()?;
    let mut wanted = required(document, recorded, Scope::Deploy(offerings.iter().map(|(name, offering)| (*name, offering)).collect()));
    wanted.extend(required(document, named, Scope::Access));
    let (held, _, native) = crate::inventory::load_inputs(document, recorded, wanted, host).await;
    Ok(Accounts::new(&held.names, native))
}
