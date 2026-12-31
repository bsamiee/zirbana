use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{FutureExt, LocalBoxFuture, OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Os, Sha256Digest};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana::app::source::{BuildContext, ImageDigest, Source};
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana::registry::ImageRepository;
use zirbana::values::View;
use zirbana_build::Capture;
use zirbana_placement::catalog::database_images;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_registry::removal::StoredManifest;
use zirbana_registry::{PinnedImage, RegistryError, tagged};
use zirbana_state::{Claim, Holder, Inspection, Scope, StateFailure};

use crate::DeploymentError;
use crate::application::builders::cache_tag;
use crate::continuity::ArchivedImage;
use crate::host::each;
use crate::host::ownership::{NAMESPACE, WorkloadLabel};
use crate::inspection::Partition;
use crate::operator::{Context, Operator};
use crate::releases::delivery::preview::{self, Active};
use crate::services::RecordSource;
use crate::state::plans::{PlannedImage, SavedPlan, removal_scope};
use crate::state::retention::{Consumer, OpenJobs};
use crate::state::{ClaimStore, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageReport {
    pub backend: Name,
    pub applied: bool,
    pub repositories: Vec<RepositoryReport>,
    pub obstacles: Vec<ImageObstacle>,
}

#[derive(Debug, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryReport {
    pub repository: ImageRepository,
    pub needed: BTreeMap<String, Vec<ImageNeed>>,
    #[schemars(description = "Needed images that the registry does not have")]
    pub absent: BTreeSet<String>,
    #[schemars(description = "Images that nothing needs, with their tags")]
    pub unneeded: BTreeMap<String, Vec<String>>,
    pub removed: BTreeSet<String>,
    #[schemars(description = "How many images stay as the backend did not make them")]
    pub foreign: usize,
    pub lists_untagged: bool,
    pub failure: Option<DeploymentError>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageNeed {
    pub environment: Option<Partition>,
    pub owner: Address,
    pub reason: ImageReason,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum ImageReason {
    Archive {
        subject: String,
        #[schemars(with = "String")]
        until: Timestamp,
    },
    Definition,
    Release(Vec<Consumer>),
    Plan {
        id: Uuid,
        saved: Holder,
    },
}

#[derive(Debug, Serialize, Deserialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum ImageObstacle {
    #[display("{subject} could not be read: {failure}")]
    Unread { subject: String, failure: DeploymentError },
    #[display("{subject} is claimed {holder}")]
    Claimed { subject: String, holder: Box<Holder> },
    #[display("{backend} has its state in files of this computer, and another computer can hold a state that needs more")]
    Unshared { backend: Name },
}

impl ImageObstacle {
    fn unread(subject: impl fmt::Display, failure: DeploymentError) -> Self { Self::Unread { subject: subject.to_string(), failure } }

    fn unclaimed(subject: impl fmt::Display, failure: StateFailure) -> Self {
        match failure {
            StateFailure::Held { holder, .. } => Self::Claimed { subject: subject.to_string(), holder },
            failure => Self::unread(subject, failure.into()),
        }
    }
}

impl fmt::Display for ImageNeed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, owner, reason } = self;
        write!(out, "{owner}")?;
        environment.iter().try_for_each(|environment| write!(out, " in {environment}"))?;
        match reason {
            ImageReason::Archive { subject, until } => write!(out, ": archives of {subject} until {until} were made with it"),
            ImageReason::Definition => out.write_str(": the definition names it"),
            ImageReason::Release(consumers) => write!(out, ": {}", consumers.iter().format(", ")),
            ImageReason::Plan { id, saved: Holder { user, host, started, .. } } => write!(out, ": plan {id}, which {user} saved on {host} at {started}, can still be applied"),
        }
    }
}

impl fmt::Display for ImageReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, applied, repositories, obstacles } = self;
        repositories.iter().try_for_each(|RepositoryReport { repository, needed, absent, unneeded, removed, foreign, lists_untagged, failure }| {
            writeln!(out, "{repository}")?;
            needed.iter().try_for_each(|(image, needs)| {
                writeln!(out, "  Keep {image}{}", if absent.contains(image) { ", which the registry does not have" } else { "" })?;
                needs.iter().try_for_each(|need| writeln!(out, "    {need}"))
            })?;
            unneeded.iter().try_for_each(|(image, tags)| {
                let verb = if removed.contains(image) { "Removed" } else { "Remove" };
                writeln!(out, "  {verb} {image} {}", tags.iter().format(", "))
            })?;
            failure.iter().try_for_each(|failure| writeln!(out, "  The rest stays: {failure}"))?;
            (*foreign > 0).then(|| writeln!(out, "  {foreign} others stay, as {backend} did not make them")).transpose()?;
            if *lists_untagged { Ok(()) } else { writeln!(out, "  The registry lists no image without a tag. Its own garbage collection removes those") }
        })?;
        obstacles.iter().try_for_each(|obstacle| writeln!(out, "{obstacle}"))?;
        match (applied, obstacles.is_empty()) {
            (true, false) => writeln!(out, "Nothing was removed"),
            (false, false) => writeln!(out, "With this, `images --apply` removes nothing"),
            (_, true) => Ok(()),
        }
    }
}

