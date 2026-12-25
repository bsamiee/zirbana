use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use validated::Validated;
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::machine::Machine;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Kind, Segment};
use zirbana::route::Visibility;
use zirbana_accounts::{Recorded, Refusal};
use zirbana_docker::Docker;
use zirbana_placement::placement::{Candidates, Placement};

use super::observation::{InUse, Observing, Runtime};
use super::report::{Effect, Outcome, Reason, Settlement, Target};
use super::resources::{is_retired, retirable};
use super::{RemovalError, Selection, unavailable};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::accounts::{AccountError, Accounts};
use crate::changes::{self, Protections};
use crate::host::{Host, Run};
use crate::ingress::dns;
use crate::machines::servers;
use crate::operator::Operator;
use crate::release::Running;
use crate::state::Snapshot;

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct Inputs<'definition> {
    pub(super) named: &'definition Environment,
    pub(super) operator: Operator<'definition>,
    pub(super) recorded: Environment,
    pub(super) accounts: Accounts,
    pub(super) placed: Option<Placement<Candidates, Candidates>>,
    pub(super) state: Snapshot,
    stated: Protections,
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
        selectable(named, selection)?;
        let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
        let state = run.bounded(async || operator.state().await).await?;
        let is_empty = named.machines.is_empty() && named.instances.is_empty() && named.place.is_empty() && named.hosted.is_empty() && document.hosted.is_empty();
        let is_placed = matches!(selection, Selection::Obsolete { .. }) && !is_empty;
        let placed = is_placed.then(|| crate::plan::placement(document, named, &state.native())).transpose()?;
        let recorded = state.declared.as_deref().cloned().unwrap_or_else(|| Environment::new(named.id.clone()));
        let accounts = operator.accounts.clone();
        Ok(Self { named, operator, recorded, accounts, placed, state, stated: Protections::stated(document, Some(named)) })
    }

    // --- [DEFINITION]

    pub(super) fn declares(&self, address: &Address) -> bool { self.placed.as_ref().is_some_and(|placed| placed.dependencies.declares(address)) }

    pub(super) fn protection<'held>(&'held self, state: &'held Snapshot, address: &Address) -> Option<&'held Address> {
        let release = match address.segments() {
            [app @ Segment::App(_), Segment::Process(_)] => Some(Address::from(app.clone()).child(Segment::Release)),
            _ => None,
        };
        let servers = state.services.instances.iter().filter(|(name, held)| held.address(name).contains(address));
        let shares = servers.flat_map(|(_, held)| &held.ownership).flat_map(|held| held.shares.values());
        let disposed = iter::once(address).chain(shares).collect::<Vec<_>>();
        let is_disposed = |held: &&Address| disposed.iter().any(|part| held.contains(part) || part.contains(held));
        let is_lifted = |held: &Address| self.stated.of(held) == Some(false) && self.is_abandoned(state, held);
        state.protections(release.as_ref().unwrap_or(address)).find(|held| !is_lifted(held)).or_else(|| self.stated.protected().find(is_disposed))
    }

    pub(super) fn has_left(&self, machine: &Name) -> bool { self.named.machines.iter().all(|declared| declared.id.name() != machine) }

    pub(super) fn retiring(&self) -> BTreeSet<Address> { self.named.retire_machines.iter().map(|request| Address::from(&request.machine)).collect() }

    // --- [DISCOVERY]

    pub(super) async fn discover(&self, state: &Snapshot, selection: &Selection, bound: NonZero<usize>) -> Result<Discovery, DeploymentError> {
        let reached = async {
            let (machines, unread) = self.reach(state, selection, bound).await;
            let objects = async {
                match selection {
                    Selection::Obsolete { data } => Box::pin(self.objects(state, &machines, data, bound)).await,
                    Selection::Workloads => Ok(Default::default()),
                }
            };
            let (withdrawn, objects) = tokio::join!(self.withdrawn(state, selection, (&machines, &unread), bound), objects);
            (machines, unread, withdrawn, objects)
        };
        let ((machines, unread, withdrawn, objects), retired) = tokio::join!(reached, self.retired(state, bound));
        let (objects, retained) = objects?;
        let (found, failed): (Vec<_>, Vec<_>) = withdrawn.into_iter().chain(retired).partition_result();
        let is_unread = unread.iter().any(Outcome::blocks_retirement);
        let (workloads, kept): (Vec<_>, Vec<_>) = self.workloads(state, selection, &machines, is_unread)?.into_iter().unzip();
        let emptied = self.emptied(state, &objects);
        let kept = kept.into_iter().flatten().filter(|outcome| !matches!(&outcome.target, Target::Volume { name, .. } if emptied.contains(name)));
        let outcomes = unread.into_iter().chain(failed).chain(kept).chain(retained).collect::<Vec<_>>();
        let units = match selection {
            Selection::Obsolete { .. } => Vec::new(),
            Selection::Workloads if outcomes.iter().any(Outcome::blocks_retirement) => vec![Segment::Daemons],
            Selection::Workloads => vec![Segment::Daemons, Segment::Daemon(zirbana::literal!(Name, crate::continuity::schedule::TIMER))],
        };
        let supervised = machines.keys().cartesian_product(units).map(|(machine, unit)| (Target::Resource(changes::machine(machine, Some(unit))), Effect::Units));
        let actions = found.into_iter().chain(supervised).chain(workloads.into_iter().flatten()).chain(objects).collect();
        let outcomes = outcomes.into_iter().chain(self.allocations(state, &machines, &emptied)?).collect();
        Ok(Discovery { machines, actions, outcomes })
    }

    fn workloads(&self, state: &Snapshot, selection: &Selection, machines: &BTreeMap<Name, Runtime>, is_unread: bool) -> Result<Vec<(Vec<(Target, Effect)>, Vec<Outcome>)>, DeploymentError> {
        let is_whole = matches!(selection, Selection::Workloads);
        let recoverable = crate::release::kept(state)?;
        let upstreams = machines.values().flat_map(|runtime| &runtime.upstreams).copied().collect::<BTreeSet<_>>();
        let proxies = state.proxies(|address| is_whole || self.declares(address) || self.protection(state, address).is_some());
        let instances = self.placed.iter().flat_map(|placed| &placed.resources.instances).map(|instance| instance.name().clone()).chain(proxies).collect::<BTreeSet<_>>();
        let backends = (!is_whole || is_unread).then(|| crate::ingress::retained_backends(state)).transpose()?.unwrap_or_default();
        let reached = self.named.machines.iter().filter_map(|machine| Some((&machine.id, machines.get(machine.id.name())?)));
        let read = reached.map(|(machine, runtime)| {
            let in_use = (!is_whole).then(|| InUse { recovery: recoverable.iter().flat_map(|running| running.on(machine.name())).collect(), upstreams: &upstreams });
            Observing { inputs: self, state, machine, runtime, instances: &instances, backends: backends.get(machine.name()), in_use }.read()
        });
        Ok(read.collect())
    }

    fn emptied(&self, state: &Snapshot, objects: &[(Target, Effect)]) -> BTreeSet<String> {
        let leaving = objects.iter().filter_map(|(target, _)| if let Target::Resource(address) = target { Some(address) } else { None }).collect::<BTreeSet<_>>();
        let servers = state.services.instances.iter().filter(|(name, held)| {
            let address = held.address(name);
            let mut owners = held.ownership.iter().flat_map(|held| held.shares.values());
            let is_kept = self.declares(&address) && state.volumes.get(*name).is_none_or(|on| !self.has_left(on));
            !is_kept && (leaving.contains(&address.child(Segment::Runtime)) || held.is_shared() && owners.all(|owner| leaving.contains(owner)))
        });
        servers.map(|(name, _)| self.operator.project.container_name(name)).collect()
    }

    fn allocations(&self, state: &Snapshot, reached: &BTreeMap<Name, Runtime>, emptied: &BTreeSet<String>) -> Result<Vec<Outcome>, DeploymentError> {
        let kept = |machine: Address, reason: Reason| Outcome { target: Target::Resource(machine), settlement: Settlement::Kept(reason) };
        let live = state.records.iter().flat_map(|(address, record)| record.live().map(move |request| (address, request)));
        let assigned = live.map(|(address, request)| {
            Ok::<_, DeploymentError>(match address.segments() {
                [app @ Segment::App(_), Segment::Release] => {
                    let replicas = Running::read(request)?.into_iter().flat_map(|running| running.containers.into_values());
                    replicas.map(|replica| (changes::machine(&replica.machine, None), [Address::from(app.clone())])).collect::<Vec<_>>()
                }
                [Segment::Container(_) | Segment::Daemon(_)] => request.work.get("on").and_then(|on| on.as_str()?.parse().ok()).map(|on| (on, [address.clone()])).into_iter().collect(),
                _ => Vec::new(),
            })
        });
        let assigned = assigned.collect::<Result<Vec<_>, _>>()?;
        let stored = state.volumes.iter().filter(|(instance, _)| !emptied.contains(&self.operator.project.container_name(instance))).map(|(instance, on)| (changes::machine(on, None), [state.services.address(instance)]));
        let holding = grouped::<_, _, BTreeSet<_>>(assigned.into_iter().flatten().chain(stored));
        let allocated = state.records.iter().filter(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Machine(_)]));
        let allocated = allocated.map(|(address, _)| address.clone()).collect::<BTreeSet<_>>();
        let enrolled = state.hosts.keys().map(|name| changes::machine(name, None)).collect::<BTreeSet<_>>();
        let known = self.named.machines.iter().map(|machine| Address::from(&machine.id)).chain(self.retiring()).collect::<BTreeSet<_>>();
        let dropped = allocated.iter().chain(&enrolled).chain(holding.keys()).filter(|machine| !known.contains(*machine)).collect::<BTreeSet<_>>();
        let dropped = dropped.into_iter().map(|machine| {
            let reason = match (state.held(machine)?, holding.get(machine)) {
                (Some(Recorded { identity, owner: Some(_) }), _) => Reason::Unretired(identity.id),
                (None, _) if allocated.contains(machine) => Reason::Ordered,
                (_, Some(holding)) => Reason::Holding(holding.clone()),
                (_, None) => Reason::Undeclared,
            };
            Ok(kept(machine.clone(), reason))
        });
        reached.keys().map(|name| Ok(kept(changes::machine(name, None), Reason::Declared))).chain(dropped).collect()
    }

    // --- [OBSERVATION]

    async fn withdrawn(&self, state: &Snapshot, selection: &Selection, (machines, unread): (&BTreeMap<Name, Runtime>, &[Outcome]), bound: NonZero<usize>) -> Vec<Result<(Target, Effect), Outcome>> {
        let served = self.placed.iter().flat_map(|placed| &placed.routes).filter(|route| route.route.visibility == Visibility::Public).map(|route| &route.address.fqdn).collect::<BTreeSet<_>>();
        let obsolete = state.records.iter().filter(|(address, record)| !record.is_vacant() && matches!(address.segments(), [Segment::Route(host)] if !served.contains(host)));
        let is_unread = |machine: &Id<{ Kind::Machine }>| unread.iter().any(|outcome| outcome.blocks_retirement() && outcome.target == Target::Resource(machine.into()));
        let gateway = |machine: &Id<{ Kind::Machine }>| match (selection, machines.get(machine.name())) {
            (_, None) if is_unread(machine) => Err(DeploymentError::from(RemovalError::refused(format!(
                "{machine} answers for this name and could not be read. Run `destroy` once it is back, or drop it from `machines` if it is gone"
            )))),
            (Selection::Workloads, _) | (_, None) => Ok(None),
            (Selection::Obsolete { .. }, Some(runtime)) => Ok(Some(&runtime.docker)),
        };
        let reading = stream::iter(obsolete).map(async |(address, _)| {
            let target = Target::Resource(address.clone());
            match self.protection(state, address) {
                Some(held) => Some(Err(Outcome { target, settlement: Settlement::Kept(Reason::Protected(held.clone())) })),
                None => {
                    let records = dns::withdrawn(&self.operator.project, &self.accounts, gateway, address, state).await.transpose()?;
                    Some(answered(target, records.map(Effect::Records)))
                }
            }
        });
        reading.buffered(bound.get()).collect::<Vec<_>>().await.into_iter().flatten().collect()
    }

    async fn retired(&self, state: &Snapshot, bound: NonZero<usize>) -> Vec<Result<(Target, Effect), Outcome>> {
        let requests = self.named.retire_machines.iter().filter(|request| !is_retired(request, state));
        let reading = stream::iter(requests).map(async |request| answered(Target::Resource((&request.machine).into()), retirable(request, &self.accounts, state).await.map(Effect::Machine)));
        reading.buffered(bound.get()).collect().await
    }

    async fn reach(&self, state: &Snapshot, selection: &Selection, bound: NonZero<usize>) -> (BTreeMap<Name, Runtime>, Vec<Outcome>) {
        let (project, connections) = (&self.operator.project, self.operator.connections(self.named));
        let observe = async |machine: &Machine| {
            let access = servers::observe(&connections, machine, state).await?;
            let docker = Docker::connect(zirbana_docker::Host::from(&access.connected(machine.id.name())?))?;
            let live = async {
                match selection {
                    Selection::Obsolete { .. } => crate::ingress::live_backends(&docker, project).await,
                    Selection::Workloads => Ok(BTreeSet::new()),
                }
            };
            let (identity, view, live) = tokio::join!(docker.api().info(), Box::pin(docker.observe_project(project, bound)), live);
            let unnamed = || RemovalError::refused("its Docker engine did not provide an identity").into();
            let engine = identity.map_err(DeploymentError::from).and_then(|info| info.id.filter(|id| !id.is_empty()).ok_or_else(unnamed));
            let runtime = Validated::from(engine).map3(Validated::from(view.map_err(DeploymentError::from)), Validated::from(live), |engine, view, live| {
                let upstreams = live.into_iter().map(|address| (address.ip().to_canonical(), address.port()).into()).collect();
                Runtime { docker, engine, view, upstreams }
            });
            runtime.ok().map_err(DeploymentError::from)
        };
        let reached = stream::iter(&self.named.machines).map(async |machine| (&machine.id, observe(machine).await)).buffer_unordered(bound.get()).collect::<BTreeMap<_, _>>().await;
        let engines = grouped::<_, _, BTreeSet<_>>(reached.iter().filter_map(|(machine, runtime)| Some((runtime.as_ref().ok()?.engine.clone(), [*machine]))));
        reached.into_iter().partition_map(|(machine, runtime)| match runtime {
            Ok(runtime) => match engines.get(&runtime.engine).filter(|machines| machines.len() > 1) {
                None => Either::Left((machine.name().clone(), runtime)),
                Some(same) => {
                    let shared = RemovalError::refused(format!("{} are one Docker engine. Keep one of them in `machines`", same.iter().format(", ")));
                    Either::Right(unavailable(Target::Resource(machine.into()), shared))
                }
            },
            Err(DeploymentError::Account(AccountError::Provider(error))) if error.refusal() == Some(Refusal::Absent) =>
                Either::Right(Outcome { target: Target::Resource(machine.into()), settlement: Settlement::Kept(Reason::Vanished) }),
            Err(error) => Either::Right(unavailable(Target::Resource(machine.into()), error)),
        })
    }
}

fn answered(target: Target, read: Result<Effect, DeploymentError>) -> Result<(Target, Effect), Outcome> {
    match read {
        Ok(effect) => Ok((target, effect)),
        Err(error) => Err(unavailable(target, error)),
    }
}

fn selectable(named: &Environment, selection: &Selection) -> Result<(), RemovalError> {
    let Environment { machines, retire_machines, routes, daemons, .. } = named;
    match selection {
        Selection::Workloads if !retire_machines.is_empty() => {
            let listed = retire_machines.iter().map(|request| &request.machine).format(", ");
            Err(RemovalError::refused(format!("`--workloads` keeps every server, and `retireMachines` lists {listed}. Run `destroy` without it first")))
        }
        Selection::Obsolete { .. } if machines.is_empty() && !(routes.is_empty() && daemons.is_empty()) => {
            let left = routes.iter().map(|route| format!("a route to {}", route.target)).chain(daemons.iter().map(|daemon| daemon.id.to_string())).join(", ");
            Err(RemovalError::refused(format!("the environment declares no machine and still declares {left}. Remove them from the definition first")))
        }
        _ => Ok(()),
    }
}
