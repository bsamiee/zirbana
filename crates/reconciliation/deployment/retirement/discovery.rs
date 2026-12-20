use core::net::IpAddr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use futures::{StreamExt, stream};
use itertools::Itertools;
use zirbana_docker::endpoint::{Docker, dialed};
use zirbana_docker::project::Project;
use zirbana_docker::rollout::{ProjectObservation, observe_project};
use zirbana_document::definition::Document;
use zirbana_document::environment::{Environment, Visibility};
use zirbana_document::identity::{Id, Kind};
use zirbana_document::names::{Domain, Name};
use zirbana_state::bucket::Revision;
use zirbana_state::environment::EnvironmentState;
use zirbana_state::journal::{OperationAction, OperationId, OperationTarget};
use zirbana_vendors::account::Accounts;
use zirbana_vendors::dns::{Edit, Plan};
use zirbana_vendors::doppler::Secrets;

use super::observation::{Desired, observed, protected};
use super::report::{Effect, Location, Outcome, Retained, Stage};
use super::{RetirementError, Selection, provider, unavailable};
use crate::host::Host;
use crate::ingress::dns;
use crate::inventory::access_inputs;
use crate::remote::server;
use crate::error::{DeploymentError, DriverError};

pub(super) struct Inputs<'definition> {
    pub(super) named: &'definition Environment,
    pub(super) held: Secrets,
    pub(super) native: bool,
    desired: Desired,
}

impl<'definition> Inputs<'definition> {
    pub(super) async fn read(document: &'definition Document, environment: &Name, host: &Host, selection: Selection) -> Result<Self, DeploymentError> {
        let named = crate::plan::environment(document, environment)?;
        let desired = match (selection, named.machines.as_slice()) {
            (Selection::Obsolete, []) if named.routes.is_empty() && named.daemons.is_empty() => Desired::default(),
            (Selection::Obsolete, []) => return Err(RetirementError::Routed.into()),
            (Selection::Workloads, _) if !named.retire_machines.is_empty() => return Err(RetirementError::WorkloadsOnly.into()),
            (Selection::Obsolete | Selection::Workloads, _) => {
                let placed = zirbana_plan::placement::placed(document, named).map_err(|refusals| DeploymentError::Refused { refusals, environment: Some(environment.clone()) })?;
                match selection {
                    Selection::Workloads if !placed.routes.is_empty() || !placed.resources.daemons.is_empty() => return Err(RetirementError::Routed.into()),
                    Selection::Obsolete | Selection::Workloads => (),
                }
                Desired {
                    applications: placed.processes.into_iter().map(|run| run.process).collect(),
                    containers: placed.resources.containers.into_iter().map(|container| container.id).collect(),
                    instances: placed.resources.instances.into_iter().map(|instance| instance.name().clone()).collect(),
                    public_domains: placed.routes.iter().filter(|route| route.route.visibility == Visibility::Public).map(crate::ingress::domain).collect::<Result<_, _>>()?,
                }
            }
        };
        let (held, native) = access_inputs(document, named, host).await;
        Ok(Self { named, held, native, desired })
    }
}

pub(super) struct Runtime {
    pub(super) docker: Docker,
    pub(super) engine: String,
    pub(super) view: ProjectObservation,
    upstreams: BTreeSet<IpAddr>,
}

pub(super) struct Discovery {
    pub(super) machines: BTreeMap<Id<{ Kind::Machine }>, Runtime>,
    pub(super) actions: Vec<(OperationTarget, Effect)>,
    pub(super) outcomes: Vec<Outcome>,
    pub(super) proposals: BTreeMap<Domain, Plan>,
}