// --- [NEEDS]

struct Need {
    image: Option<Reference>,
    capture: Option<Digest>,
    because: ImageNeed,
}

enum Holding {
    Cache,
    Images,
    Needed(Box<Need>),
}

struct Use<'run> {
    repository: ImageRepository,
    named: Option<&'run Environment>,
    holding: Holding,
}

impl<'run> Use<'run> {
    fn of(image: Reference, named: Option<&'run Environment>, because: ImageNeed) -> Option<Self> {
        let repository = format!("{}/{}", image.registry(), image.repository()).parse().ok()?;
        Some(Self { repository, named, holding: Holding::Needed(Box::new(Need { image: Some(image), capture: None, because })) })
    }
}

struct Known<'run> {
    environment: Partition,
    named: Option<&'run Environment>,
    state: Snapshot,
    jobs: OpenJobs,
    archived: Vec<ArchivedImage>,
}

impl<'run> Known<'run> {
    async fn read(context: &Context<'run>, store: &ClaimStore, environment: Partition, holder: Option<&Holder>) -> Result<(Self, Option<Claim<Address, Snapshot>>, Vec<ImageObstacle>), ImageObstacle> {
        let (named, unread) = (environment.declared(context.document), |failure| ImageObstacle::unread(&environment, failure));
        let operator = named.map(|named| context.recorded(named));
        let partition = match &operator {
            Some(operator) => operator.partition().await.map_err(unread)?,
            None => environment.stored_in(store),
        };
        let holder = holder.filter(|_| matches!(environment, Partition::Environment(_)));
        let (state, claim, claimed) = match claimed::<Address, Snapshot>(&environment, &partition, removal_scope(), holder).await {
            Ok(Some(claim)) => (Snapshot::from(claim.found()), Some(claim), None),
            unclaimed => {
                let Inspection { state, claims, .. } = partition.inspect::<Address, Snapshot>().await.map_err(|failure| unread(failure.into()))?;
                let artifacts = Address::from(Segment::Artifacts);
                let naming = claims.into_iter().find(|(_, scope)| scope.covers(&artifacts) || scope.covers(&artifacts.operation()));
                let naming = naming.map(|(holder, _)| ImageObstacle::Claimed { subject: environment.to_string(), holder: Box::new(holder) });
                (Snapshot::from(&state), None, unclaimed.err().or(naming))
            }
        };
        let archiving = operator.as_ref().filter(|operator| operator.environment.backup.is_some() && operator.repository().is_some());
        let archived = OptionFuture::from(archiving.map(|operator| Box::pin(operator.archived_images()))).await.unwrap_or_else(|| Ok(Vec::new()));
        let (archived, unlisted) = archived.map_or_else(|failure| (Vec::new(), Some(unread(failure.during("read which images its archives need")))), |archived| (archived, None));
        let asking = operator.as_ref().filter(|_| state.archived().next().is_some());
        let jobs = OptionFuture::from(asking.map(|operator| Box::pin(operator.open_jobs(&state, RecordSource::Plan(&state))))).await.unwrap_or(OpenJobs::Unread);
        Ok((Self { environment, named, state, jobs, archived }, claim, claimed.into_iter().chain(unlisted).collect()))
    }

