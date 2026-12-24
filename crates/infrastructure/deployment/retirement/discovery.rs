use core::net::SocketAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::Itertools;
use validated::Validated;
use zirbana::environment::Environment;
use zirbana::names::{Domain, Name};
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, Segment};
use zirbana::route::Visibility;
use zirbana_dns::changes::{RecordChange, RecordPlan};
use zirbana_docker::Docker;
use zirbana_docker::projects::Observation;
use zirbana_placement::services::Hosting;
use zirbana_state::records::Revision;

use super::observation::{Desired, observed, protected};
use super::report::{Effect, Location, Outcome, Retained, Stage};
use super::resources::Resources;
use super::{RemovalError, Selection, provider, unavailable};
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::host::{Host, Run};
use crate::ingress::dns;
use crate::journal::{OperationAction, OperationId, OperationTarget};
use crate::machines::connections::Connections;
use crate::machines::servers;
use crate::operator::Operator;
use crate::state::Snapshot;

pub(super) struct Inputs<'definition> {
    pub(super) named: &'definition Environment,
    pub(super) operator: Operator<'definition>,
    desired: Desired,
}

impl<'definition> Inputs<'definition> {
    pub(super) async fn read(run: &Run, document: &'definition Document, environment: &Name, host: &'definition Host, selection: &Selection) -> Result<Self, DeploymentError> {
        let named = crate::plan::environment(document, environment)?;
        let desired = match (selection, named.machines.as_slice()) {
            (Selection::Obsolete { .. }, []) if !named.routes.is_empty() || !named.daemons.is_empty() =>
                return Err(RemovalError::refused("the environment still declares routes or supervisor jobs").into()),
            (Selection::Obsolete { .. }, []) if named.instances.is_empty() && named.place.is_empty() && named.hosted.is_empty() && document.hosted.is_empty() => Desired::default(),
            (Selection::Workloads, _) if !named.retire_machines.is_empty() => return Err(RemovalError::refused("workload retirement cannot retire a provider machine").into()),
            (Selection::Obsolete { .. } | Selection::Workloads, _) => {
                let placed = crate::plan::placement(document, named)?;
                let published = placed.routes.iter().filter(|route| matches!(selection, Selection::Obsolete { .. }) && route.route.visibility == Visibility::Public);
                Desired {
                    applications: placed.processes.into_iter().map(|placed| placed.process).collect(),
                    containers: placed.resources.containers.into_iter().map(|container| container.id).collect(),
                    instances: placed.resources.instances.iter().map(|instance| instance.name().clone()).collect(),
                    hosted: placed.resources.instances.iter().filter(|instance| matches!(instance.placed.hosting, Hosting::Provider(_))).map(|instance| instance.name().clone()).collect(),
                    public_domains: published.map(|route| route.address.fqdn.clone()).collect(),
                }
            }
        };
        let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
        Ok(Self { named, operator, desired })
    }
}

pub(super) struct Runtime {
    pub(super) docker: Docker,
    pub(super) engine: String,
    pub(super) view: Observation,
    pub(super) upstreams: BTreeSet<SocketAddr>,
}

pub(super) struct Discovery {
    pub(super) machines: BTreeMap<Id<{ Kind::Machine }>, Runtime>,
    pub(super) actions: Vec<(OperationTarget, Effect)>,
    pub(super) outcomes: Vec<Outcome>,
    pub(super) proposals: BTreeMap<Domain, RecordPlan>,
}

