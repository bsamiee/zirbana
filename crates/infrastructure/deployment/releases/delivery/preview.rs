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
use zirbana::declaration::Lookup;
use zirbana::delivery::{Delivery, PreviewPolicy};
use zirbana::environment::Environment;
use zirbana::machine::upkeep::{Recovery, Upkeep};
use zirbana::machine::{Machine, Reach};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::provider::DnsZone;
use zirbana::provider::cloudflare::Tunnel;
use zirbana::reference::{Address, Id, Origin, ResourceOptions, Segment};
use zirbana::route::{Edge, Route, Visibility};
use zirbana::secrets::Sources;
use zirbana::values::View;
use zirbana_code_hosts::Commit;
use zirbana_code_hosts::github::GitHub;
use zirbana_placement::services::{Hosting, Instance, NativeNames};
use zirbana_provisioning::execution::{Execution, Unfinished};
use zirbana_provisioning::graph::{Action, Change, Graph};
use zirbana_state::{Scope, StateFailure};

use super::records::Journal;
use super::{Candidate, ReconcileError, ReleaseState, credential};
use crate::DeploymentError;
use crate::changes::execution::Executor;
use crate::continuity::branches::shares_storage;
use crate::definition::target::placement;
use crate::definition::values::public_url;
use crate::errors::Surrounding;
use crate::host::Host;
use crate::network::ingress::{Entrances, dns};
use crate::operator::{Claimed, Context, Operator};
use crate::plan::Original;
use crate::releases::Applied;
use crate::retirement::report::{Outcome, Settlement, Target};
use crate::retirement::{self, Selection};
use crate::services::external::ExternalRequest;
use crate::state::invocations::Ledger;
use crate::state::work::steps::StepKind;
use crate::state::work::{Infrastructure, Work};
use crate::state::{ClaimStore, Observation, Snapshot};
use crate::suppliers::Suppliers;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    pub source: Commit,
    pub pull: NonZero<u64>,
    pub expires: Timestamp,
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
    pub(super) production: Name,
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
#[strum_discriminants(name(Phase), vis(pub), derive(Serialize, Deserialize, JsonSchema, strum::Display), serde(rename_all = "lowercase"), strum(serialize_all = "lowercase"))]
enum Stage {
    Preparing,
    Ready { publication: Option<Uuid> },
    Removing,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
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

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Listed {
    pub environment: Name,
    pub previews: Vec<Summary>,
}

impl fmt::Display for Listed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.previews.as_slice() {
            [] => writeln!(out, "{} has no previews", self.environment),
            previews => previews.iter().try_for_each(|preview| write!(out, "{preview}")),
        }
    }
}

pub(super) struct Previews<'run> {
    pub operator: &'run Operator<'run>,
    recorded: zirbana_state::Snapshot<Name, Active>,
    index: zirbana_state::Partition,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INDEX]

pub(crate) fn index_environment(document: &Document) -> Option<&Environment> {
    let production = || document.delivery.as_ref().and_then(|Delivery::GitHub(delivery)| document.environments.find(&delivery.production));
    if document.secrets.state.is_none() { production().or_else(|| document.environments.first()) } else { None }
}

pub(crate) fn environments(previews: &zirbana_state::Snapshot<Name, Active>) -> BTreeMap<Name, Environment> {
    previews.iter().map(|(name, active)| (name.clone(), active.environment.clone())).collect()
}

async fn index(document: &Document, host: &Host) -> Result<zirbana_state::Partition, DeploymentError> { Ok(ClaimStore::declared(document, host, index_environment(document)).await?.preview_index()) }

impl Operator<'_> {
    pub async fn previews(&self) -> Result<Listed, DeploymentError> {
        let previews = Previews::read(self).await?.delivered(None).map(Active::summary).collect();
        Ok(Listed { environment: self.name().clone(), previews })
    }

    pub async fn remove_preview(&self, name: &Name) -> Result<Option<retirement::Applied>, DeploymentError> {
        let previews = Previews::read(self).await?;
        match previews.delivered(None).find(|active| active.name() == name) {
            Some(active) => previews.retire(active, None, None).await,
            None => Ok(None),
        }
    }

    pub(crate) async fn with_preview_ingress<T>(&self, work: impl AsyncFnOnce() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        if !self.environment.preview {
            return Box::pin(work()).await;
        }
        let index = index(self.document, self.host).await?;
        let holder = self.host.claimant(format_args!("preview ingress {}", self.environment.id));
        let claim = index.claim_until::<Name, Active>(Scope::write([Segment::Ingress]), &holder, self.run.interrupted()).await?;
        claim.during(async |_| work().await).await
    }
}

