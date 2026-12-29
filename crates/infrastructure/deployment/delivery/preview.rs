use core::error::Error;
use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use backon::{ExponentialBuilder, Retryable};
use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;
use zirbana::environment::Environment;
use zirbana::literal;
use zirbana::machine::{Machine, Reach, upkeep::Upkeep};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::github::Delivery;
use zirbana::reference::{Address, Id, Origin, ResourceOptions, Segment};
use zirbana::route::{Edge, Route, Visibility};
use zirbana::secrets::Sources;
use zirbana_code_hosts::Commit;
use zirbana_placement::services::{Hosting, NativeNames};
use zirbana_provisioning::execution::Execution;
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_state::StateFailure;

use super::{ReconcileError, records::Journal};
use crate::DeploymentError;
use crate::apply::{Schedule, execute};
use crate::changes::change;
use crate::host::{Host, Run};
use crate::ingress::{self, dns};
use crate::machines::connections::Connections;
use crate::operator::Operator;
use crate::plan::Proposal;
use crate::retirement::report::{Outcome, Settlement, Target};
use crate::retirement::{self, Selection};
use crate::rollout::Applied;
use crate::state::{Claim, ClaimStore, Observation, Snapshot};
use crate::suppliers::Suppliers;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Preview {
    pub source: Commit,
    pub pull: NonZero<u64>,
    pub expires: Timestamp,
}

