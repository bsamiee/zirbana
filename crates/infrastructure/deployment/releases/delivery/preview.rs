use core::fmt;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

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
use zirbana_placement::services::{Hosting, Instance};
use zirbana_provisioning::graph::{Action, Graph};
use zirbana_state::Scope;

use super::records::Journal;
use super::{Candidate, ReleaseState, Staged, Superseded, credential};
use crate::changes::execution::Executor;
use crate::continuity::branches::shares_storage;
use crate::errors::refused;
use crate::network::ingress::Entrances;
use crate::operator::{Context, Operator};
use crate::plan::Original;
use crate::releases::Applied;
use crate::retirement;
use crate::services::external::ExternalRequest;
use crate::state::invocations::Ledger;
use crate::state::work::steps::StepKind;
use crate::state::{ClaimStore, Observation, Snapshot};
use crate::suppliers::Suppliers;
use crate::{DeploymentError, FailureClass, RemovalSelection};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Preview {
    pub source: Commit,
    pub pull: NonZero<u64>,
    #[schemars(with = "String")]
    pub expires: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, derive_more::Deref)]
pub(crate) struct Active {
    id: Uuid,
    #[deref]
    pub(super) summary: Summary,
    generation: u64,
    pub(super) deployment: Option<NonZero<u64>>,
    release: Option<Uuid>,
    environment: Environment,
}

impl Active {
    fn address(&self) -> Address { Segment::Environment(self.name().clone()).into() }

    pub(super) fn failing(&self) -> impl Fn(DeploymentError) -> DeploymentError + use<> {
        let (name, address) = (self.name().clone(), self.address());
        move |error| error.within(Some(&name)).of_preview(Some(&name)).at(address.clone())
    }

    pub(super) const fn name(&self) -> &Name { self.environment.id.name() }

    fn entering(self, phase: Phase) -> Self { Self { summary: Summary { phase, ..self.summary }, ..self } }

    pub(super) fn serves(&self, preview: Preview) -> bool { self.preview == preview && self.phase == Phase::Ready }

    fn belongs_to(&self, preview: Preview) -> bool { self.preview.pull == preview.pull && self.preview.source.repository == preview.source.repository }

    pub(super) fn supersedes(&self, previous: &Self) -> bool {
        self.phase == Phase::Ready && self.generation > previous.generation && self.name() != previous.name() && self.belongs_to(previous.preview)
    }