impl<'run> Previews<'run> {
    pub(super) async fn read(operator: &'run Operator<'run>) -> Result<Self, DeploymentError> {
        let reading = operator.run.bounded(async || {
            let index = index(operator.document, operator.host).await?;
            Ok(Self { operator, recorded: index.inspect().await?.state, index })
        });
        reading.await
    }

    pub(super) fn delivered(&self, repository: Option<NonZero<u64>>) -> impl Iterator<Item = &Active> {
        let (document, production) = (self.operator.document, self.operator.name());
        let inherits = document.delivery.as_ref().is_none_or(|Delivery::GitHub(delivery)| delivery.production.name() == production);
        self.recorded.iter().map(|(_, active)| active).filter(move |active| {
            repository.is_none_or(|repository| active.preview.source.repository == repository)
                && (active.production == *production || inherits && document.environments.find(&active.production).is_none())
        })
    }

    pub(super) async fn source(&self) -> Result<Option<Commit>, DeploymentError> { Ok(self.operator.state().await?.releases.applied().and_then(|applied| applied.source)) }

    pub(super) fn ready(&self, target: &Name, preview: Preview, publication: Uuid) -> Option<&Active> {
        self.recorded.get(target).filter(|active| active.preview == preview && active.stage == Stage::Ready { publication: Some(publication) })
    }

    pub(super) fn release(&self, target: &Name, preview: Preview, publication: Uuid) -> ReleaseState {
        let is_open = || self.recorded.get(target).is_some_and(|active| active.preview == preview && active.stage == Stage::Preparing);
        match self.ready(target, preview, publication) {
            Some(active) => ReleaseState::Serving(active.endpoint()),
            None if is_open() => ReleaseState::Open,
            None => ReleaseState::Absent,
        }
    }

    async fn keep_ready(&self, active: &Active) -> Result<(), DeploymentError> {
        match active.stage {
            Stage::Ready { publication: Some(publication) } => Journal::open(self.operator, &active.production).await?.keep_ready(publication, active.endpoint()).await,
            Stage::Preparing | Stage::Ready { publication: None } | Stage::Removing => Ok(()),
        }
    }

    // --- [RELEASES]

    pub(super) fn prior(&self, preview: Preview) -> impl Iterator<Item = &Active> { prior(&self.recorded, preview) }