impl Preview {
    pub(super) fn require_live(self, now: Timestamp) -> Result<(), ReconcileError> { (now < self.expires).ok_or(ReconcileError::Expired(self.expires)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Active<Request = Uuid> {
    #[serde(skip)]
    request: Request,
    pub template: Name,
    pub preview: Preview,
    generation: u64,
    pub deployments: BTreeSet<NonZero<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    publication: Option<Uuid>,
    pub phase: Phase,
    urls: BTreeSet<String>,
    production: Name,
    environment: Environment,
}

impl<Request> Active<Request> {
    pub(super) fn address(&self) -> Address { Segment::Environment(self.name().clone()).into() }

    pub(super) const fn name(&self) -> &Name { self.environment.id.name() }

    async fn declare(self, claim: &Claim) -> Result<Active, DeploymentError> {
        let receipt = serde_json::to_value(&self)?;
        let address = self.address();
        let request = claim.record(&address, |record| record.intend(&address, Action::Create, Value::Null, receipt, claim.begun())).await??;
        Ok(Active { request, ..self })
    }
}

impl Active {
    pub(super) fn serves(&self, preview: Preview) -> bool { self.preview == preview && self.phase == Phase::Ready }

    fn belongs_to(&self, preview: Preview) -> bool { self.preview.pull == preview.pull && self.preview.source.repository == preview.source.repository }

    pub(super) fn supersedes(&self, previous: &Self) -> bool {
        self.phase == Phase::Ready && self.generation > previous.generation && self.name() != previous.name() && self.belongs_to(previous.preview)
    }

    pub(super) fn endpoint(&self) -> Option<Url> { self.urls.first().and_then(|url| url.parse().ok()) }

    pub(super) fn summary(&self) -> Summary {
        let Self { template, preview, phase, urls, production, .. } = self;
        Summary {
            environment: self.name().clone(),
            production: production.clone(),
            template: template.clone(),
            pull: preview.pull,
            repository: preview.source.repository,
            revision: preview.source.id.to_string(),
            expires: preview.expires,
            phase: *phase,
            urls: urls.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::Display)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Phase {
    Preparing,
    Ready,
    Removing,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub environment: Name,
    pub production: Name,
    pub template: Name,
    pub pull: NonZero<u64>,
    pub repository: NonZero<u64>,
    pub revision: String,
    #[schemars(with = "String")]
    pub expires: Timestamp,
    pub phase: Phase,
    pub urls: BTreeSet<String>,
}

impl fmt::Display for Summary {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(out, "{} {} for pull request #{} at {}, expires {}", self.environment, self.phase, self.pull, self.revision, self.expires)?;
        self.urls.iter().try_for_each(|url| writeln!(out, "  {url}"))
    }
}

pub(super) struct State {
    previews: BTreeMap<Address, Active>,
    storage: ClaimStore,
    lease: ClaimStore,
    production: Name,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn list(run: &Run, document: &Document, production: &Name, host: &Host) -> Result<Vec<Summary>, DeploymentError> {
    let state = State::read(run, document, production, host).await?;
    Ok(state.delivered(document, None).map(Active::summary).collect())
}

pub async fn remove(run: &Run, document: &Document, production: &Name, preview: &Name, host: &Host) -> Result<Option<retirement::Applied>, DeploymentError> {
    let state = State::read(run, document, production, host).await?;
    match state.delivered(document, None).find(|active| active.name() == preview) {
        Some(active) => Box::pin(state.retire(run, document, host, active, None, None)).await,
        None => Ok(None),
    }
}

pub(crate) fn index() -> Name { literal!(Name, "index") }

pub(crate) fn index_environment(document: &Document) -> Option<&Environment> {
    document
        .secrets
        .state
        .is_none()
        .then(|| document.delivery.as_ref().and_then(|Delivery::GitHub(delivery)| document.environment(delivery.production.name())).or_else(|| document.environments.first()))
        .flatten()
}

pub(crate) fn environments(state: &zirbana_state::Snapshot<Address, Snapshot>) -> Result<BTreeMap<Name, Environment>, DeploymentError> {
    state.iter().map(|(_, part)| active(part)).flatten_ok().map_ok(|(_, active)| (active.name().clone(), active.environment)).collect()
}

pub(crate) async fn gateway<T>(operator: &Operator<'_>, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    match operator.environment.filter(|named| named.preview) {
        Some(named) => {
            let (document, host) = (operator.document, operator.host);
            let shared = index_environment(document);
            let lease = if document.secret_sources(Some(named)).state == document.secret_sources(shared).state {
                operator.store().await?.clone()
            } else {
                ClaimStore::declared(document, host, shared).await?.previews()
            };
            let (index, holder) = (index(), host.claimant(format_args!("preview ingress {}", named.id)));
            let acquire = || lease.open(&index, zirbana_state::Scope::write([Segment::Ingress]), &holder);
            let retry = ExponentialBuilder::default().with_jitter().without_max_times().with_total_delay(Some(lease.environment(&index).lease.saturating_mul(2)));
            let claim = acquire.retry(retry).when(|error| matches!(error, StateFailure::Held { address: Some(_), .. })).await?;
            crate::host::released(claim, Box::pin(work()).await).await
        }
        None => Box::pin(work()).await,
    }
}

// --- [INDEX]

impl State {
    pub(super) async fn read(run: &Run, document: &Document, production: &Name, host: &Host) -> Result<Self, DeploymentError> {
        let named = crate::plan::environment(document, production)?;
        run.bounded(async || {
            let storage = ClaimStore::declared(document, host, Some(named)).await?;
            let shared = index_environment(document);
            let lease =
                if document.secret_sources(shared).state == document.secret_sources(Some(named)).state { storage.previews() } else { ClaimStore::declared(document, host, shared).await?.previews() };
            Ok(Self { previews: active(&lease.read(&index()).await?)?, storage, lease, production: production.clone() })
        })
        .await
    }

    pub(super) fn delivered(&self, document: &Document, repository: Option<NonZero<u64>>) -> impl Iterator<Item = &Active> {
        let inherits = document.delivery.as_ref().is_none_or(|Delivery::GitHub(delivery)| delivery.production.name() == &self.production);
        self.previews.values().filter(move |held| {
            repository.is_none_or(|repository| held.preview.source.repository == repository) && (held.production == self.production || inherits && document.environment(&held.production).is_none())
        })
    }

    pub(super) async fn source(&self) -> Result<Option<Commit>, DeploymentError> { Ok(self.storage.read(&self.production).await?.applied().and_then(|applied| applied.source)) }

    pub(super) fn ready(&self, target: &Name, preview: Preview, publication: Uuid) -> Option<&Active> {
        self.previews.get(&Address::from(Segment::Environment(target.clone()))).filter(|held| held.serves(preview) && held.publication == Some(publication))
    }

    async fn keep_ready(&self, run: &Run, host: &Host, held: &Active) -> Result<(), DeploymentError> {
        match held.publication {
            Some(publication) => Journal::stored(self.storage.clone(), &held.production, host).keep_ready(run, publication, held.endpoint()).await,
            None => Ok(()),
        }
    }

    fn name(&self, document: &Document, template: &Name, preview: Preview) -> Result<Name, DeploymentError> {
        let origin = Sha256::new()
            .chain_update(preview.source.repository.get().to_be_bytes())
            .chain_update(document.backend.as_ref())
            .chain_update([0])
            .chain_update(self.production.as_ref())
            .chain_update([0])
            .chain_update(template.as_ref())
            .finalize();
        let name = Name::try_new(format!("pr-{}-{:.12}", preview.pull, hex::encode(origin)))?;
        let same = |active: &Active| active.template == *template && active.belongs_to(preview);
        match self.previews.get(&Address::from(Segment::Environment(name.clone()))) {
            Some(active) if same(active) && active.production == self.production => Ok(name),
            Some(_) => Err(ReconcileError::Occupied(name).into()),
            None => Ok(self.delivered(document, None).filter(|active| same(active)).exactly_one().map_or(name, |active| active.name().clone())),
        }
    }

    pub(super) fn subject<'plan>(&'plan self, trusted: Commit, pending: &'plan Active<()>) -> impl Serialize + 'plan {
        let history = Self::prior(&self.previews, pending.preview).map(|held| (held.request, held)).collect::<Vec<_>>();
        (trusted, pending, history)
    }

    fn prior(previews: &BTreeMap<Address, Active>, preview: Preview) -> impl Iterator<Item = &Active> { previews.values().filter(move |held| held.belongs_to(preview)) }

    pub(super) fn stage(&self, document: &Document, template: &Name, preview: Preview) -> Result<(Document, Active<()>), DeploymentError> {
        if let Some(removing) = self.delivered(document, Some(preview.source.repository)).find(|active| active.phase == Phase::Removing && active.preview.pull == preview.pull) {
            return Err(ReconcileError::Removing(removing.name().clone()).into());
        }
        let name = self.name(document, template, preview)?;
        let held = self.previews.get(&Address::from(Segment::Environment(name.clone())));
        let candidate = staged(document, &self.production, template, name, held)?;
        let environment = Environment { secrets: candidate.secrets.clone(), hosted: candidate.hosted.clone(), id: candidate.id.clone(), .. };
        let active = Active {
            request: (),
            template: template.clone(),
            preview,
            generation: Self::prior(&self.previews, preview).map(|previous| previous.generation).max().unwrap_or_default().saturating_add(1),
            deployments: held.map_or_default(|active| active.deployments.clone()),
            publication: None,
            phase: Phase::Preparing,
            urls: urls(&candidate, document),
            production: self.production.clone(),
            environment,
        };
        Ok((project(document, candidate), active))
    }

    pub(super) async fn apply(
        &self,
        run: &Run,
        delivery: &super::Delivery<'_>,
        trusted: Commit,
        pending: Active<()>,
        proposal: Proposal<'_>,
        publication: Option<(Uuid, NonZero<u64>)>,
    ) -> Result<(Applied, Active), DeploymentError> {
        let (index, address, preview) = (index(), pending.address(), pending.preview);
        let holder = delivery.host.claimant(format_args!("preview {}", pending.name()));
        let history = || Self::prior(&self.previews, preview);
        let scope = zirbana_state::Scope::write([format_args!("{address}"), format_args!("pull:{}/{}", preview.source.repository, preview.pull)])
            .reading(history().map(Active::address).filter(|other| *other != address));
        let current = || delivery.current(run, trusted, preview);
        let applying = self.lease.claimed(run, &index, scope, &holder, async |claim| {
            let held = self.previews.get(&address);
            let observed = active(&claim.state())?;
            (observed.get(&address) == held && Self::prior(&observed, preview).eq(history())).ok_or(ReconcileError::Changed(preview.pull))?;
            if let Some(held) = held {
                self.keep_ready(run, delivery.host, held).await?;
            }
            current().await?;
            let (stamp, deployment) = publication.unzip();
            let pending = Active { deployments: pending.deployments.into_iter().chain(deployment).collect(), ..pending }.declare(claim).await?;
            preview.require_live(Timestamp::now())?;
            let release = super::promotion(preview.source, &proposal, stamp);
            let applied = Box::pin(proposal.apply_resolved(run, Some(release))).await?;
            if !applied.outcome.failures.is_empty() || !applied.outcome.withheld.is_empty() {
                return Ok((applied, pending));
            }
            current().await?;
            let deployments = deployment.map_or(pending.deployments, |id| BTreeSet::from([id]));
            let completed = Active { deployments, publication: stamp, phase: Phase::Ready, ..pending }.declare(claim).await?;
            Ok((applied, completed))
        });
        Box::pin(applying).await
    }

    pub(super) async fn retire(
        &self,
        run: &Run,
        document: &Document,
        host: &Host,
        retiring: &Active,
        delivery: Option<&super::Delivery<'_>>,
        replacement: Option<&Active>,
    ) -> Result<Option<retirement::Applied>, DeploymentError> {
        let address = retiring.address();
        let index = index();
        let holder = host.claimant(format_args!("retire {address}"));
        let scope = zirbana_state::Scope::write([&address]).reading(replacement.map(Active::address));
        let removing = self.lease.claimed(run, &index, scope, &holder, async |claim| {
            let mut observed = active(&claim.state())?;
            let Some(held) = observed.remove(&address) else { return Ok(None) };
            let replaced = replacement.is_none_or(|ready| ready.supersedes(&held) && observed.get(&ready.address()) == Some(ready));
            (&held == retiring && replaced).ok_or(ReconcileError::Changed(retiring.preview.pull))?;
            match held.phase {
                Phase::Removing => claim.require_current().await?,
                Phase::Preparing | Phase::Ready => {
                    self.keep_ready(run, host, &held).await?;
                    Active { publication: None, phase: Phase::Removing, ..held }.declare(claim).await?;
                }
            }
            let access = ClaimStore::declared(document, host, Some(&retiring.environment)).await?.previews();
            let Observation { snapshot, readers, .. } = access.inspect(retiring.name()).await?;
            let partition = (snapshot.is_some() || readers.is_some()).then(|| access.environment(retiring.name()));
            let applied = match snapshot.and_then(|state| state.declared) {
                Some(declared) => {
                    (declared.id == retiring.environment.id).ok_or(ReconcileError::Changed(retiring.preview.pull))?;
                    let machines = declared.machines.iter().rev().map(|machine| ((&machine.capacity, &machine.origin, &machine.connection.jump), machine)).collect::<BTreeMap<_, _>>();
                    let environment = Environment { machines: machines.into_values().cloned().collect(), preview: true, ..retiring.environment.clone() };
                    let document = Document { apps: Vec::new(), ..project(document, environment) };
                    Box::pin(clear(run, &document, host, &declared, claim)).await?
                }
                None => retirement::Applied { outcomes: Vec::new(), failures: Vec::new() },
            };
            if applied.is_partial() {
                return Ok(Some(applied));
            }
            let finish = async {
                if let Some(partition) = partition {
                    let resources = partition.claim::<Address, Snapshot>(zirbana_state::Scope::everything(), &holder).await?;
                    let resetting = async {
                        claim.require_current().await?;
                        crate::workloads::reset(&partition, &holder).await
                    };
                    match resetting.await {
                        Ok(()) => resources.reset().await?,
                        Err(error) => return DeploymentError::cleaned(Err(error.into()), resources.release().await.map_err(Into::into)),
                    }
                }
                let journal = Journal::stored(self.storage.clone(), &retiring.production, host);
                retiring.deactivate(run, delivery, &journal).await?;
                claim.update(|draft| Ok::<_, StateFailure>(draft.records.remove(&address))).await?;
                Ok::<_, DeploymentError>(())
            };
            Ok(Some(match finish.await {
                Ok(()) => applied,
                Err(error) => retirement::Applied { failures: vec![error], ..applied },
            }))
        });
        removing.await
    }
}

// --- [REMOVAL]

async fn clear(run: &Run, document: &Document, host: &Host, declared: &Environment, index: &Claim) -> Result<retirement::Applied, DeploymentError> {
    let target = declared.id.name();
    let named = crate::plan::environment(document, target)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let connections = &operator.connections(declared);
    let (whole, command) = (zirbana_state::Scope::everything(), format!("retire {target}"));
    let settling = operator.claimed(run, whole.clone(), &command, async |claim| {
        index.require_current().await?;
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
            dns::close(claim, route, order).await?;
        }
        let ordered = others.into_iter().filter(|(address, _)| is_tunnel(address)).map(|(tunnel, order)| order.resumed(tunnel.clone()));
        DeploymentError::all(performed(run, &suppliers, claim, ordered.collect()).await?.into_values().filter_map(Result::err))?;
        let published = ingress::publications(state)?.into_iter().map(|(_, publication)| publication.gateway).collect::<BTreeSet<_>>();
        let serves = |machine: &&Machine| published.contains(&machine.id) || state.record(&Address::from(&machine.id).child(Segment::Ingress)).is_some();
        for machine in named.machines.iter().filter(serves) {
            let docker = claim.fenced(connections.docker(machine, state).await?);
            gateway(&operator, async || ingress::close(&docker, &operator.project, &machine.id, state, run.parallel).await).await?;
        }
        Ok(())
    });
    settling.await?;
    let planned = retirement::plan(run, document, target, host, Selection::Workloads).await?;
    index.require_current().await?;
    let retirement::Applied { outcomes, failures } = Box::pin(planned.apply(run, document, host)).await?;
    let emptying = operator.claimed(run, whole, &command, async |claim| {
        index.require_current().await?;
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
        let routed = dns::routed_resources(state, |_| true)?;
        let created = state.standing().filter(|address| is_tunnel(address)).map(|tunnel| Ok::<_, DeploymentError>((tunnel, state.is_adopted(tunnel)?)));
        let created = created.filter_ok(|(_, is_adopted)| !is_adopted).map_ok(|(tunnel, _)| tunnel).collect::<Result<BTreeSet<_>, DeploymentError>>()?;
        let (pending, ready): (Vec<_>, Vec<_>) = created.into_iter().partition(|tunnel| routed.contains(*tunnel));
        let pending = pending.into_iter().map(|tunnel| Outcome { target: Target::Resource(tunnel.clone()), settlement: Settlement::Unavailable("waiting for DNS withdrawal".to_owned()) });
        let changes = ready.into_iter().map(|tunnel| change(state, tunnel.clone(), Action::Remove, Value::Null));
        let closed = performed(run, &suppliers, claim, changes.collect()).await?;
        let closed = closed.into_iter().map(|(tunnel, result)| removed(Target::Resource(tunnel), result));
        let outcomes = outcomes.into_iter().filter(|held| !matches!(held.target, Target::Volume { .. })).chain(emptied).chain(pending).chain(closed);
        Ok(retirement::Applied { outcomes: outcomes.collect(), failures })
    });
    emptying.await
}

fn is_tunnel(address: &Address) -> bool { matches!(address.segments(), [Segment::Zone(_), Segment::Tunnel]) }

async fn performed(run: &Run, suppliers: &Suppliers<'_>, claim: &Claim, changes: Vec<Change<Address, Value>>) -> Result<BTreeMap<Address, Result<(), DeploymentError>>, DeploymentError> {
    let mut results = changes.iter().map(|change| (change.address.clone(), Ok(()))).collect::<BTreeMap<_, _>>();
    let performing = execute(run, Graph::new(changes, [])?, claim, Schedule { .. }, async |step| Box::pin(suppliers.perform(step, None)).await);
    let (Execution { failed, withheld, .. }, ended) = performing.await;
    ended.map_or(Ok(()), Err)?;
    results.extend(withheld.into_keys().map(|address| (address, Err(DeploymentError::Unresolved("preview tunnel operations")))));
    results.extend(failed.into_iter().map(|(address, failure)| (address, Err(failure))));
    Ok(results)
}

async fn empty(connections: &Connections<'_>, machine: &Machine, claim: &Claim, bound: NonZero<usize>) -> Result<Vec<Outcome>, DeploymentError> {
    let (docker, project) = (claim.fenced(connections.docker(machine, &claim.state()).await?), connections.project);
    let observed = docker.observe_project(project, bound).await?;
    observed.volumes_complete.ok_or_else(|| DeploymentError::Unsupported { target: machine.id.name().clone(), reason: "Docker could not list every preview volume".to_owned() })?;
    let volumes = observed.volumes.into_iter().filter(|volume| project.owns_volume(volume, None));
    let removing = stream::iter(volumes).map(async |volume| {
        let result = docker.remove_observed_volume(&volume).await;
        removed(Target::Volume { machine: machine.id.clone(), name: volume.name }, result)
    });
    Ok(removing.buffer_unordered(bound.get()).collect().await)
}

fn removed(target: Target, result: Result<(), impl Error>) -> Outcome {
    Outcome { target, settlement: result.map_or_else(|error| Settlement::Unavailable(Report::new(error).to_string()), |()| Settlement::Removed) }
}

// --- [ENVIRONMENTS]

fn active(state: &Snapshot) -> Result<BTreeMap<Address, Active>, DeploymentError> {
    let held = state.records.iter().filter_map(|(address, record)| {
        let request = record.open()?;
        Some((address, request.id, request.receipt.as_ref()?))
    });
    held.map(|(address, request, receipt)| {
        let active = Active { request, ..serde_path_to_error::deserialize::<_, Active<()>>(receipt)? };
        (*address == active.address()).then_some(()).ok_or_else(|| ReconcileError::Occupied(active.name().clone()))?;
        Ok((address.clone(), active))
    })
    .collect()
}

fn staged(document: &Document, production: &Name, template: &Name, name: Name, previous: Option<&Active>) -> Result<Environment, DeploymentError> {
    let original = crate::plan::environment(document, template)?;
    let placement = crate::plan::placement(document, original, &NativeNames::default())?;
    let is_self_contained = original.assets().next().is_none() && original.retire_machines.is_empty() && original.networks.is_empty() && original.backup.is_none();
    let requirements = [
        (template != production, "to differ from the environment that delivery promotes"),
        (original.machines.iter().all(|machine| matches!(machine.reach(), Reach::Direct(..) | Reach::Found(_))), "machines that exist and answer over SSH"),
        (is_self_contained, "no disks, snapshots, addresses, images, networks, backups or machines to retire"),
        (placement.routes.is_empty() || original.ingress.is_some(), "an ingress to serve its routes"),
        (placement.routes.iter().all(|route| route.route.visibility == Visibility::Public), "public routes reachable without the template's private network"),
        (placement.resources.daemons.is_empty(), "containers in place of daemons"),
        (placement.resources.instances.iter().all(|instance| !matches!(instance.placed.hosting, Hosting::Provider(_))), "services that run on its own machines"),
    ];
    let lacking = requirements.into_iter().find(|(is_met, _)| !is_met);
    lacking.map_or(Ok(()), |(_, requirement)| Err(ReconcileError::Template { template: template.clone(), requirement }))?;
    let shared = document.declarations(Some(original)).into_iter().find(|held| !matches!(held.address.root(), Segment::Machine(_) | Segment::Zone(_)) && *held.origin != Origin::Create);
    shared.map_or(Ok(()), |held| Err(ReconcileError::Shared(held.address)))?;
    let machines = original.machines.iter().map(|machine| Machine { origin: machine.origin.observing(), options: ResourceOptions { .. }, upkeep: Upkeep { .. }, ..machine.clone() }).collect();
    let routes = original.routes.iter().map(|route| {
        let edge = route.edge.clone().map(|Edge::Tunnel(tunnel)| Edge::Tunnel(zirbana::provider::cloudflare::Tunnel { origin: Origin::Create, options: ResourceOptions { .. }, ..tunnel }));
        Route { zone: route.zone.as_ref().map(zirbana::provider::DnsZone::observing), edge, options: ResourceOptions { .. }, ..route.clone() }
    });
    let policy = document
        .delivery
        .as_ref()
        .and_then(|Delivery::GitHub(delivery)| (delivery.production.name() == production).then_some(delivery.preview.as_ref()).flatten().filter(|policy| policy.environment.name() == template));
    let sources = document.secret_sources(Some(original));
    let application = policy.and_then(|policy| policy.application_secrets.as_ref()).unwrap_or(sources.application);
    let state = previous.and_then(|active| active.environment.secrets.state.as_ref()).unwrap_or(sources.state);
    let environment = Environment {
        id: Id::try_from(name.clone())?,
        label: Some(name),
        preview: true,
        secrets: Sources { application: Some(application.clone()), suppliers: Some(sources.suppliers.clone()), state: Some(state.clone()) },
        maintenance: None,
        operators: Vec::new(),
        collection: None,
        monitoring: None,
        alerts: Vec::new(),
        receivers: Vec::new(),
        objectives: Vec::new(),
        zone: original.zone.as_ref().map(zirbana::provider::DnsZone::observing),
        routes: routes.collect(),
        machines,
        ..original.clone()
    };
    let preview_routes = placement
        .routes
        .iter()
        .filter_map(|route| {
            let preview = environment.route_address(&route.route).transpose()?;
            Some(preview.map(|preview| (route.address.fqdn.clone(), preview.fqdn)))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut hosts = document.environments.iter().flat_map(|named| named.addressed_routes(&document.apps).0);
    let occupied = hosts.find(|(_, route)| preview_routes.values().contains(&route.address.fqdn));
    if let Some((_, route)) = occupied {
        return Err(DeploymentError::Unsupported { target: environment.id.name().clone(), reason: format!("{} already serves a declared environment", route.address.fqdn) });
    }
    Ok(Environment { preview_routes, ..environment })
}

fn project(document: &Document, environment: Environment) -> Document {
    let state = Some(document.secret_sources(index_environment(document)).state.clone());
    Document { environments: vec![environment], delivery: None, network: None, secrets: Sources { state, ..document.secrets.clone() }, ..document.clone() }
}

fn urls(environment: &Environment, document: &Document) -> BTreeSet<String> {
    environment
        .addressed_routes(&document.apps)
        .0
        .into_iter()
        .map(|(_, route)| {
            let path = route.route.path.as_ref().map_or("/", AsRef::as_ref);
            format!("{}{path}", crate::values::public_url(environment, &route))
        })
        .collect()
}