    pub(super) fn endpoint(&self) -> Option<Url> { self.urls.first().and_then(|url| url.parse().ok()) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::Display)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Phase {
    Preparing,
    Ready,
    Removing,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Summary {
    pub environment: Name,
    pub production: Name,
    pub template: Name,
    #[serde(flatten)]
    pub preview: Preview,
    pub phase: Phase,
    pub urls: BTreeSet<String>,
}

impl fmt::Display for Summary {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, preview: Preview { source, pull, expires }, phase, .. } = self;
        writeln!(out, "{environment} {phase} for pull request #{pull} at {}, expires {expires}", source.id)?;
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

pub(crate) fn index_environment(document: &Document) -> &Environment {
    let production = || document.delivery.as_ref().and_then(|Delivery::GitHub(delivery)| document.environments.find(&delivery.production));
    let own = document.secrets.state.is_none().then(|| production().or_else(|| document.environments.first()));
    own.flatten().unwrap_or(&document.local.environment)
}

pub(crate) fn environments(previews: &zirbana_state::Snapshot<Name, Active>) -> BTreeMap<Name, Environment> {
    previews.iter().map(|(name, active)| (name.clone(), active.environment.clone())).collect()
}

async fn index(context: &Context<'_>) -> Result<zirbana_state::Partition, DeploymentError> {
    let view = View::new(context.document, index_environment(context.document));
    Ok(ClaimStore::declared(&view, context.run, context.host).await?.preview_index())
}

impl Operator<'_> {
    pub async fn previews(&self) -> Result<Listed, DeploymentError> {
        let previews = Previews::read(self).await?.delivered(None).map(|active| active.summary.clone()).collect();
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
        let index = index(self).await?;
        let holder = self.host.claimant(format_args!("preview ingress {}", self.environment.id));
        index.claim::<Name, Active>(Scope::write([Segment::Ingress]), &holder).until(self.run.interrupted()).during(async |_| work().await).await
    }
}

impl<'run> Previews<'run> {
    pub(super) async fn read(operator: &'run Operator<'run>) -> Result<Self, DeploymentError> {
        let reading = operator.run.bounded(async || {
            let index = index(operator).await?;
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

    pub(super) fn ready(&self, target: &Name, preview: Preview, release: Uuid) -> Option<&Active> {
        self.recorded.get(target).filter(|active| active.serves(preview) && active.release == Some(release))
    }

    pub(super) fn release(&self, target: &Name, preview: Preview, release: Uuid) -> ReleaseState {
        let is_open = || self.recorded.get(target).is_some_and(|active| active.preview == preview && active.phase == Phase::Preparing);
        match self.ready(target, preview, release) {
            Some(active) => ReleaseState::Serving(active.endpoint()),
            None if is_open() => ReleaseState::Open,
            None => ReleaseState::Absent,
        }
    }

    async fn keep_ready(&self, active: &Active) -> Result<(), DeploymentError> {
        match active.release.filter(|_| active.phase == Phase::Ready) {
            Some(release) => Journal::open(self.operator, &active.production).await?.keep_ready(release, active.endpoint()).await,
            None => Ok(()),
        }
    }

    // --- [RELEASES]

    pub(super) fn original(&self, active: &Active) -> Option<Original<'run>> {
        let PreviewPolicy { data, schedules, .. } = self.policy(&active.template)?;
        Some(Original { document: self.operator.document, environment: data.as_ref()?.name(), schedules: *schedules, expires: active.preview.expires })
    }

    pub(super) fn stage(self, trusted: Commit, template: &Name, preview: Preview) -> Result<Candidate<'run>, DeploymentError> {
        if let Some(removing) = self.delivered(Some(preview.source.repository)).find(|active| active.phase == Phase::Removing && active.preview.pull == preview.pull) {
            let reason = format!("preview {} is being removed. Run delivery drift to finish removal before planning again", removing.name());
            return Err(DeploymentError::reported(FailureClass::Retry, reason));
        }
        let name = self.name(template, preview)?;
        let current = self.recorded.get(&name);
        let environment = self.staged(template, name, current)?;
        let active = Active {
            id: current.map_or_else(Uuid::new_v4, |active| active.id),
            summary: Summary {
                environment: environment.id.name().clone(),
                production: self.operator.name().clone(),
                template: template.clone(),
                preview,
                phase: Phase::Preparing,
                urls: urls(self.operator.document, &environment),
            },
            generation: prior(&self.recorded, preview).map(|active| active.generation).max().unwrap_or_default().saturating_add(1),
            deployment: current.and_then(|active| active.deployment),
            release: None,
            environment: Environment { secrets: environment.secrets.clone(), hosted: environment.hosted.clone(), id: environment.id.clone(), .. },
        };
        let document = project(self.operator.document, environment);
        let staged = Staged { previews: self, trusted, document, active };
        Ok(Candidate { operator: staged.previews.operator, source: preview.source, staged: Some(staged) })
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
            Some(_) => Err(DeploymentError::refused(name, "this preview name is already assigned to another preview")),
            None => Ok(self.delivered(None).filter(|active| is_same(active)).exactly_one().map_or(name, |active| active.name().clone())),
        }
    }