    pub(super) fn original(&self, active: &Active<()>) -> Option<Original<'run>> {
        let PreviewPolicy { data, schedules, .. } = self.policy(&active.template)?;
        Some(Original { document: self.operator.document, environment: data.as_ref()?.name(), schedules: *schedules, expires: active.preview.expires })
    }

    pub(super) fn stage(self, trusted: Commit, template: &Name, preview: Preview) -> Result<Candidate<'run>, DeploymentError> {
        if let Some(removing) = self.delivered(Some(preview.source.repository)).find(|active| active.phase() == Phase::Removing && active.preview.pull == preview.pull) {
            return Err(ReconcileError::Removing(removing.name().clone()).into());
        }
        let name = self.name(template, preview)?;
        let current = self.recorded.get(&name);
        let environment = self.staged(template, name, current)?;
        let active = Active {
            id: (),
            template: template.clone(),
            preview,
            generation: self.prior(preview).map(|active| active.generation).max().unwrap_or_default().saturating_add(1),
            deployment: current.and_then(|active| active.deployment),
            stage: Stage::Preparing,
            urls: urls(self.operator.document, &environment),
            production: self.operator.name().clone(),
            environment: Environment { secrets: environment.secrets.clone(), hosted: environment.hosted.clone(), id: environment.id.clone(), .. },
        };
        Ok(Candidate::Preview { document: Box::new(project(self.operator.document, environment)), previews: self, trusted, active: Box::new(active) })
    }

    fn name(&self, template: &Name, preview: Preview) -> Result<Name, DeploymentError> {
        let production = self.operator.name();
        let origin = Sha256::new()
            .chain_update(preview.source.repository.get().to_be_bytes())
            .chain_update(self.operator.document.backend.as_ref())
            .chain_update([0])
            .chain_update(production.as_ref())
            .chain_update([0])
            .chain_update(template.as_ref())
            .finalize();
        let name = Name::try_new(format!("pr-{}-{:.12}", preview.pull, hex::encode(origin)))?;
        let is_same = |active: &Active| active.template == *template && active.belongs_to(preview);
        match self.recorded.get(&name) {
            Some(active) if is_same(active) && active.production == *production => Ok(name),
            Some(_) => Err(ReconcileError::Occupied(name).into()),
            None => Ok(self.delivered(None).filter(|active| is_same(active)).exactly_one().map_or(name, |active| active.name().clone())),
        }
    }

    pub(super) async fn host(
        &self,
        candidate: &Active<()>,
        publication: Option<(Uuid, NonZero<u64>)>,
        releasing: impl AsyncFnOnce() -> Result<Applied, DeploymentError>,
    ) -> Result<(Applied, Active), DeploymentError> {
        let (run, name, preview) = (self.operator.run, candidate.name(), candidate.preview);
        let holder = self.operator.host.claimant(format_args!("preview {name}"));
        let scope =
            Scope::write([format_args!("{name}"), format_args!("pull:{}/{}", preview.source.repository, preview.pull)]).reading(self.prior(preview).map(Active::name).filter(|other| *other != name));
        let claim = run.bounded(async || Ok::<_, DeploymentError>(self.index.claim::<Name, Active>(scope, &holder).await?)).await?;
        let applying = claim.during(async |claim| {
            let current = claim.found().get(name);
            (current == self.recorded.get(name) && prior(claim.found(), preview).eq(self.prior(preview))).ok_or(ReconcileError::Changed(preview.pull))?;
            if let Some(active) = current {
                self.keep_ready(active).await?;
            }
            let (publication, deployment) = publication.unzip();
            let id = current.map_or_else(|| claim.id(), |active| active.id);
            let preparing = Active { id, deployment: deployment.or(candidate.deployment), ..candidate.clone() };
            claim.set(name.clone(), Some(preparing.clone())).await?;
            let applied = releasing().await?;
            if !applied.outcome.is_complete() {
                return Ok((applied, preparing));
            }
            let ready = Active { stage: Stage::Ready { publication }, ..preparing };
            claim.set(name.clone(), Some(ready.clone())).await?;
            Ok((applied, ready))
        });
        Box::pin(applying).await
    }

    // --- [REMOVAL]

    pub(super) async fn retire(&self, retiring: &Active, delivery: Option<&super::Delivery<'_>>, replacement: Option<&Active>) -> Result<Option<retirement::Applied>, DeploymentError> {
        Box::pin(self.withdraw(retiring, delivery, replacement)).await.map_err(retiring.failing())
    }

    async fn withdraw(&self, retiring: &Active, delivery: Option<&super::Delivery<'_>>, replacement: Option<&Active>) -> Result<Option<retirement::Applied>, DeploymentError> {
        let (run, host, document) = (self.operator.run, self.operator.host, self.operator.document);
        let (name, holder) = (retiring.name(), host.claimant(format_args!("retire {}", retiring.address())));
        let scope = Scope::write([name]).reading(replacement.map(Active::name));
        let claim = run.bounded(async || Ok::<_, DeploymentError>(self.index.claim::<Name, Active>(scope, &holder).await?)).await?;
        let removing = claim.during(async |claim| {
            let previews = claim.found();
            let Some(active) = previews.get(name) else { return Ok(None) };
            let is_replaced = replacement.is_none_or(|ready| ready.supersedes(active) && previews.get(ready.name()) == Some(ready));
            (active == retiring && is_replaced).ok_or(ReconcileError::Changed(retiring.preview.pull))?;
            match active.phase() {
                Phase::Removing => claim.require_current().await?,
                Phase::Preparing | Phase::Ready => {
                    self.keep_ready(active).await?;
                    claim.set(name.clone(), Some(Active { stage: Stage::Removing, ..active.clone() })).await?;
                }
            }
            let store = ClaimStore::declared(document, host, Some(&retiring.environment)).await?.previews();
            let Observation { snapshot, readers, .. } = store.inspect(name).await?;
            let environment = (snapshot.is_some() || readers.is_some()).then(|| store.environment(name));
            let applied = match snapshot.and_then(|state| state.declared) {
                Some(declared) => {
                    let declared = Environment { preview: true, ..*declared };
                    (declared.id == retiring.environment.id).ok_or(ReconcileError::Changed(retiring.preview.pull))?;
                    let machines = declared.machines.iter().rev().map(|machine| ((&machine.capacity, &machine.origin, &machine.connection.jump), machine)).collect::<BTreeMap<_, _>>();
                    let reachable = Environment { machines: machines.into_values().cloned().collect(), preview: true, ..retiring.environment.clone() };
                    let document = Document { apps: Vec::new(), ..project(document, reachable) };
                    Box::pin(clear(&Context::new(run, host, &document).operator(name)?, &declared, claim)).await?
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
                        Err(error) => return resources.during(async |_| Err(error.into())).await,
                    }
                }
                self.deactivate(retiring, delivery).await?;
                Ok::<_, DeploymentError>(claim.set(name.clone(), None).await?)
            };
            Ok(Some(match finish.await {
                Ok(()) => applied,
                Err(error) => retirement::Applied { failures: vec![error], ..applied },
            }))
        });
        removing.await
    }

    async fn deactivate(&self, active: &Active, delivery: Option<&super::Delivery<'_>>) -> Result<(), DeploymentError> {
        if active.deployment.is_none() {
            return Ok(());
        }
        let journal = Journal::open(self.operator, &active.production).await?;
        match delivery {
            Some(delivery) => journal.retire(&delivery.github, active.name(), delivery.recorded.as_ref().map(|job| &job.run.url)).await,
            None => {
                let client = GitHub::client(credential().as_ref())?;
                let github = self.operator.run.bounded(async || Ok::<_, DeploymentError>(GitHub::by_id(client, active.preview.source.repository).await?)).await?;
                journal.retire(&github, active.name(), None).await
            }
        }
    }
}