    fn uses(&self, document: &Document) -> Vec<Use<'run>> {
        let because = |owner: Address, reason| ImageNeed { environment: Some(self.environment.clone()), owner, reason };
        let used = |repository: &ImageRepository, holding| Use { repository: repository.clone(), named: self.named, holding };
        let needed = |repository: &ImageRepository, digest: Option<&str>, capture, because| {
            used(repository, Holding::Needed(Box::new(Need { image: digest.map(|digest| repository.as_ref().clone_with_digest(digest.to_owned())), capture, because })))
        };
        let former = self.state.declared.iter().filter_map(|former| Some(used(View::new(document, former).build_cache()?, Holding::Cache)));
        let retained = self.state.retained(&self.jobs).into_iter().flat_map(|release| {
            let because = because(release.owner.clone(), ImageReason::Release(release.consumers.iter().cloned().collect()));
            let stored = release.contents().and_then(|contents| contents.repository.as_deref()).map(|repository| used(repository, Holding::Images));
            stored.into_iter().chain(release.references().filter_map(|image| Use::of(image, self.named, because.clone()))).collect::<Vec<_>>()
        });
        let planned = self.state.applicable_plans().flat_map(|plan| plan.images.iter().map(move |image| (plan, image)));
        let planned = planned.flat_map(|(SavedPlan { revision, saved, .. }, (app, PlannedImage { repository, capture, image }))| {
            let because = because(Segment::App(app.clone()).into(), ImageReason::Plan { id: revision.id, saved: saved.clone() });
            [used(repository, Holding::Images), needed(repository, image.as_ref().map(AsRef::as_ref), Some(capture.clone()), because)]
        });
        let archiving = self.named.and_then(|named| Some((Address::from(&named.id), View::new(document, named).repository()?)));
        let archived = archiving.iter().cartesian_product(&self.archived).filter_map(|((owner, repository), ArchivedImage { image, subject, until })| {
            Some(needed(repository, Some(image.digest()?), None, because(owner.clone(), ImageReason::Archive { subject: subject.clone(), until: *until })))
        });
        former.chain(retained).chain(planned).chain(archived).collect()
    }

    fn caches(&self, document: &Document) -> impl Iterator<Item = String> {
        let environment = if let Partition::Environment(name) | Partition::Preview(name) = &self.environment { Some(name) } else { None };
        let declared = self.named.into_iter().flat_map(|named| document.apps.iter().filter(|app| named.runs(&app.id))).map(|app| app.id.name().clone());
        declared.chain(self.state.apps().map(|(app, _)| app.name().clone())).cartesian_product(environment).map(|(app, name)| cache_tag(&document.backend, &app, name))
    }
}

// --- [SURVEYS]

struct Survey<'run> {
    context: &'run Context<'run>,
    known: Vec<Known<'run>>,
    caches: BTreeSet<String>,
    removes: bool,
}