    pub(super) async fn host(
        &self,
        candidate: &Active,
        deployment: Option<NonZero<u64>>,
        releasing: impl AsyncFnOnce() -> Result<Applied, DeploymentError>,
    ) -> Result<(Applied, Active), DeploymentError> {
        let (run, name, preview) = (self.operator.run, candidate.name(), candidate.preview);
        let holder = self.operator.host.claimant(format_args!("preview {name}"));
        let scope = Scope::write([format_args!("{name}"), format_args!("pull:{}/{}", preview.source.repository, preview.pull)])
            .reading(prior(&self.recorded, preview).map(Active::name).filter(|other| *other != name));
        let claim = run.bounded(async || Ok::<_, DeploymentError>(self.index.claim::<Name, Active>(scope, &holder).await?)).await?;
        let applying = claim.during(async |claim| {
            let current = claim.found().get(name);
            (current == self.recorded.get(name) && prior(claim.found(), preview).eq(prior(&self.recorded, preview))).ok_or(Superseded::Preview(preview.pull))?;
            if let Some(active) = current {
                self.keep_ready(active).await?;
            }
            let preparing = Active { deployment: deployment.or(candidate.deployment), ..candidate.clone() };
            claim.set(name.clone(), Some(preparing.clone())).await?;
            let applied = releasing().await?;
            if !applied.outcome.is_complete() {
                return Ok((applied, preparing));
            }
            let ready = Active { release: applied.outcome.release.as_ref().map(|release| release.revision.id), ..preparing.entering(Phase::Ready) };
            claim.set(name.clone(), Some(ready.clone())).await?;
            Ok((applied, ready))
        });
        Box::pin(applying).await
    }

    // --- [REMOVAL]