fn prior(previews: &zirbana_state::Snapshot<Name, Active>, preview: Preview) -> impl Iterator<Item = &Active> {
    previews.iter().map(|(_, active)| active).filter(move |active| active.belongs_to(preview))
}

async fn clear(operator: &Operator<'_>, declared: &Environment, index: &zirbana_state::Claim<Name, Active>) -> Result<retirement::Applied, DeploymentError> {
    let (recorded, command) = (operator.with_environment(declared), format!("retire {}", operator.name()));
    let settling = recorded.claimed(Scope::everything(), &command, async |claimed| {
        index.require_current().await?;
        let releasing = claimed.claim.update(|held| {
            held.records.values_mut().for_each(|record| record.protect(false));
            Ok::<_, StateFailure>(())
        });
        releasing.await?;
        let state = &claimed.state();
        let suppliers = Suppliers { claimed: *claimed, state, ingress: None, .. };
        let open =
            state.records.iter().filter(|(address, _)| is_supplied(state, address)).filter_map(|(address, record)| Some((address, record.open().filter(|order| order.action != Action::Remove)?)));
        let ordered = open.map(|(address, order)| order.resumed(address.clone()));
        DeploymentError::all(performed(&suppliers, ordered.collect()).await?.into_values().filter_map(Result::err))?;
        let entrances = Entrances::new(claimed);
        let serves = |machine: &&Machine| state.entrance(&machine.id).is_some() || state.record(&StepKind::Proxy(machine.id.name()).into()).is_some();
        for machine in operator.environment.machines.iter().filter(serves) {
            let docker = claimed.claim.fenced(recorded.docker(machine, state).await?);
            operator.with_preview_ingress(async || entrances.close(&docker, &machine.id).await).await?;
        }
        Ok(())
    });
    settling.await?;
    let planned = operator.retirement(Selection::Workloads).await?;
    index.require_current().await?;
    let retirement::Applied { outcomes, failures } = Box::pin(planned.apply(operator)).await?;
    let emptying = recorded.claimed(Scope::everything(), &command, async |claimed| {
        index.require_current().await?;
        let state = &claimed.state();
        let suppliers = Suppliers { claimed: *claimed, state, ingress: None, .. };
        let is_reached = |machine: &&Machine| !outcomes.iter().any(|held| held.target == Target::Resource((&machine.id).into()) && matches!(held.settlement, Settlement::Unavailable(_)));
        let emptied = operator.run.bounded(async || {
            let emptying = stream::iter(operator.environment.machines.iter().filter(is_reached)).map(async |machine| {
                let emptied = empty(claimed, machine).await;
                emptied.unwrap_or_else(|error| vec![removed(Target::Resource((&machine.id).into()), Err(error))])
            });
            Ok::<_, DeploymentError>(emptying.buffer_unordered(operator.run.parallel.get()).collect::<Vec<_>>().await.concat())
        });
        let emptied = emptied.await?;
        let routed = dns::routed_resources(state, |_| true);
        let created = state.records.keys().filter(|address| is_supplied(state, address) && !state.is_adopted(address));
        let created = created.filter(|address| state.work(address).is_some() || state.lone_order(address).is_some());
        let (pending, ready): (Vec<_>, Vec<_>) = created.partition(|address| routed.contains(*address));
        let pending = pending.into_iter().map(|tunnel| Outcome { target: Target::Resource(tunnel.clone()), settlement: Settlement::Unavailable("waiting for DNS withdrawal".to_owned()) });
        let changes = ready.into_iter().map(|address| state.change(address.clone(), Action::Remove, Work::None));
        let closed = performed(&suppliers, changes.collect()).await?;
        let closed = closed.into_iter().map(|(address, result)| removed(Target::Resource(address), result));
        let outcomes = outcomes.into_iter().filter(|held| !matches!(held.target, Target::Volume { .. })).chain(emptied).chain(pending).chain(closed);
        Ok(retirement::Applied { outcomes: outcomes.collect(), failures })
    });
    emptying.await
}