impl Survey<'_> {
    // --- [TAGS]

    fn is_ours(&self, manifest: &StoredManifest) -> bool {
        manifest.annotations.get(&NAMESPACE.key(WorkloadLabel::Backend)).is_some_and(|backend| backend.as_str() == self.context.document.backend.as_ref())
    }

    fn cache_of<'tag>(&self, tag: &'tag str) -> Option<&'tag str> {
        let (cache, _) = tag.rsplit_once(&format!("-{}-", Os::Linux))?;
        cache.starts_with(&format!("{}.", self.context.document.backend)).then_some(cache)
    }

    fn is_former_server(&self, tag: &str) -> bool {
        let digest = tag.strip_prefix(&format!("{}.", self.context.document.backend)).and_then(|digest| digest.parse::<Sha256Digest>().ok()).map(Digest::from);
        digest.is_some_and(|digest| database_images().iter().all(|current| current.digest != digest))
    }

    // --- [REPOSITORIES]

    async fn examine(&self) -> (Vec<RepositoryReport>, Vec<ImageObstacle>) {
        let document = self.context.document;
        let declared = document.environments.iter().flat_map(|named| {
            let view = View::new(document, named);
            let places = [(view.repository(), Holding::Images), (view.build_cache(), Holding::Cache)];
            places.into_iter().filter_map(move |(repository, holding)| Some(Use { repository: repository?.clone(), named: Some(named), holding }))
        });
        let uses = declared.chain(self.known.iter().flat_map(|known| known.uses(document))).chain(declared_images(document));
        let uses = grouped::<_, _, Vec<_>>(uses.map(|used| (used.repository.to_string(), [used])));
        let stored = uses.into_iter().filter(|(_, uses)| uses.iter().any(|used| !matches!(used.holding, Holding::Needed(_))));
        let reading = each(stored, self.context.run.parallel, async |(name, uses)| Box::pin(self.review(&name, uses)).await.map_err(|error| ImageObstacle::unread(name, error)));
        reading.await.into_iter().partition_result()
    }

    async fn review(&self, name: &str, uses: Vec<Use<'_>>) -> Result<RepositoryReport, DeploymentError> {
        let (repository, operator) = (name.parse::<ImageRepository>()?, uses.iter().find_map(|used| used.named).map(|named| self.context.recorded(named)));
        let registry = operator.as_deref().unwrap_or(self.context).registry()?;
        let is_cache = uses.iter().any(|used| matches!(used.holding, Holding::Cache));
        let holds_images = uses.iter().any(|used| matches!(used.holding, Holding::Images));
        let needs = uses.into_iter().filter_map(|used| if let Holding::Needed(need) = used.holding { Some(*need) } else { None }).collect::<Vec<_>>();
        let named = needs.iter().filter_map(|need| need.image.as_ref()).unique_by(|image| image.whole());
        let finding = each(named, self.context.run.parallel, async |image| Ok::<_, DeploymentError>((image.whole(), registry.find(image).await?)));
        let found = DeploymentError::collected::<_, BTreeMap<_, _>>(finding.await)?;
        let held = found.values().flatten().unique_by(|image| image.digest.to_string()).cloned().collect::<Vec<_>>();
        let keep = Capture::retained(&registry, &held).await?;

        let is_planned = |tag: &String| needs.iter().filter_map(|need| need.capture.as_ref()).any(|capture| tag.starts_with(capture.digest()));
        let is_outdated = |tag: &String| match self.cache_of(tag) {
            Some(cache) => is_cache && !self.caches.contains(cache),
            None => self.is_former_server(tag),
        };
        let may_leave = |manifest: &StoredManifest| match manifest.tags.as_slice() {
            _ if self.is_ours(manifest) && !manifest.tags.iter().any(is_planned) => true,
            [] => is_cache && !holds_images,
            tags => tags.iter().all(is_outdated),
        };
        let removal = registry.removal(repository.as_ref(), &keep, may_leave).await?;

        let is_known = |manifest: &&StoredManifest| self.is_ours(manifest) || keep.contains(&manifest.digest) || manifest.tags.iter().any(|tag| self.cache_of(tag).is_some());
        let foreign = removal.refused.iter().filter(|manifest| !is_known(manifest)).count();
        let needed = needs.into_iter().filter_map(|Need { image, capture, because }| {
            let image = image.map(|image| image.whole());
            let stored = image.as_ref().and_then(|image| found.get(image)?.as_ref()).map(|stored| stored.digest.to_string());
            Some((stored.or(image).or_else(|| Some(format!("the files {}", capture?)))?, [because]))
        });
        let needed = grouped(needed);
        let absent = found.iter().filter(|(_, stored)| stored.is_none()).map(|(image, _)| image.clone()).collect();
        let unneeded = removal.manifests.iter().map(|manifest| (manifest.digest.to_string(), manifest.tags.clone())).collect();
        let lists_untagged = removal.lists_untagged;
        let (removed, failure) = match OptionFuture::from(self.removes.then(|| registry.remove(removal))).await {
            None => (Vec::new(), None),
            Some(Ok(removed)) => (removed, None),
            Some(Err(failure)) => (if let RegistryError::Removal { removed, .. } = &failure { removed.clone() } else { Vec::new() }, Some(failure.into())),
        };
        let removed = removed.into_iter().map(|manifest| manifest.digest.to_string()).collect();
        Ok(RepositoryReport { repository, needed, absent, unneeded, removed, foreign, lists_untagged, failure })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn images(&self, applies: bool) -> Result<(ImageReport, Vec<DeploymentError>), DeploymentError> {
        let (document, holder) = (self.document, applies.then(|| self.host.claimant("images --apply")));
        let reading = async || {
            let store = ClaimStore::declared(&View::new(document, preview::index_environment(document)), self.run, self.host).await?;
            let names = document.environments.iter().map(|named| named.id.name().clone()).chain(store.environments().await?).collect::<BTreeSet<_>>();
            let previews = store.previews().environments().await?.into_iter().map(Partition::Preview);
            let index = claimed::<Name, Active>(&Partition::PreviewIndex, &store.preview_index(), Scope::default().reading([""]), holder.as_ref()).await;
            let partitions = names.into_iter().map(Partition::Environment).chain(previews);
            Ok::<_, DeploymentError>((index, each(partitions, self.run.parallel, async |partition| Known::read(self, &store, partition, holder.as_ref()).await).await))
        };
        let (index, known) = self.run.bounded(reading).await?;
        let (known, unread): (Vec<_>, Vec<_>) = known.into_iter().partition_result();
        let (known, claims, hindered): (Vec<_>, Vec<_>, Vec<_>) = known.into_iter().multiunzip();
        let (index, unclaimed) = index.map_or_else(|obstacle| (None, Some(obstacle)), |claim| (claim, None));
        let unshared = document.state.is_none().then(|| ImageObstacle::Unshared { backend: document.backend.clone() });
        let mut obstacles = unshared.into_iter().chain(unclaimed).chain(unread).chain(hindered.into_iter().flatten()).collect::<Vec<_>>();
        let caches = known.iter().flat_map(|known| known.caches(document)).collect();
        let survey = Survey { context: self, known, caches, removes: applies && obstacles.is_empty() };
        let examining = self.run.bounded(async || Ok::<_, DeploymentError>(survey.examine().await)).boxed_local();
        let examining = index.into_iter().fold(claims.into_iter().flatten().fold(examining, while_held), while_held);
        let (repositories, unread) = examining.await?;
        obstacles.extend(unread);
        let is_blocked = obstacles.iter().any(|obstacle| applies || matches!(obstacle, ImageObstacle::Unread { .. }));
        let is_incomplete = repositories.iter().any(|repository| repository.failure.is_some());
        let unresolved = is_blocked.then_some("what needs the images").into_iter().chain(is_incomplete.then_some("removal of images"));
        Ok((ImageReport { backend: document.backend.clone(), applied: applies, repositories, obstacles }, unresolved.map(DeploymentError::unresolved).collect()))
    }
}