    pub(super) async fn retire(&self, retiring: &Active, delivery: Option<&super::Delivery<'_>>, replacement: Option<&Active>) -> Result<Option<retirement::Applied>, DeploymentError> {
        let (run, host, document) = (self.operator.run, self.operator.host, self.operator.document);
        let (name, holder) = (retiring.name(), host.claimant(format_args!("retire {}", retiring.address())));
        let scope = Scope::write([name]).reading(replacement.map(Active::name));
        let claim = run.bounded(async || Ok::<_, DeploymentError>(self.index.claim::<Name, Active>(scope, &holder).await?)).await.map_err(retiring.failing())?;
        let removing = claim.during(async |claim| {
            let previews = claim.found();
            let Some(active) = previews.get(name) else { return Ok::<_, DeploymentError>(None) };
            let is_replaced = replacement.is_none_or(|ready| ready.supersedes(active) && previews.get(ready.name()) == Some(ready));
            (active == retiring && is_replaced).ok_or(Superseded::Preview(retiring.preview.pull))?;
            match active.phase {
                Phase::Removing => claim.require_current().await?,
                Phase::Preparing | Phase::Ready => {
                    self.keep_ready(active).await?;
                    claim.set(name.clone(), Some(active.clone().entering(Phase::Removing))).await?;
                }
            }
            let store = ClaimStore::declared(&View::new(document, &retiring.environment), run, host).await?.previews();
            let Observation { snapshot, readers, .. } = store.inspect(name).await?;
            let environment = (snapshot.is_some() || readers.is_some()).then(|| store.environment(name));
            let applied = match snapshot.and_then(|state| state.declared) {
                Some(declared) => {
                    let declared = Environment { preview: true, ..*declared };
                    (declared.id == retiring.environment.id).ok_or(Superseded::Preview(retiring.preview.pull))?;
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
        Box::pin(removing).await.map_err(retiring.failing())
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
    let recorded = operator.with_environment(declared);
    let settling = recorded.claimed(Scope::everything(), format!("retire {}", operator.name()), async |claimed| {
        index.require_current().await?;
        let state = &claimed.state();
        let suppliers = Suppliers { claimed: *claimed, state, .. };
        let is_supplied = |address: &Address| matches!(StepKind::of(address), Some(StepKind::Tunnel(_))) || state.hosted_server(address).is_some();
        let open = state.records.iter().filter(|(address, _)| is_supplied(address)).filter_map(|(address, record)| Some((address, record.open().filter(|order| order.action != Action::Remove)?)));
        let ordered = Graph::new(open.map(|(address, order)| order.resumed(address.clone())), [])?;
        Executor { claimed: claimed.context(), .. }.execute(ordered, async |step| Box::pin(suppliers.perform(step, None)).await).await.completed()?;
        let entrances = Entrances::new(claimed);
        let serves = |machine: &&Machine| state.entrance(&machine.id).is_some() || state.record(&StepKind::Proxy(machine.id.name()).into()).is_some();
        for machine in operator.environment.machines.iter().filter(serves) {
            let docker = claimed.claim.fenced(recorded.docker(machine, state).await?);
            entrances.close(&docker, &machine.id).await?;
        }
        Ok(())
    });
    settling.await?;
    let planned = operator.retirement(RemovalSelection::Workloads).await?;
    index.require_current().await?;
    Box::pin(planned.apply(operator)).await
}

// --- [ENVIRONMENTS]

impl<'run> Previews<'run> {
    fn policy(&self, template: &Name) -> Option<&'run PreviewPolicy> {
        let Delivery::GitHub(delivery) = self.operator.document.delivery.as_ref().filter(|Delivery::GitHub(delivery)| delivery.production.name() == self.operator.name())?;
        delivery.preview.as_ref().filter(|policy| policy.environment.name() == template)
    }

    fn staged(&self, template: &Name, name: Name, previous: Option<&Active>) -> Result<Environment, DeploymentError> {
        let (document, original, policy) = (self.operator.document, self.operator.require::<Environment>(template)?, self.policy(template));
        let view = View::new(document, original);
        let placement = Snapshot::default().intent(&view)?;
        let is_self_contained = original.assets().next().is_none() && original.retire_machines.is_empty() && original.networks.is_empty() && original.backup.is_none();
        let entrances = |environment: &Environment| {
            let view = View::new(document, environment);
            let entered = view.public_ingress().into_iter().flat_map(|ingress| ingress.machines().cloned()).collect::<BTreeSet<_>>();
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
        lacking.map_or(Ok(()), |(_, requirement)| Err(DeploymentError::refused(template, format!("this preview template needs {requirement}"))))?;
        let shared = view.declarations().into_iter().find(|held| !matches!(held.address.root(), Segment::Machine(_) | Segment::Zone(_)) && *held.origin != Origin::Create);
        let reconciled = || ExternalRequest::declared(&view).find(|bound| bound.reconciled().is_some()).map(|bound| bound.address);
        let shared = shared.map(|held| held.address).or_else(reconciled);
        shared.map_or(Ok(()), |shared| Err(refused(&shared, "is shared by the previews of this template. Declare resources that each preview can create and remove")))?;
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
            id: Id::parse_name(name.as_ref())?,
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
        let occupied = document.views().find_map(|view| view.routes().map(|routed| &routed.hostname).find(|hostname| preview_routes.values().contains(hostname)).cloned());
        if let Some(hostname) = occupied {
            return Err(DeploymentError::refused(environment.id.name(), format!("{hostname} already serves a declared environment")));
        }
        Ok(Environment { preview_routes, ..environment })
    }
}

fn project(document: &Document, environment: Environment) -> Document {
    let state = Some(View::new(document, index_environment(document)).secret_sources().state.clone());
    Document { environments: vec![environment], delivery: None, mesh: None, secrets: Sources { state, ..document.secrets.clone() }, ..document.clone() }
}

fn urls(document: &Document, environment: &Environment) -> BTreeSet<String> {
    let view = View::new(document, environment);
    let urls = view.routes().filter_map(|routed| Some(format!("{}{}", view.url(routed).ok()?, routed.route.path.as_ref().map_or("/", AsRef::as_ref))));
    urls.collect()
}
