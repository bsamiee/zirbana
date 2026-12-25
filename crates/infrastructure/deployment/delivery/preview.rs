use core::error::Error;
use core::future::pending;
use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::error::Report;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use zirbana::environment::Environment;
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Segment};
use zirbana_code_hosts::Commit;
use zirbana_placement::services::{Hosting, NativeNames, hosted_service};
use zirbana_provisioning::execution::Execution;
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_state::StateFailure;

use super::ReconcileError;
use crate::DeploymentError;
use crate::accounts::requirements::Scope;
use crate::apply::execute;
use crate::changes::change;
use crate::host::{Host, Run};
use crate::ingress::dns;
use crate::machines::connections::Connections;
use crate::operator::Operator;
use crate::plan::{Apps, Proposal};
use crate::retirement::report::{Outcome, Settlement, Target};
use crate::retirement::{self, Selection};
use crate::rollout::{Applied, Promotion};
use crate::state::{Claim, ClaimStore, Snapshot};
use crate::suppliers::Suppliers;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Preview {
    pub source: Commit,
    pub pull: NonZero<u64>,
    pub expires: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Active {
    pub template: Name,
    pub preview: Preview,
    pub is_ending: bool,
    production: Name,
    environment: Environment,
}

impl Active {
    pub(super) fn address(&self) -> Address { Segment::Environment(self.environment.id.name().clone()).into() }

    async fn declare(&self, claim: &Claim) -> Result<(), DeploymentError> {
        let receipt = serde_json::to_value(self)?;
        claim.record(&self.address(), |record| record.intend(Action::Create, Value::Null, receipt)).await?;
        Ok(())
    }
}

pub(super) struct State {
    pub previews: BTreeMap<NonZero<u64>, Active>,
    storage: ClaimStore,
    index: Name,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INDEX]

impl State {
    pub(super) async fn read(run: &Run, document: &Document, production: &Name, host: &Host, repository: NonZero<u64>) -> Result<Self, DeploymentError> {
        let index = Name::try_new(format!("previews-{}", namespace(repository, production)))?;
        let storage = Operator::open(run, document, Some(crate::plan::environment(document, production)?), host, Scope::Access).await?.store().await?.clone();
        Ok(Self { previews: active(&storage.read(&index).await?)?, storage, index })
    }

    pub(super) async fn orphaned(&self, document: &Document, repository: NonZero<u64>) -> Result<Vec<Self>, DeploymentError> {
        let others = self.storage.environments().await?.into_iter().filter(|index| index.as_ref().starts_with("previews-") && *index != self.index);
        let reading = others.map(async |index| {
            let held = active(&self.storage.read(&index).await?)?.into_iter();
            let previews = held.filter(|(_, held)| held.preview.source.repository == repository && document.environment(&held.production).is_none()).collect();
            Ok(Self { previews, storage: self.storage.clone(), index })
        });
        join_all(reading).await.into_iter().collect()
    }

    pub(super) async fn source(&self, production: &Name) -> Result<Option<Commit>, DeploymentError> { Ok(self.storage.read(production).await?.applied().and_then(|applied| applied.source)) }

    pub(super) async fn apply(&self, run: &Run, document: &Document, production: &Name, host: &Host, template: &Name, preview: Preview) -> Result<Applied, DeploymentError> {
        let (environment, is_entered) = staged(document, production, template, preview)?;
        let access = Environment { secret_config: environment.secret_config.clone(), hosted: environment.hosted.clone(), id: environment.id.clone(), .. };
        let active = Active { template: template.clone(), preview, is_ending: false, production: production.clone(), environment: access };
        let target = environment.id.name().clone();
        let beside = document.environments.iter().filter(|held| held.id.name() != template).cloned();
        let document = Document { environments: beside.chain([environment]).collect(), ..document.clone() };
        let entrance = is_entered.then(|| Address::from(Segment::Environment(template.clone())));
        let claiming = zirbana_state::Scope::write(iter::once(active.address()).chain(entrance));
        let holder = host.claimant(format_args!("preview {production}"));
        let applying = self.storage.claimed(run, &self.index, claiming, &holder, async |claim| {
            (Timestamp::now() < preview.expires).ok_or(ReconcileError::Expired(preview.expires))?;
            let previews = self::active(&claim.state())?;
            (previews.get(&preview.pull) == self.previews.get(&preview.pull)).ok_or(ReconcileError::Changed(preview.pull))?;
            let rival = previews.values().find(|held| is_entered && held.template == *template && held.preview.pull != preview.pull);
            rival.map_or(Ok(()), |held| Err(ReconcileError::Gateway { template: template.clone(), pull: held.preview.pull }))?;
            active.declare(claim).await?;
            let proposal = Proposal::prepare(run, &document, &target, &Apps::new(), host).await?;
            Box::pin(proposal.apply(run, Some(Promotion { source: Some(preview.source), restores: None, .. }))).await
        });
        applying.await
    }

    pub(super) async fn retire(&self, run: &Run, document: &Document, host: &Host, retiring: &Active) -> Result<Option<retirement::Applied>, DeploymentError> {
        let address = retiring.address();
        let holder = host.claimant(format_args!("retire {address}"));
        let removing = self.storage.claimed(run, &self.index, zirbana_state::Scope::write([&address]), &holder, async |claim| {
            let previews = active(&claim.state())?;
            let Some(held) = previews.get(&retiring.preview.pull) else { return Ok(None) };
            (held == retiring).ok_or(ReconcileError::Changed(retiring.preview.pull))?;
            let applied = match self.storage.read(retiring.environment.id.name()).await?.declared {
                Some(declared) => {
                    Active { is_ending: true, ..retiring.clone() }.declare(claim).await?;
                    let machines = declared.machines.iter().rev().map(|machine| ((&machine.capacity, &machine.origin, &machine.connection.jump), machine)).collect::<BTreeMap<_, _>>();
                    let environment = Environment { machines: machines.into_values().cloned().collect(), ..retiring.environment.clone() };
                    let document = Document { apps: Vec::new(), environments: vec![environment], ..document.clone() };
                    Some(Box::pin(clear(run, &document, host, &declared)).await?)
                }
                None => None,
            };
            if applied.as_ref().is_none_or(|applied| !applied.partial()) {
                claim.update(|draft| Ok::<_, StateFailure>(draft.records.remove(&address))).await?;
            }
            Ok(applied)
        });
        removing.await
    }
}

// --- [REMOVAL]

async fn clear(run: &Run, document: &Document, host: &Host, declared: &Environment) -> Result<retirement::Applied, DeploymentError> {
    let target = declared.id.name();
    let named = crate::plan::environment(document, target)?;
    let operator = Operator::open(run, document, Some(named), host, Scope::Access).await?;
    let connections = &operator.connections(declared);
    let (whole, command) = (zirbana_state::Scope::everything(), format!("retire {target}"));
    let settling = operator.claimed(run, whole.clone(), &command, async |claim| {
        let releasing = claim.update(|held| {
            held.records.values_mut().for_each(|record| record.protect(false));
            Ok::<_, StateFailure>(())
        });
        releasing.await?;
        let state = &claim.state();
        let suppliers = operator.suppliers(connections, claim, state);
        let open = state.records.iter().filter_map(|(address, record)| Some((address, record.open().filter(|order| order.action != Action::Remove)?)));
        let (routes, others): (Vec<_>, Vec<_>) = open.partition(|(address, _)| matches!(address.segments(), [Segment::Route(_)]));
        for (route, order) in routes {
            dns::close(&operator.accounts, claim, route, order).await?;
        }
        let ordered = others.into_iter().filter(|(address, _)| is_tunnel(address)).map(|(tunnel, order)| order.resumed(tunnel.clone()));
        DeploymentError::all(performed(run, &suppliers, claim, ordered.collect()).await?.into_values().filter_map(Result::err))
    });
    settling.await?;
    let planned = retirement::plan(run, document, target, host, Selection::Workloads).await?;
    let retirement::Applied { outcomes, failures } = Box::pin(planned.apply(run, document, host)).await?;
    let emptying = operator.claimed(run, whole, &command, async |claim| {
        let state = &claim.state();
        let suppliers = operator.suppliers(connections, claim, state);
        let is_reached = |machine: &&Machine| !outcomes.iter().any(|held| held.target == Target::Resource((&machine.id).into()) && matches!(held.settlement, Settlement::Unavailable(_)));
        let emptied = run.bounded(async || {
            let emptying = stream::iter(named.machines.iter().filter(is_reached)).map(async |machine| {
                let emptied = empty(connections, machine, claim, run.parallel).await;
                emptied.unwrap_or_else(|error| vec![removed(Target::Resource((&machine.id).into()), Err(error))])
            });
            Ok::<_, DeploymentError>(emptying.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await.concat())
        });
        let emptied = emptied.await?;
        let created = state.standing().filter(|address| is_tunnel(address)).map(|tunnel| Ok::<_, DeploymentError>((tunnel, state.is_adopted(tunnel)?)));
        let created = created.filter_ok(|(_, is_adopted)| !is_adopted).map_ok(|(tunnel, _)| change(state, tunnel.clone(), Action::Remove, Value::Null));
        let closed = performed(run, &suppliers, claim, created.collect::<Result<_, DeploymentError>>()?).await?;
        let closed = closed.into_iter().map(|(tunnel, result)| removed(Target::Resource(tunnel), result));
        let outcomes = outcomes.into_iter().filter(|held| !matches!(held.target, Target::Volume { .. })).chain(emptied).chain(closed);
        let applied = retirement::Applied { outcomes: outcomes.collect(), failures };
        if !applied.partial() {
            let forgetting = claim.update(|held| {
                *held = Snapshot::default();
                Ok::<_, StateFailure>(())
            });
            forgetting.await?;
        }
        Ok(applied)
    });
    emptying.await
}

fn is_tunnel(address: &Address) -> bool { matches!(address.segments(), [Segment::Zone(_), Segment::Tunnel]) }

async fn performed(run: &Run, suppliers: &Suppliers<'_>, claim: &Claim, changes: Vec<Change<Address, Value>>) -> Result<BTreeMap<Address, Result<(), DeploymentError>>, DeploymentError> {
    let mut results = changes.iter().map(|change| (change.address.clone(), Ok(()))).collect::<BTreeMap<_, _>>();
    let performing = execute(run, Graph::new(changes, [])?, BTreeMap::new(), claim, false, pending(), async |step| Box::pin(suppliers.perform(step, None)).await);
    let (Execution { failed, .. }, ended) = performing.await;
    ended.map_or(Ok(()), Err)?;
    results.extend(failed.into_iter().map(|(address, failure)| (address, Err(failure))));
    Ok(results)
}

async fn empty(connections: &Connections<'_>, machine: &Machine, claim: &Claim, bound: NonZero<usize>) -> Result<Vec<Outcome>, DeploymentError> {
    let (docker, project) = (claim.fenced(connections.docker(machine, &claim.state()).await?), connections.project);
    let volumes = docker.observe_project(project, bound).await?.volumes.into_iter().filter(|volume| project.owns(Some(&volume.labels)));
    let removing = stream::iter(volumes).map(async |volume| {
        let result = docker.remove_volume(&volume.name).await;
        removed(Target::Volume { machine: machine.id.clone(), name: volume.name }, result)
    });
    Ok(removing.buffer_unordered(bound.get()).collect().await)
}

fn removed(target: Target, result: Result<(), impl Error>) -> Outcome {
    Outcome { target, settlement: result.map_or_else(|error| Settlement::Unavailable(Report::new(error).to_string()), |()| Settlement::Removed) }
}

// --- [ENVIRONMENTS]

fn active(state: &Snapshot) -> Result<BTreeMap<NonZero<u64>, Active>, DeploymentError> {
    let held = state.records.values().filter_map(|record| record.open()?.receipt.as_ref());
    held.map(|held| Ok(serde_path_to_error::deserialize::<_, Active>(held).map(|active| (active.preview.pull, active))?)).collect()
}

fn staged(document: &Document, production: &Name, template: &Name, preview: Preview) -> Result<(Environment, bool), DeploymentError> {
    let (original, serving) = (crate::plan::environment(document, template)?, crate::plan::environment(document, production)?);
    let placement = crate::plan::placement(document, original, &NativeNames::default())?;
    let mut running = document.apps.iter().filter(|app| original.apps.as_ref().is_none_or(|apps| apps.contains(&app.id)));
    let reads_secrets = running.any(|app| app.secrets().next().is_some());
    let is_managed = matches!(hosted_service(document, original, ServiceKind::SecretStore), Some(HostedService::DopplerProject {}));
    let has_own_secrets = is_managed && original.secret_configuration() != serving.secret_configuration();
    let is_self_contained = original.assets().next().is_none() && original.retire_machines.is_empty() && original.networks.is_empty() && original.backup.is_none();
    let is_zoned = || original.ingress.is_some() && original.routes.iter().all(|route| route.zone.as_ref().is_none_or(|zone| Some(zone) == original.zone.as_ref()));
    let requirements = [
        (template != production, "to differ from the environment that delivery promotes"),
        (!reads_secrets || has_own_secrets, "a hosted secret store with another `secretConfig` than the environment that delivery promotes, as its apps read secrets"),
        (original.machines.iter().all(|machine| matches!(machine.reach(), Reach::Direct(..) | Reach::Found(_))), "machines that exist and answer over SSH"),
        (is_self_contained, "no disks, snapshots, addresses, images, networks, backups or machines to retire"),
        (placement.routes.is_empty() || is_zoned(), "an ingress, and one zone for all its routes"),
        (placement.resources.daemons.is_empty(), "containers in place of daemons"),
        (placement.resources.instances.iter().all(|instance| matches!(instance.placed.hosting, Hosting::Machine { .. })), "services that run on its own machines"),
    ];
    let lacking = requirements.into_iter().find(|(is_met, _)| !is_met);
    lacking.map_or(Ok(()), |(_, requirement)| Err(ReconcileError::Template { template: template.clone(), requirement }))?;
    let name = Name::try_new(format!("pr-{}-{}", preview.pull, namespace(preview.source.repository, production)))?;
    let secret_config = Some(original.secret_configuration().clone());
    let is_entered = original.public_ingress(&placement.routes).is_some();
    Ok((Environment { id: Id::try_from(name.clone())?, label: Some(name), secret_config, ..original.clone() }, is_entered))
}

fn namespace(repository: NonZero<u64>, production: &Name) -> String {
    let mut scope = Sha256::new();
    scope.update(repository.get().to_be_bytes());
    scope.update(production.as_ref().as_bytes());
    hex::encode(&scope.finalize().0[..6])
}