// --- [CLAIMS]

async fn claimed<A: zirbana_state::Address, V: zirbana_state::Value>(
    subject: &Partition,
    partition: &zirbana_state::Partition,
    scope: Scope,
    holder: Option<&Holder>,
) -> Result<Option<Claim<A, V>>, ImageObstacle> {
    let claiming = OptionFuture::from(holder.map(async |holder| partition.claim(scope, holder).await)).await.transpose();
    claiming.map_err(|failure| ImageObstacle::unclaimed(subject, failure))
}

fn while_held<'work, T: 'work, A: zirbana_state::Address, V: zirbana_state::Value>(
    work: LocalBoxFuture<'work, Result<T, DeploymentError>>,
    claim: Claim<A, V>,
) -> LocalBoxFuture<'work, Result<T, DeploymentError>> {
    let holding = claim.during(async |claim| {
        tokio::select! {
            biased;
            ended = claim.ended() => Err(ended.into()),
            worked = work => worked,
        }
    });
    holding.boxed_local()
}

fn declared_images(document: &Document) -> impl Iterator<Item = Use<'_>> {
    let apps = document.apps.iter().flat_map(|app| {
        let bases = app.source.base().and_then(|base| base.package().images.as_ref()).into_iter().flat_map(|images| [&images.builder.reference, &images.runtime.reference]);
        let named = match &app.source {
            Source::Image(image) => vec![&image.reference.reference],
            Source::Dockerfile(dockerfile) => dockerfile.contexts.values().filter_map(|context| if let BuildContext::Image(image) = context { Some(&image.reference) } else { None }).collect(),
            Source::Base(_) | Source::Files(_) => Vec::new(),
        };
        named.into_iter().chain(bases).map(move |image| (None, Address::from(&app.id), image))
    });
    let containers = document.environments.iter().flat_map(|named| named.containers.iter().map(move |container| (Some(named), Address::from(&container.id), container.image.as_ref())));
    apps.chain(containers).filter_map(|(named, owner, image)| {
        let environment = named.map(|named| Partition::Environment(named.id.name().clone()));
        Use::of(image.clone(), named, ImageNeed { environment, owner, reason: ImageReason::Definition })
    })
}

// --- [SERVERS]

impl Operator<'_> {
    pub(crate) async fn keep_server_images(&self, instances: &[Instance<Hosting>]) -> Result<(), DeploymentError> {
        let Some(repository) = self.repository().filter(|_| self.environment.backup.is_some()) else { return Ok(()) };
        let (state, registry) = (self.state().await?, self.registry()?);
        let images = instances.iter().filter_map(|instance| state.service_image(instance)).filter(|image| database_images().iter().any(|archived| archived.digest == image.digest));
        let keeping = images.unique_by(|image| image.digest.to_string()).map(async |ImageDigest { reference, digest }| {
            let kept = tagged(repository.as_ref(), &format!("{}.{}", self.document.backend, digest.digest()));
            if registry.find(&kept).await?.is_none() {
                registry.copy(&PinnedImage::new(&reference, digest), &kept).await?;
            }
            Ok::<_, DeploymentError>(())
        });
        let kept = join_all(keeping).await;
        DeploymentError::all(kept.into_iter().filter_map(|kept| Some(kept.err()?.during("keep the image of a server for its archives in the registry"))))
    }
}