fn is_supplied(state: &Snapshot, address: &Address) -> bool { matches!(StepKind::of(address), Some(StepKind::Tunnel(_))) || state.hosted_server(address).is_some() }

async fn performed(suppliers: &Suppliers<'_>, changes: Vec<Change<Infrastructure>>) -> Result<BTreeMap<Address, Result<(), DeploymentError>>, DeploymentError> {
    let mut results = changes.iter().map(|change| (change.address.clone(), Ok(()))).collect::<BTreeMap<_, _>>();
    let performing = Executor { claimed: suppliers.claimed.context(), .. }.execute(Graph::new(changes, [])?, async |step| Box::pin(suppliers.perform(step, None)).await);
    let Execution { unfinished, .. } = performing.await.uninterrupted()?;
    results.extend(unfinished.into_iter().map(|(address, unfinished)| match unfinished {
        Unfinished::Pending(failure) | Unfinished::Failed(failure) => (address, Err(failure)),
        Unfinished::Withheld(_) => (address, Err(DeploymentError::Unresolved("removal of what suppliers hold for the preview"))),
    }));
    Ok(results)
}

async fn empty(claimed: &Claimed<'_>, machine: &Machine) -> Result<Vec<Outcome>, DeploymentError> {
    let docker = claimed.claim.fenced(claimed.docker(machine, &claimed.state()).await?);
    let observed = docker.observe().await?;
    observed.volumes_complete.ok_or_else(|| DeploymentError::Unsupported { target: machine.id.name().clone(), reason: "Docker could not list every preview volume".to_owned() })?;
    let volumes = observed.volumes.into_iter().filter(|volume| docker.project.owns_volume(volume, None));
    let removing = stream::iter(volumes).map(async |volume| {
        let result = docker.remove_observed_volume(&volume).await;
        removed(Target::Volume { machine: machine.id.clone(), name: volume.name }, result)
    });
    Ok(removing.buffer_unordered(docker.concurrency.get()).collect().await)
}

fn removed(target: Target, result: Result<(), impl Error>) -> Outcome {
    Outcome { target, settlement: result.map_or_else(|error| Settlement::Unavailable(Report::new(error).to_string()), |()| Settlement::Removed) }
}

// --- [ENVIRONMENTS]