impl Inputs<'_> {
    pub(super) async fn discover(&self, project: &Project, accounts: &Accounts<'_>, state: &EnvironmentState, selection: Selection, revision: Revision, bound: NonZero<usize>) -> Discovery {
        let named = self.named;
        let reached = stream::iter(&named.machines)
            .map(async |machine| {
                let runtime = async {
                    let access = server::observe(project, machine, accounts, &self.held.names, state).await?;
                    let docker = dialed(&access.connected(machine.id.name())?)?;
                    let (identity, view, live) = tokio::join!(docker.info(), observe_project(&docker, project, bound), crate::ingress::live_backends(&docker, project));
                    let engine = identity.map_err(DriverError::from)?.id.filter(|id| !id.is_empty()).ok_or(RetirementError::UnknownEngine)?;
                    Ok::<_, DeploymentError>(Runtime { docker, engine, view: view?, upstreams: live?.into_iter().map(|address| address.ip()).collect() })
                }
                .await;
                (machine.id.clone(), runtime)
            })
            .buffer_unordered(bound.get())
            .collect::<BTreeMap<_, _>>()
            .await;
        let counts = reached.values().filter_map(|runtime| runtime.as_ref().ok()).map(|runtime| runtime.engine.clone()).counts();
        let (machines, mut outcomes): (BTreeMap<_, _>, Vec<_>) = reached
            .into_iter()
            .map(|(machine, runtime)| {
                let runtime = runtime.and_then(|runtime| match counts.get(&runtime.engine) {
                    Some(1) => Ok(runtime),
                    _ => Err(RetirementError::RepeatedEngine(runtime.engine).into()),
                });
                runtime.map_err(|error| unavailable(Location::Machine(machine.name().clone()), error)).map(|runtime| (machine, runtime))
            })
            .partition_result();
        let (dns, providers) = tokio::join!(
            stream::iter(dns::obsolete(state, &self.desired.public_domains, revision))
                .map(async |(domain, retirement)| {
                    let proposal = async {
                        let Some(publication) = retirement? else { return Ok(None) };
                        let docker = &machines.get(&publication.owner).ok_or(RetirementError::UnknownIngress)?.docker;
                        let proposal = publication.proposal(named, docker, project, accounts).await?;
                        let records = proposal
                            .edits()
                            .iter()
                            .filter_map(|edit| match edit {
                                Edit::Retire(record) => Some(record.clone()),
                                _ => None,
                            })
                            .collect();
                        Ok::<_, DeploymentError>(Some((Effect::Dns { publication, records }, proposal)))
                    }
                    .await;
                    (domain.clone(), proposal)
                })
                .buffered(bound.get())
                .collect::<Vec<_>>(),
            stream::iter(&named.retire_machines)
                .map(async |request| {
                    let probe = match named.machines.iter().any(|machine| machine.id == request.machine) {
                        true => Err(RetirementError::Assigned.into()),
                        false => provider::observe(request, accounts, state).await,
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
        let upstreams = machines.values().flat_map(|machine| machine.upstreams.iter().copied()).collect();
        let history = protected(state);
        let mut docker = Vec::new();
        for (machine, runtime) in &machines {
            let impact = observed(project, machine, runtime, &self.desired, state, (&upstreams, history.get(machine)), selection);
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
        let declared = named.machines.iter().map(|machine| machine.id.name()).collect::<BTreeSet<_>>();
        let prior = state.servers.keys().chain(state.hosts.keys()).chain(state.volumes.values()).collect::<BTreeSet<_>>();
        outcomes.extend(
            prior
                .difference(&declared)
                .filter(|machine| named.retire_machines.iter().all(|request| request.machine.name() != **machine))
                .map(|machine| unavailable(Location::Machine((*machine).clone()), RetirementError::UndeclaredMachine)),
        );
        outcomes.extend(declared.union(&prior).filter(|machine| !retiring.contains(**machine)).map(|machine| Outcome::Retained { machine: (*machine).clone(), resource: Retained::Machine }));
        Discovery { machines, actions, outcomes, proposals }
    }
}

fn target(machine: &Id<{ Kind::Machine }>, engine: &str, id: &str, stage: Stage) -> OperationTarget {
    match stage {
        Stage::Network => OperationTarget::Network { machine: machine.clone(), engine: engine.to_owned(), identity: id.to_owned() },
        Stage::Workload | Stage::ServiceFrontend | Stage::Service => OperationTarget::Container { machine: machine.clone(), engine: engine.to_owned(), identity: id.to_owned() },
    }
}

pub(super) fn operation(state: &EnvironmentState, target: &OperationTarget, revision: Revision) -> OperationId {
    state
        .journal()
        .iter()
        .filter(|(id, prior)| &id.target == target && id.action == OperationAction::Retire && prior.outcome().is_none())
        .max_by_key(|(id, prior)| (prior.at(), id.revision.id))
        .map_or_else(|| OperationId { revision, target: target.clone(), action: OperationAction::Retire }, |(id, _)| id.clone())
}
