use core::error::Error;
use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::{StreamExt, stream};
use itertools::Itertools;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;
use zirbana::delivery::{Delivery, PreviewPolicy};
use zirbana::environment::Environment;
use zirbana::machine::upkeep::{Recovery, Upkeep};
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Id, Origin, ResourceOptions, Segment};
use zirbana::route::{Edge, Route, Visibility};
use zirbana::secrets::Sources;
use zirbana::values::View;
use zirbana_code_hosts::Commit;
use zirbana_placement::services::{Hosting, Instance, NativeNames};
use zirbana_provisioning::execution::{Execution, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_state::{Scope, StateFailure};

use super::{ReconcileError, ReleaseState, records::Journal, with_claim};
use crate::DeploymentError;
use crate::changes::change;
use crate::changes::execution::Executor;
use crate::continuity::branches::shares_storage;
use crate::errors::{Surrounding, refused};
use crate::host::{Host, Run};
use crate::machines::connections::Connections;
use crate::network::ingress::{Entrances, dns};
use crate::operator::Operator;
use crate::plan::{Original, Proposal};
use crate::releases::Applied;
use crate::releases::steps::Steps;
use crate::retirement::report::{Outcome, Settlement, Target};
use crate::retirement::{self, Selection};
use crate::services::external::ExternalRequest;
use crate::state::invocations::Ledger;
use crate::state::work::{Infrastructure, Work};
use crate::state::{Claim, ClaimStore, Observation, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub source: Commit,
    pub pull: NonZero<u64>,
    pub expires: Timestamp,
}

impl Preview {
    pub(super) fn require_live(self, now: Timestamp) -> Result<(), ReconcileError> { (now < self.expires).ok_or(ReconcileError::Expired(self.expires)) }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Active<Identity = Uuid> {
    id: Identity,
    pub(super) template: Name,
    pub(super) preview: Preview,
    generation: u64,
    pub(super) deployment: Option<NonZero<u64>>,
    stage: Stage,
    urls: BTreeSet<String>,
    production: Name,
    environment: Environment,
}

impl<Identity> Active<Identity> {
    fn address(&self) -> Address { Segment::Environment(self.name().clone()).into() }

    pub(super) fn failing(&self) -> impl Fn(DeploymentError) -> DeploymentError + use<Identity> {
        let (name, address) = (self.name().clone(), self.address());
        move |error| error.within(Some(Surrounding::preview(&name))).at(address.clone())
    }

    pub(super) const fn name(&self) -> &Name { self.environment.id.name() }
}

impl Active {
    pub(super) fn phase(&self) -> Phase { (&self.stage).into() }

    pub(super) fn serves(&self, preview: Preview) -> bool { self.preview == preview && self.phase() == Phase::Ready }

    fn belongs_to(&self, preview: Preview) -> bool { self.preview.pull == preview.pull && self.preview.source.repository == preview.source.repository }

    pub(super) fn supersedes(&self, previous: &Self) -> bool {
        self.phase() == Phase::Ready && self.generation > previous.generation && self.name() != previous.name() && self.belongs_to(previous.preview)
    }

    pub(super) fn endpoint(&self) -> Option<Url> { self.urls.first().and_then(|url| url.parse().ok()) }

    pub(super) fn summary(&self) -> Summary {
        let Self { template, preview, urls, production, .. } = self;
        Summary {
            environment: self.name().clone(),
            production: production.clone(),
            template: template.clone(),
            pull: preview.pull,
            repository: preview.source.repository,
            revision: preview.source.id.to_string(),
            expires: preview.expires,
            phase: self.phase(),
            urls: urls.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, strum::EnumDiscriminants)]
#[serde(rename_all = "lowercase")]
#[strum_discriminants(name(Phase), vis(pub), derive(Serialize, JsonSchema, strum::Display), serde(rename_all = "lowercase"), strum(serialize_all = "lowercase"))]
enum Stage {
    Preparing,
    Ready { publication: Option<Uuid> },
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
    previews: zirbana_state::Snapshot<Name, Active>,
    storage: ClaimStore,
    index: zirbana_state::Partition,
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
        Some(active) => Box::pin(state.retire(run, document, host, active, None, None)).await.map_err(active.failing()),
        None => Ok(None),
    }
}

// --- [INDEX]

pub(crate) fn index_environment(document: &Document) -> Option<&Environment> {
    document
        .secrets
        .state
        .is_none()
        .then(|| document.delivery.as_ref().and_then(|Delivery::GitHub(delivery)| document.environment(delivery.production.name())).or_else(|| document.environments.first()))
        .flatten()
}

pub(crate) fn environments(previews: &zirbana_state::Snapshot<Name, Active>) -> BTreeMap<Name, Environment> {
    previews.iter().map(|(name, active)| (name.clone(), active.environment.clone())).collect()
}

async fn index(document: &Document, host: &Host) -> Result<zirbana_state::Partition, DeploymentError> { Ok(ClaimStore::declared(document, host, index_environment(document)).await?.preview_index()) }

pub(crate) async fn gateway<T>(operator: &Operator<'_>, stop: impl Future, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    let Some(preview) = operator.environment.filter(|environment| environment.preview) else { return Box::pin(work()).await };
    let index = index(operator.document, operator.host).await?;
    let holder = operator.host.claimant(format_args!("preview ingress {}", preview.id));
    let claim = index.claim_until::<Name, Active>(Scope::write([Segment::Ingress]), &holder, stop).await?;
    with_claim(claim, async |_| work().await).await
}

impl State {
    pub(super) async fn read(run: &Run, document: &Document, production: &Name, host: &Host) -> Result<Self, DeploymentError> {
        let environment = crate::definition::target::environment(document, production)?;
        run.bounded(async || {
            let storage = ClaimStore::declared(document, host, Some(environment)).await?;
            let index = index(document, host).await?;
            Ok(Self { previews: index.inspect().await?.state, storage, index, production: production.clone() })
        })
        .await
    }

    pub(super) fn delivered(&self, document: &Document, repository: Option<NonZero<u64>>) -> impl Iterator<Item = &Active> {
        let inherits = document.delivery.as_ref().is_none_or(|Delivery::GitHub(delivery)| delivery.production.name() == &self.production);
        self.previews.iter().map(|(_, active)| active).filter(move |active| {
            repository.is_none_or(|repository| active.preview.source.repository == repository)
                && (active.production == self.production || inherits && document.environment(&active.production).is_none())
        })
    }

    pub(super) async fn source(&self) -> Result<Option<Commit>, DeploymentError> { Ok(self.storage.read(&self.production).await?.releases.applied().and_then(|applied| applied.source)) }

    pub(super) fn ready(&self, target: &Name, preview: Preview, publication: Uuid) -> Option<&Active> {
        self.previews.get(target).filter(|active| active.preview == preview && active.stage == Stage::Ready { publication: Some(publication) })
    }

    pub(super) fn release(&self, target: &Name, preview: Preview, publication: Uuid) -> ReleaseState {
        let is_open = || self.previews.get(target).is_some_and(|active| active.preview == preview && active.stage == Stage::Preparing);
        match self.ready(target, preview, publication) {
            Some(active) => ReleaseState::Serving(active.endpoint()),
            None if is_open() => ReleaseState::Open,
            None => ReleaseState::Absent,
        }
    }

    async fn keep_ready(&self, run: &Run, host: &Host, active: &Active) -> Result<(), DeploymentError> {
        match active.stage {
            Stage::Ready { publication: Some(publication) } => Journal::stored(self.storage.clone(), &active.production, host).keep_ready(run, publication, active.endpoint()).await,
            Stage::Preparing | Stage::Ready { publication: None } | Stage::Removing => Ok(()),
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
        let is_same = |active: &Active| active.template == *template && active.belongs_to(preview);
        match self.previews.get(&name) {
            Some(active) if is_same(active) && active.production == self.production => Ok(name),
            Some(_) => Err(ReconcileError::Occupied(name).into()),
            None => Ok(self.delivered(document, None).filter(|active| is_same(active)).exactly_one().map_or(name, |active| active.name().clone())),
        }
    }

    pub(super) fn subject<'plan>(&'plan self, trusted: Commit, candidate: &'plan Active<()>) -> impl Serialize + 'plan {
        (trusted, candidate, prior(&self.previews, candidate.preview).collect::<Vec<_>>())
    }

    pub(super) fn original<'document>(&self, document: &'document Document, template: &Name, preview: Preview) -> Option<Original<'document>> {
        let PreviewPolicy { data, schedules, .. } = policy(document, &self.production, template)?;
        Some(Original { document, environment: data.as_ref()?.name(), schedules: *schedules, expires: preview.expires })
    }

    pub(super) fn stage(&self, document: &Document, template: &Name, preview: Preview) -> Result<(Document, Active<()>), DeploymentError> {
        if let Some(removing) = self.delivered(document, Some(preview.source.repository)).find(|active| active.phase() == Phase::Removing && active.preview.pull == preview.pull) {
            return Err(ReconcileError::Removing(removing.name().clone()).into());
        }
        let name = self.name(document, template, preview)?;
        let current = self.previews.get(&name);
        let staged = staged(document, &self.production, template, name, current)?;
        let candidate = Active {
            id: (),
            template: template.clone(),
            preview,
            generation: prior(&self.previews, preview).map(|active| active.generation).max().unwrap_or_default().saturating_add(1),
            deployment: current.and_then(|active| active.deployment),
            stage: Stage::Preparing,
            urls: urls(&staged, document),
            production: self.production.clone(),
            environment: Environment { secrets: staged.secrets.clone(), hosted: staged.hosted.clone(), id: staged.id.clone(), .. },
        };
        Ok((project(document, staged), candidate))
    }

    pub(super) async fn apply(
        &self,
        run: &Run,
        delivery: &super::Delivery<'_>,
        trusted: Commit,
        candidate: Active<()>,
        proposal: Proposal<'_>,
        publication: Option<(Uuid, NonZero<u64>)>,
    ) -> Result<(Applied, Active), DeploymentError> {
        let (name, preview) = (candidate.name().clone(), candidate.preview);
        let holder = delivery.host.claimant(format_args!("preview {name}"));
        let scope = Scope::write([format_args!("{name}"), format_args!("pull:{}/{}", preview.source.repository, preview.pull)])
            .reading(prior(&self.previews, preview).map(Active::name).filter(|other| **other != name));
        let claim = run.bounded(async || Ok::<_, DeploymentError>(self.index.claim::<Name, Active>(scope, &holder).await?)).await?;
        let applying = with_claim(claim, async |claim| {
            let current = claim.found().get(&name);
            (current == self.previews.get(&name) && prior(claim.found(), preview).eq(prior(&self.previews, preview))).ok_or(ReconcileError::Changed(preview.pull))?;
            if let Some(active) = current {
                self.keep_ready(run, delivery.host, active).await?;
            }
            delivery.current(run, trusted, preview).await?;
            let (stamp, deployment) = publication.unzip();
            let id = current.map_or_else(|| claim.id(), |active| active.id);
            let preparing = Active { id, deployment: deployment.or(candidate.deployment), ..candidate };
            claim.set(name.clone(), Some(preparing.clone())).await?;
            preview.require_live(Timestamp::now())?;
            let release = super::delivered(preview.source, &proposal, stamp);
            let applied = Box::pin(proposal.apply_resolved(run, Some(release))).await?;
            if !applied.outcome.is_complete() {
                return Ok((applied, preparing));
            }
            let ready = Active { stage: Stage::Ready { publication: stamp }, ..preparing };
            claim.set(name.clone(), Some(ready.clone())).await?;
            Ok((applied, ready))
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
        let name = retiring.name();
        let holder = host.claimant(format_args!("retire {}", retiring.address()));
        let scope = Scope::write([name]).reading(replacement.map(Active::name));
        let claim = run.bounded(async || Ok::<_, DeploymentError>(self.index.claim::<Name, Active>(scope, &holder).await?)).await?;
        let removing = with_claim(claim, async |claim| {
            let previews = claim.found();
            let Some(active) = previews.get(name) else { return Ok(None) };
            let is_replaced = replacement.is_none_or(|ready| ready.supersedes(active) && previews.get(ready.name()) == Some(ready));
            (active == retiring && is_replaced).ok_or(ReconcileError::Changed(retiring.preview.pull))?;
            match active.phase() {
                Phase::Removing => claim.require_current().await?,
                Phase::Preparing | Phase::Ready => {
                    self.keep_ready(run, host, active).await?;
                    claim.set(name.clone(), Some(Active { stage: Stage::Removing, ..active.clone() })).await?;
                }
            }
            let store = ClaimStore::declared(document, host, Some(&retiring.environment)).await?.previews();
            let Observation { snapshot, readers, .. } = store.inspect(name).await?;
            let environment = (snapshot.is_some() || readers.is_some()).then(|| store.environment(name));
            let applied = match snapshot.and_then(|state| state.declared) {
                Some(declared) => {
                    (declared.id == retiring.environment.id).ok_or(ReconcileError::Changed(retiring.preview.pull))?;
                    let machines = declared.machines.iter().rev().map(|machine| ((&machine.capacity, &machine.origin, &machine.connection.jump), machine)).collect::<BTreeMap<_, _>>();
                    let reachable = Environment { machines: machines.into_values().cloned().collect(), preview: true, ..retiring.environment.clone() };
                    let document = Document { apps: Vec::new(), ..project(document, reachable) };
                    Box::pin(clear(run, &document, host, &declared, claim)).await?
                }
                None => retirement::Applied { outcomes: Vec::new(), failures: Vec::new() },
            };
            if applied.is_partial() {
                return Ok(Some(applied));
            }
            let finish = async {
                if let Some(environment) = environment {
                    let resources = environment.claim::<Address, Snapshot>(Scope::everything(), &holder).await?;
                    let resetting = async {
                        claim.require_current().await?;
                        Ledger::of(&environment).reset(&holder).await
                    };
                    match resetting.await {
                        Ok(()) => resources.reset().await?,
                        Err(error) => return DeploymentError::cleaned(Err(error.into()), resources.release().await.map_err(Into::into)),
                    }
                }
                let journal = Journal::stored(self.storage.clone(), &retiring.production, host);
                retiring.deactivate(run, delivery, &journal).await?;
                Ok::<_, DeploymentError>(claim.set(name.clone(), None).await?)
            };
            Ok(Some(match finish.await {
                Ok(()) => applied,
                Err(error) => retirement::Applied { failures: vec![error], ..applied },
            }))
        });
        removing.await
    }
}

fn prior(previews: &zirbana_state::Snapshot<Name, Active>, preview: Preview) -> impl Iterator<Item = &Active> {
    previews.iter().map(|(_, active)| active).filter(move |active| active.belongs_to(preview))
}

// --- [REMOVAL]

async fn clear(run: &Run, document: &Document, host: &Host, declared: &Environment, index: &zirbana_state::Claim<Name, Active>) -> Result<retirement::Applied, DeploymentError> {
    let target = declared.id.name();
    let named = crate::definition::target::environment(document, target)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let connections = &operator.connections(declared);
    let (whole, command) = (Scope::everything(), format!("retire {target}"));
    let settling = operator.claimed(run, whole.clone(), &command, async |claim| {
        index.require_current().await?;
        let releasing = claim.update(|held| {
            held.records.values_mut().for_each(|record| record.protect(false));
            Ok::<_, StateFailure>(())
        });
        releasing.await?;
        let state = &claim.state();
        let steps = Steps { run, connections, claim, state, ingress: None, .. };
        let open =
            state.records.iter().filter(|(address, _)| is_supplied(state, address)).filter_map(|(address, record)| Some((address, record.open().filter(|order| order.action != Action::Remove)?)));
        let ordered = open.map(|(address, order)| order.resumed(address.clone()));
        DeploymentError::all(performed(run, &steps, ordered.collect()).await?.into_values().filter_map(Result::err))?;
        let entrances = Entrances::new(connections, claim);
        let serves = |machine: &&Machine| state.entrance(&machine.id).is_some() || state.record(&Address::from(&machine.id).child(Segment::Ingress)).is_some();
        for machine in named.machines.iter().filter(serves) {
            let docker = claim.fenced(connections.docker(machine, state).await?);
            gateway(&operator, run.interrupted(), async || entrances.close(&docker, &machine.id).await).await?;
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
        let steps = Steps { run, connections, claim, state, ingress: None, .. };
        let is_reached = |machine: &&Machine| !outcomes.iter().any(|held| held.target == Target::Resource((&machine.id).into()) && matches!(held.settlement, Settlement::Unavailable(_)));
        let emptied = run.bounded(async || {
            let emptying = stream::iter(named.machines.iter().filter(is_reached)).map(async |machine| {
                let emptied = empty(connections, machine, claim, run.parallel).await;
                emptied.unwrap_or_else(|error| vec![removed(Target::Resource((&machine.id).into()), Err(error))])
            });
            Ok::<_, DeploymentError>(emptying.buffer_unordered(run.parallel.get()).collect::<Vec<_>>().await.concat())
        });
        let emptied = emptied.await?;
        let routed = dns::routed_resources(state, |_| true);
        let created = state.records.keys().filter(|address| is_supplied(state, address) && !state.is_adopted(address));
        let created = created.filter(|address| state.work(address).is_some() || state.lone_order(address).is_some());
        let (pending, ready): (Vec<_>, Vec<_>) = created.partition(|address| routed.contains(*address));
        let pending = pending.into_iter().map(|tunnel| Outcome { target: Target::Resource(tunnel.clone()), settlement: Settlement::Unavailable("waiting for DNS withdrawal".to_owned()) });
        let changes = ready.into_iter().map(|address| change(state, address.clone(), Action::Remove, Work::None));
        let closed = performed(run, &steps, changes.collect()).await?;
        let closed = closed.into_iter().map(|(address, result)| removed(Target::Resource(address), result));
        let outcomes = outcomes.into_iter().filter(|held| !matches!(held.target, Target::Volume { .. })).chain(emptied).chain(pending).chain(closed);
        Ok(retirement::Applied { outcomes: outcomes.collect(), failures })
    });
    emptying.await
}

fn is_supplied(state: &Snapshot, address: &Address) -> bool { matches!(address.segments(), [Segment::Zone(_), Segment::Tunnel]) || state.hosted_server(address).is_some() }

async fn performed(run: &Run, steps: &Steps<'_>, changes: Vec<Change<Infrastructure>>) -> Result<BTreeMap<Address, Result<(), DeploymentError>>, DeploymentError> {
    let mut results = changes.iter().map(|change| (change.address.clone(), Ok(()))).collect::<BTreeMap<_, _>>();
    let performing = Executor { run, claim: steps.claim, .. }.execute(Graph::new(changes, [])?, async |step| {
        let address = &step.change.address;
        Box::pin(steps.perform(step, None, None)).await?.ok_or_else(|| refused(address, "names nothing a supplier holds"))
    });
    let Execution { unfinished, .. } = performing.await.uninterrupted()?;
    results.extend(unfinished.into_iter().map(|(address, unfinished)| match unfinished {
        Unfinished::Pending(failure) | Unfinished::Failed(failure) => (address, Err(failure)),
        Unfinished::Withheld(_) => (address, Err(DeploymentError::Unresolved("removal of what suppliers hold for the preview"))),
    }));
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

fn policy<'document>(document: &'document Document, production: &Name, template: &Name) -> Option<&'document PreviewPolicy> {
    let Delivery::GitHub(delivery) = document.delivery.as_ref().filter(|Delivery::GitHub(delivery)| delivery.production.name() == production)?;
    delivery.preview.as_ref().filter(|policy| policy.environment.name() == template)
}

fn staged(document: &Document, production: &Name, template: &Name, name: Name, previous: Option<&Active>) -> Result<Environment, DeploymentError> {
    let original = crate::definition::target::environment(document, template)?;
    let placement = crate::definition::target::placement(document, original, &NativeNames::default())?;
    let is_self_contained = original.assets().next().is_none() && original.retire_machines.is_empty() && original.networks.is_empty() && original.backup.is_none();
    let promoted = crate::definition::target::environment(document, production)?;
    let entrances = |environment: &Environment| {
        let routes = environment.addressed_routes(&document.apps).0;
        let ingress = environment.public_ingress(routes.iter().map(|(_, route)| route));
        let entered = ingress.into_iter().flat_map(|ingress| ingress.machines().cloned()).collect::<BTreeSet<_>>();
        environment.machines.iter().filter(|machine| entered.contains(&machine.id)).cloned().collect::<Vec<_>>()
    };
    let is_same = |(held, other): (&Machine, &Machine)| match (held.reach(), other.reach()) {
        (Reach::Direct(held, _), Reach::Direct(other, _)) => held == other,
        _ => held.origin.id().is_some_and(|id| other.origin.id() == Some(id)),
    };
    let archives = policy(document, production, template).and_then(|policy| document.environment(policy.data.as_ref()?.name())?.backup.as_ref()?.branches.as_ref());
    let is_served = |instance: &Instance<Hosting<_>>| match &instance.hosting {
        Hosting::Provider { offering, .. } => archives.is_some_and(|archives| shares_storage(offering, archives)),
        Hosting::Machines { .. } | Hosting::Unserved(_) => true,
    };
    let shares_entrance = entrances(original).iter().cartesian_product(&entrances(promoted)).any(is_same);
    let requirements = [
        (template != production, "to differ from the environment that delivery promotes"),
        (original.machines.iter().all(|machine| matches!(machine.reach(), Reach::Direct(..) | Reach::Found(_))), "machines that exist and answer over SSH"),
        (is_self_contained, "no disks, snapshots, addresses, images, networks, backups or machines to retire"),
        (placement.routes.is_empty() || original.ingress.is_some(), "an ingress to serve its routes"),
        (!shares_entrance, "an entrance on another machine than production, as both need ports 80 and 443 there, or routes behind a tunnel"),
        (placement.routes.iter().all(|route| route.route.visibility == Visibility::Public), "public routes reachable without the template's private network"),
        (placement.resources.daemons.is_empty(), "containers in place of daemons"),
        (placement.resources.instances.iter().all(is_served), "services that run on its own machines, or PostgreSQL at Neon where the `backup` of its `data` keeps `branches` in the same region"),
    ];
    let lacking = requirements.into_iter().find(|(is_met, _)| !is_met);
    lacking.map_or(Ok(()), |(_, requirement)| Err(ReconcileError::Template { template: template.clone(), requirement }))?;
    let shared = document.declarations(Some(original)).into_iter().find(|held| !matches!(held.address.root(), Segment::Machine(_) | Segment::Zone(_)) && *held.origin != Origin::Create);
    shared.map_or(Ok(()), |held| Err(ReconcileError::Shared(held.address)))?;
    let mut reconciled = ExternalRequest::declared(View { document, environment: Some(original) }).filter(|bound| bound.reconciled().is_some());
    reconciled.next().map_or(Ok(()), |bound| Err(ReconcileError::Shared(bound.address)))?;
    let machines = original
        .machines
        .iter()
        .filter(|machine| machine.is_permanent())
        .map(|machine| Machine { origin: machine.origin.observing(), options: ResourceOptions { .. }, upkeep: Upkeep { .. }, ..machine.clone() })
        .collect();
    let routes = original.routes.iter().map(|route| {
        let edge = route.edge.clone().map(|Edge::Tunnel(tunnel)| Edge::Tunnel(zirbana::provider::cloudflare::Tunnel { origin: Origin::Create, options: ResourceOptions { .. }, ..tunnel }));
        Route { zone: route.zone.as_ref().map(zirbana::provider::DnsZone::observing), edge, options: ResourceOptions { .. }, ..route.clone() }
    });
    let sources = document.secret_sources(Some(original));
    let application = policy(document, production, template).and_then(|policy| policy.application_secrets.as_ref()).unwrap_or(sources.application);
    let state = previous.and_then(|active| active.environment.secrets.state.as_ref()).unwrap_or(sources.state);
    let environment = Environment {
        id: Id::try_from(name.clone())?,
        label: Some(name),
        preview: true,
        secrets: Sources { application: Some(application.clone()), suppliers: Some(sources.suppliers.clone()), state: Some(state.clone()), .. },
        maintenance: None,
        recovery: Recovery::Manual,
        operators: Vec::new(),
        collection: None,
        monitoring: None,
        alerts: Vec::new(),
        receivers: Vec::new(),
        objectives: Vec::new(),
        zone: original.zone.as_ref().map(zirbana::provider::DnsZone::observing),
        routes: routes.collect(),
        machines,
        machine_pools: Vec::new(),
        ..original.clone()
    };
    let preview_routes = placement
        .routes
        .iter()
        .filter_map(|route| {
            let preview = environment.hostname(&route.route).transpose()?;
            Some(preview.map(|preview| (route.hostname.clone(), preview)))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    let mut hosts = document.environments.iter().flat_map(|named| named.addressed_routes(&document.apps).0);
    let occupied = hosts.find(|(_, route)| preview_routes.values().contains(&route.hostname));
    if let Some((_, route)) = occupied {
        return Err(DeploymentError::Unsupported { target: environment.id.name().clone(), reason: format!("{} already serves a declared environment", route.hostname) });
    }
    Ok(Environment { preview_routes, ..environment })
}

fn project(document: &Document, environment: Environment) -> Document {
    let state = Some(document.secret_sources(index_environment(document)).state.clone());
    Document { environments: vec![environment], delivery: None, mesh: None, secrets: Sources { state, ..document.secrets.clone() }, ..document.clone() }
}

fn urls(environment: &Environment, document: &Document) -> BTreeSet<String> {
    environment
        .addressed_routes(&document.apps)
        .0
        .into_iter()
        .filter_map(|(_, route)| {
            let path = route.route.path.as_ref().map_or("/", AsRef::as_ref);
            crate::definition::values::public_url(environment, &route).ok().map(|url| format!("{url}{path}"))
        })
        .collect()
}