impl<'run> Previews<'run> {
    fn policy(&self, template: &Name) -> Option<&'run PreviewPolicy> {
        let Delivery::GitHub(delivery) = self.operator.document.delivery.as_ref().filter(|Delivery::GitHub(delivery)| delivery.production.name() == self.operator.name())?;
        delivery.preview.as_ref().filter(|policy| policy.environment.name() == template)
    }

    fn staged(&self, template: &Name, name: Name, previous: Option<&Active>) -> Result<Environment, DeploymentError> {
        let (document, original, policy) = (self.operator.document, self.operator.require::<Environment>(template)?, self.policy(template));
        let (view, placement) = (View { document, environment: Some(original) }, placement(document, original, &NativeNames::default())?);
        let is_self_contained = original.assets().next().is_none() && original.retire_machines.is_empty() && original.networks.is_empty() && original.backup.is_none();
        let entrances = |environment: &Environment| {
            let routes = View { document, environment: Some(environment) }.addressed_routes().0;
            let ingress = environment.public_ingress(routes.iter().map(|(_, route)| route));
            let entered = ingress.into_iter().flat_map(|ingress| ingress.machines().cloned()).collect::<BTreeSet<_>>();
            environment.machines.iter().filter(|machine| entered.contains(&machine.id)).cloned().collect::<Vec<_>>()
        };
        let is_same = |(held, other): (&Machine, &Machine)| match (held.reach(), other.reach()) {
            (Reach::Direct(held, _), Reach::Direct(other, _)) => held == other,
            _ => held.origin.id().is_some_and(|id| other.origin.id() == Some(id)),
        };
        let archives = policy.and_then(|policy| document.environments.find(policy.data.as_ref()?)?.backup.as_ref()?.branches.as_ref());
        let is_served = |instance: &Instance<Hosting<_>>| match &instance.hosting {
            Hosting::Provider { offering, .. } => archives.is_some_and(|archives| shares_storage(offering, archives)),
            Hosting::Machines { .. } | Hosting::Unserved(_) => true,
        };
        let shares_entrance = entrances(original).iter().cartesian_product(&entrances(self.operator.environment)).any(is_same);
        let requirements = [
            (template != self.operator.name(), "to differ from the environment that delivery promotes"),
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
        let shared = view.declarations().into_iter().find(|held| !matches!(held.address.root(), Segment::Machine(_) | Segment::Zone(_)) && *held.origin != Origin::Create);
        shared.map_or(Ok(()), |held| Err(ReconcileError::Shared(held.address)))?;
        let mut reconciled = ExternalRequest::declared(view).filter(|bound| bound.reconciled().is_some());
        reconciled.next().map_or(Ok(()), |bound| Err(ReconcileError::Shared(bound.address)))?;
        let machines = original
            .machines
            .iter()
            .filter(|machine| machine.is_permanent())
            .map(|machine| Machine { origin: machine.origin.observing(), options: ResourceOptions { .. }, upkeep: Upkeep { .. }, ..machine.clone() })
            .collect();
        let routes = original.routes.iter().map(|route| {
            let edge = route.edge.clone().map(|Edge::Tunnel(tunnel)| Edge::Tunnel(Tunnel { origin: Origin::Create, options: ResourceOptions { .. }, ..tunnel }));
            Route { zone: route.zone.as_ref().map(DnsZone::observing), edge, options: ResourceOptions { .. }, ..route.clone() }
        });
        let sources = view.secret_sources();
        let application = policy.and_then(|policy| policy.application_secrets.as_ref()).unwrap_or(sources.application);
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
            zone: original.zone.as_ref().map(DnsZone::observing),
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
        let mut hosts = document.views().flat_map(|view| view.addressed_routes().0);
        let occupied = hosts.find(|(_, route)| preview_routes.values().contains(&route.hostname));
        if let Some((_, route)) = occupied {
            return Err(DeploymentError::Unsupported { target: environment.id.name().clone(), reason: format!("{} already serves a declared environment", route.hostname) });
        }
        Ok(Environment { preview_routes, ..environment })
    }
}

fn project(document: &Document, environment: Environment) -> Document {
    let state = Some(View { document, environment: index_environment(document) }.secret_sources().state.clone());
    Document { environments: vec![environment], delivery: None, mesh: None, secrets: Sources { state, ..document.secrets.clone() }, ..document.clone() }
}

fn urls(document: &Document, environment: &Environment) -> BTreeSet<String> {
    let (routes, _) = View { document, environment: Some(environment) }.addressed_routes();
    let urls = routes.into_iter().filter_map(|(_, route)| Some(format!("{}{}", public_url(environment, &route).ok()?, route.route.path.as_ref().map_or("/", AsRef::as_ref))));
    urls.collect()
}