impl Inputs<'_> {
    pub(super) async fn discover(&self, removal: &Resources<'_>, state: &Snapshot, selection: &Selection, revision: Revision, bound: NonZero<usize>) -> Result<Discovery, DeploymentError> {
        let (named, Resources { project, accounts, recorded, .. }) = (self.named, *removal);
        let connections = Connections::new(&self.operator.host.home, project, named, accounts, &self.operator.held.names);
        let reached = stream::iter(&named.machines)
            .map(async |machine| {
                let runtime = async {
                    let access = servers::observe(&connections, machine, state).await?;
                    let docker = Docker::connect(zirbana_docker::Host::from(&access.connected(machine.id.name())?))?;
                    let live = async {
                        match selection {
                            Selection::Obsolete { .. } => crate::ingress::live_backends(&docker, project).await,
                            Selection::Workloads => Ok(BTreeSet::new()),
                        }
                    };
                    let (identity, view, live) = tokio::join!(docker.api().info(), Box::pin(docker.observe_project(project, bound)), live);
                    let engine = identity
                        .map_err(DeploymentError::from)
                        .and_then(|info| info.id.filter(|id| !id.is_empty()).ok_or_else(|| RemovalError::refused("Docker engine did not provide an identity").into()));
                    Validated::from(engine)
                        .map3(Validated::from(view.map_err(DeploymentError::from)), Validated::from(live), |engine, view, live| Runtime {
                            docker,
                            engine,
                            view,
                            upstreams: live.into_iter().map(|address| SocketAddr::new(address.ip().to_canonical(), address.port())).collect(),
                        })
                        .ok()
                        .map_err(DeploymentError::from)
                }
                .await;
                (machine.id.clone(), runtime)
            })
            .buffer_unordered(bound.get())
            .collect::<BTreeMap<_, _>>()
            .await;
        let counts = reached.values().filter_map(|runtime| runtime.as_ref().ok()).map(|runtime| runtime.engine.clone()).counts();
        let (machines, mut outcomes): (BTreeMap<_, _>, Vec<_>) = reached.into_iter().partition_map(|(machine, runtime)| {
            let runtime = runtime.and_then(|runtime| match counts.get(&runtime.engine) {
                Some(1) => Ok(runtime),
                _ => Err(RemovalError::refused(format!("several machines resolve to Docker engine {}", runtime.engine)).into()),
            });
            match runtime {
                Ok(runtime) => itertools::Either::Left((machine, runtime)),
                Err(error) => itertools::Either::Right(unavailable(Location::Machine(machine.name().clone()), error)),
            }
        });
        let (dns, providers) = tokio::join!(
            stream::iter(dns::obsolete(state, &self.desired.public_domains, revision))
                .map(async |(domain, retirement)| {
                    let proposal = async {
                        let Some(publication) = retirement? else { return Ok(None) };
                        let docker = &machines.get(&publication.owner).ok_or_else(|| RemovalError::refused("the ingress machine is unavailable for DNS retirement"))?.docker;
                        let proposal = publication.proposal(recorded, docker, project, accounts, state).await?;
                        let records = proposal
                            .changes()
                            .iter()
                            .filter_map(|change| match change {
                                RecordChange::Delete(record) => Some(record.clone()),
                                _ => None,
                            })
                            .collect();
                        Ok::<_, DeploymentError>(Some((Effect::Dns { publication: Box::new(publication), records }, proposal)))
                    }
                    .await;
                    (domain.clone(), proposal)
                })
                .buffered(bound.get())
                .collect::<Vec<_>>(),
            stream::iter(named.retire_machines.iter().filter(|request| !provider::is_retired(request, state)))
                .map(async |request| {
                    let probe = if named.machines.iter().any(|machine| machine.id == request.machine) {
                        Err(RemovalError::refused("the environment still assigns capacity to this machine").into())
                    } else {
                        provider::observe(request, accounts, state).await
                    };
                    (request.machine.clone(), probe)
                })
                .buffered(bound.get())
                .collect::<Vec<_>>(),
        );
        let (mut actions, mut proposals) = (Vec::new(), BTreeMap::new());
        for (domain, proposal) in dns {
            match proposal {
                Ok(Some((effect, proposal))) => {
                    proposals.insert(domain.clone(), proposal);
                    actions.push((OperationTarget::Route(domain), effect));
                }
                Ok(None) => (),
                Err(error) => outcomes.push(unavailable(Location::Native(OperationTarget::Route(domain)), error)),
            }
        }
        let history = protected(state);
        let upstreams = machines.values().flat_map(|runtime| runtime.upstreams.iter().copied()).collect::<BTreeSet<_>>();
        let backends = match selection {
            Selection::Workloads if machines.len() == named.machines.len() => BTreeMap::new(),
            _ => crate::ingress::retained_backends(state)?,
        };
        let mut docker = Vec::new();
        for (machine, runtime) in &machines {
            if matches!(selection, Selection::Workloads) {
                actions.push((OperationTarget::Machine(machine.clone()), Effect::Supervisor));
            }
            let impact = observed(project, machine, runtime, &self.desired, state, (&upstreams, history.get(machine), backends.get(machine.name())), selection);
            actions.extend(impact.settle.into_iter().map(|id| (id.target.clone(), Effect::Recover(id))));
            docker.extend(impact.remove.into_iter().map(|step| (step.stage, target(machine, &runtime.engine, &step.asset.id, step.stage), Effect::Docker(step))));
            let retained = impact.kept.into_iter().map(Retained::Workload).chain(impact.volumes.into_iter().map(Retained::Volume));
            outcomes.extend(retained.map(|resource| Outcome::Retained { machine: machine.name().clone(), resource }));
        }
        docker.sort_by_key(|(stage, ..)| *stage);
        actions.extend(docker.into_iter().map(|(_, target, effect)| (target, effect)));
        let mut retiring = BTreeSet::new();
        for (machine, probe) in providers {
            match probe {
                Ok(impact) => {
                    retiring.insert(machine.name().clone());
                    actions.push((OperationTarget::Machine(machine), Effect::Machine(impact)));
                }
                Err(error) => outcomes.push(unavailable(Location::Machine(machine.name().clone()), error)),
            }
        }
        if let Selection::Obsolete { data } = selection {
            let (effects, kept) = Box::pin(removal.discover(state, &self.desired.hosted, data)).await?;
            actions.extend(effects);
            outcomes.extend(kept);
        }
        let declared = named.machines.iter().map(|machine| machine.id.name()).collect::<BTreeSet<_>>();
        let held = state.records.iter().filter(|(_, record)| !record.is_vacant()).filter_map(|(address, _)| if let [Segment::Machine(name)] = address.segments() { Some(name.clone()) } else { None });
        let held = held.collect::<BTreeSet<_>>();
        let prior = held.iter().chain(state.contents.hosts.keys()).chain(state.contents.volumes.values()).collect::<BTreeSet<_>>();
        outcomes.extend(
            prior
                .difference(&declared)
                .filter(|machine| named.retire_machines.iter().all(|request| request.machine.name() != **machine))
                .map(|machine| unavailable(Location::Machine((*machine).clone()), RemovalError::refused("the prior allocation needs a machine declaration or a transfer before retirement"))),
        );
        outcomes.extend(declared.union(&prior).filter(|machine| !retiring.contains(**machine)).map(|machine| Outcome::Retained { machine: (*machine).clone(), resource: Retained::Machine }));
        Ok(Discovery { machines, actions, outcomes, proposals })
    }
}

fn target(machine: &Id<{ Kind::Machine }>, engine: &str, id: &str, stage: Stage) -> OperationTarget {
    match stage {
        Stage::Network => OperationTarget::Network { machine: machine.clone(), engine: engine.to_owned(), identity: id.to_owned() },
        Stage::Workload | Stage::ServiceFrontend | Stage::Service => OperationTarget::Container { machine: machine.clone(), engine: engine.to_owned(), identity: id.to_owned() },
    }
}

pub(super) fn operation(state: &Snapshot, target: &OperationTarget, revision: Revision) -> OperationId {
    state.journal().unsettled_for(target, OperationAction::Retire).map_or_else(|| OperationId { revision, target: target.clone(), action: OperationAction::Retire }, |(id, _)| id.clone())
}
