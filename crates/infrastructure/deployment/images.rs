use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{OptionFuture, join_all};
use futures::stream::{self, FuturesUnordered, StreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Os, Sha256Digest};
use schemars::JsonSchema;
use serde::Serialize;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::app::source::{BuildContext, ImageDigest, Source};
use zirbana::environment::Environment;
use zirbana::errors::grouped;
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, Segment};
use zirbana::registry::ImageRepository;
use zirbana_build::Capture;
use zirbana_placement::catalog::database_images;
use zirbana_placement::services::{Hosting, Instance};
use zirbana_registry::removal::{Removal, StoredManifest};
use zirbana_registry::{Client, PinnedImage, RegistryError, tagged};
use zirbana_state::{Claim, Holder, Inspection, Scope, StateFailure};

use crate::DeploymentError;
use crate::application::builders::cache_tag;
use crate::application::copies::open_jobs;
use crate::continuity::{ArchivedImage, needed_images};
use crate::host::ownership::{NAMESPACE, WorkloadLabel};
use crate::host::{Host, Run};
use crate::inspection::Partition;
use crate::operator::Operator;
use crate::plan::resources::service_image;
use crate::releases::delivery::preview::{self, Active};
use crate::services::RecordSource;
use crate::state::plans::removal_scope;
use crate::state::retention::{Consumer, OpenJobs};
use crate::state::{ClaimStore, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageReport {
    pub backend: Name,
    pub applied: bool,
    pub repositories: Vec<RepositoryReport>,
    pub obstacles: Vec<ImageObstacle>,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepositoryReport {
    pub repository: ImageRepository,
    pub needed: Vec<NeededImage>,
    pub foreign: usize,
    #[serde(flatten)]
    pub unneeded: ImageCleanup,
}

#[derive(Debug, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NeededImage {
    pub image: String,
    pub is_absent: bool,
    pub needs: Vec<ImageNeed>,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageNeed {
    pub environment: Option<Partition>,
    pub owner: Address,
    pub reason: ImageReason,
}

#[derive(Debug, Clone, Serialize, JsonSchema)]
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

#[derive(Debug, Default, Serialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ImageCleanup {
    pub unneeded: BTreeMap<String, Vec<String>>,
    pub removed: BTreeSet<String>,
    pub lists_untagged: bool,
    pub failure: Option<String>,
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display("{subject} {reason}")]
pub struct ImageObstacle {
    pub subject: String,
    pub reason: ObstacleReason,
}

#[derive(Debug, Serialize, JsonSchema, derive_more::Display)]
#[serde(rename_all = "camelCase")]
pub enum ObstacleReason {
    #[display("could not be read: {_0}")]
    Unread(String),
    #[display("is claimed {_0}")]
    Claimed(Holder),
    #[display("has its state in files of this computer, and another computer can hold a state that needs more")]
    Unshared,
}

impl ImageReport {
    pub(crate) fn failures(&self) -> impl Iterator<Item = DeploymentError> + use<> {
        let is_unread = self.obstacles.iter().any(|obstacle| matches!(obstacle.reason, ObstacleReason::Unread(_)));
        let is_blocked = self.applied && !self.obstacles.is_empty();
        let is_incomplete = self.repositories.iter().any(|repository| repository.unneeded.failure.is_some());
        let blocked = (is_unread || is_blocked).then_some(DeploymentError::Unresolved("what needs the images"));
        blocked.into_iter().chain(is_incomplete.then_some(DeploymentError::Unresolved("removal of images")))
    }
}

impl fmt::Display for ImageReason {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Archive { subject, until } => write!(out, "archives of {subject} until {until} were made with it"),
            Self::Definition => out.write_str("the definition names it"),
            Self::Release(consumers) => write!(out, "{}", consumers.iter().format(", ")),
            Self::Plan { id, saved: Holder { user, host, started, .. } } => write!(out, "plan {id}, which {user} saved on {host} at {started}, can still be applied"),
        }
    }
}

impl fmt::Display for ImageNeed {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, owner, reason } = self;
        write!(out, "{owner}")?;
        environment.iter().try_for_each(|environment| write!(out, " in {environment}"))?;
        write!(out, ": {reason}")
    }
}

impl fmt::Display for ImageReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { backend, applied, repositories, obstacles } = self;
        repositories.iter().try_for_each(|RepositoryReport { repository, needed, foreign, unneeded: ImageCleanup { unneeded, removed, lists_untagged, failure } }| {
            writeln!(out, "{repository}")?;
            needed.iter().try_for_each(|NeededImage { image, is_absent, needs }| {
                writeln!(out, "  Keep {image}{}", if *is_absent { ", which the registry does not have" } else { "" })?;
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

// --- [SURVEY]

struct Known {
    environment: Partition,
    state: Snapshot,
    jobs: OpenJobs,
    archived: Vec<ArchivedImage>,
}

struct Reading {
    state: Option<Snapshot>,
    claim: Option<Claim<Address, Snapshot>>,
    obstacle: Option<ObstacleReason>,
}

struct Need {
    repository: ImageRepository,
    image: Option<Reference>,
    capture: Option<Digest>,
    because: ImageNeed,
}

struct Survey {
    known: Vec<Known>,
    obstacles: Vec<ImageObstacle>,
    environments: Vec<Claim<Address, Snapshot>>,
    previews: Option<Claim<Name, Active>>,
}

impl Survey {
    async fn read(run: &Run, document: &Document, host: &Host, holder: Option<&Holder>) -> Result<Self, DeploymentError> {
        let store = ClaimStore::declared(document, host, preview::index_environment(document)).await?;
        let temporary = store.previews();
        let declared = document.environments.iter().map(|named| named.id.name().clone()).chain(store.environments().await?).collect::<BTreeSet<_>>();
        let index = OptionFuture::from(holder.map(async |holder| store.preview_index().claim::<Name, Active>(Scope::default().reading([""]), holder).await)).await.transpose();
        let environments = declared.into_iter().map(Partition::Environment).chain(temporary.environments().await?.into_iter().map(Partition::Preview));
        let reading = stream::iter(environments).map(async |environment| {
            let named = declared_as(document, &environment);
            let opened = OptionFuture::from(named.map(|named| ClaimStore::declared(document, host, Some(named)))).await.transpose();
            let Reading { state, claim, obstacle } = match (opened, &environment) {
                (Err(error), _) => Reading { state: None, claim: None, obstacle: Some(ObstacleReason::Unread(Report::new(error).to_string())) },
                (Ok(declared), Partition::Environment(name)) => read(&declared.as_ref().unwrap_or(&store).environment(name), holder).await,
                (Ok(_), Partition::Preview(name)) => read(&temporary.environment(name), None).await,
                (Ok(_), Partition::PreviewIndex) => Reading { state: None, claim: None, obstacle: None },
            };
            let jobs = OptionFuture::from(state.as_ref().map(|state| jobs(run, (document, host), named, state))).await;
            let archiving = named.filter(|named| named.backup.is_some() && document.registry(named).is_some());
            let archived = OptionFuture::from(archiving.map(|named| Box::pin(needed_images(run, document, named.id.name(), host)))).await.transpose();
            let (archived, unread) = match archived {
                Ok(archived) => (archived.unwrap_or_default(), None),
                Err(error) => (Vec::new(), Some(ObstacleReason::Unread(Report::new(error.during("read which images its archives need")).to_string()))),
            };
            let obstacle = obstacle.or(unread).map(|reason| ImageObstacle { subject: environment.to_string(), reason });
            (state.zip(jobs).map(|(state, jobs)| Known { environment, state, jobs, archived }), claim, obstacle)
        });
        let (known, claims, obstacles): (Vec<_>, Vec<_>, Vec<_>) = reading.buffered(run.parallel.get()).collect::<Vec<_>>().await.into_iter().multiunzip();
        let (previews, unclaimed) = match index {
            Ok(claim) => (claim, None),
            Err(failure) => (None, Some(ImageObstacle { subject: Partition::PreviewIndex.to_string(), reason: failure.into() })),
        };
        let unshared = document.state.is_none().then(|| ImageObstacle { subject: document.backend.to_string(), reason: ObstacleReason::Unshared });
        let obstacles = unshared.into_iter().chain(unclaimed).chain(obstacles.into_iter().flatten()).collect();
        Ok(Self { known: known.into_iter().flatten().collect(), obstacles, environments: claims.into_iter().flatten().collect(), previews })
    }

    async fn release(&self) {
        let environments = stream::iter(&self.environments).then(async |claim| claim.release().await).collect::<Vec<_>>().await;
        let previews = OptionFuture::from(self.previews.as_ref().map(Claim::release)).await;
        environments.into_iter().chain(previews).filter_map(Result::err).for_each(|error| tracing::warn!(error = %Report::new(error), "could not release a claim. It ends with this program"));
    }

    fn needs(&self, document: &Document) -> Vec<Need> {
        let recorded = self.known.iter().flat_map(|known| known.needs(document));
        recorded.chain(declared_images(document)).collect()
    }

    fn caches(&self, document: &Document) -> BTreeSet<String> {
        let caches = self.known.iter().flat_map(|Known { environment, state, .. }| {
            let name = match environment {
                Partition::Environment(name) | Partition::Preview(name) => Some(name),
                Partition::PreviewIndex => None,
            };
            let named = declared_as(document, environment);
            let declared = named.into_iter().flat_map(|named| document.apps.iter().filter(move |app| named.runs(&app.id))).map(|app| app.id.name().clone());
            let released = state.apps().map(|(app, _)| app.name().clone());
            declared.chain(released).filter_map(move |app| Some(cache_tag(&document.backend, &app, name?))).collect::<Vec<_>>()
        });
        caches.collect()
    }
}

impl From<StateFailure> for ObstacleReason {
    fn from(failure: StateFailure) -> Self {
        match failure {
            StateFailure::Held { holder, .. } => Self::Claimed(*holder),
            failure => Self::Unread(Report::new(failure).to_string()),
        }
    }
}

impl Known {
    fn needs(&self, document: &Document) -> Vec<Need> {
        let Self { environment, state, jobs, archived } = self;
        let named = declared_as(document, environment);
        let archived = named.and_then(|named| Some((Address::from(&named.id), document.registry(named)?))).into_iter().flat_map(|(owner, repository)| {
            archived.iter().filter_map(move |ArchivedImage { image, subject, until }| {
                let reason = ImageReason::Archive { subject: subject.clone(), until: *until };
                let because = ImageNeed { environment: Some(environment.clone()), owner: owner.clone(), reason };
                Some(Need { repository: repository.clone(), image: Some(repository.as_ref().clone_with_digest(image.digest()?.to_owned())), capture: None, because })
            })
        });
        let retained = state.retained(jobs).into_iter().flat_map(|release| {
            let reason = ImageReason::Release(release.consumers.iter().cloned().collect());
            let because = ImageNeed { environment: Some(environment.clone()), owner: release.owner.clone(), reason };
            release.references().filter_map(|reference| Need::of(reference, because.clone())).collect::<Vec<_>>()
        });
        let planned = state.applicable_plans().flat_map(|plan| {
            plan.images.iter().map(move |(app, planned)| {
                let reason = ImageReason::Plan { id: plan.revision.id, saved: plan.saved.clone() };
                let because = ImageNeed { environment: Some(environment.clone()), owner: Segment::App(app.clone()).into(), reason };
                let image = planned.image.as_ref().map(|digest| planned.repository.as_ref().clone_with_digest(digest.to_string()));
                Need { repository: planned.repository.clone(), image, capture: Some(planned.capture.clone()), because }
            })
        });
        retained.chain(planned).chain(archived).collect()
    }
}

impl Need {
    fn of(reference: Reference, because: ImageNeed) -> Option<Self> {
        let repository = format!("{}/{}", reference.registry(), reference.repository()).parse().ok()?;
        Some(Self { repository, image: Some(reference), capture: None, because })
    }
}

// --- [REPOSITORIES]

struct Place<'document> {
    repository: ImageRepository,
    named: Option<&'document Environment>,
    is_cache: bool,
    holds_images: bool,
    needs: Vec<Need>,
}

struct Selection<'run> {
    backend: &'run Name,
    caches: &'run BTreeSet<String>,
    is_removed: bool,
}

impl Selection<'_> {
    fn is_ours(&self, manifest: &StoredManifest) -> bool { manifest.annotations.get(&NAMESPACE.key(WorkloadLabel::Backend)).is_some_and(|backend| backend.as_str() == self.backend.as_ref()) }

    fn cache_of<'tag>(&self, tag: &'tag str) -> Option<&'tag str> {
        let (cache, _) = tag.rsplit_once(&format!("-{}-", Os::Linux))?;
        cache.starts_with(&format!("{}.", self.backend)).then_some(cache)
    }

    fn is_former_cache(&self, tag: &str) -> bool { self.cache_of(tag).is_some_and(|cache| !self.caches.contains(cache)) }

    fn is_former_server(&self, tag: &str) -> bool {
        let digest = tag.strip_prefix(&format!("{}.", self.backend)).and_then(|digest| digest.parse::<Sha256Digest>().ok()).map(Digest::from);
        digest.is_some_and(|digest| database_images().iter().all(|current| current.digest != digest))
    }

    async fn read(&self, run: &Run, registry: &Client, Place { repository, is_cache, holds_images, needs, .. }: Place<'_>) -> Result<RepositoryReport, DeploymentError> {
        let named = needs.iter().filter_map(|need| need.image.as_ref()).unique_by(|image| image.whole()).collect::<Vec<_>>();
        let finding = stream::iter(named).map(async |image| Ok::<_, DeploymentError>((image.whole(), registry.find(image).await?)));
        let found = DeploymentError::collected(finding.buffered(run.parallel.get()).collect::<Vec<_>>().await)?.into_iter().collect::<BTreeMap<_, _>>();
        let captures = needs.iter().filter_map(|need| need.capture.as_ref()).unique().cloned().collect::<Vec<_>>();
        let held = found.values().flatten().unique_by(|image| image.digest.to_string()).cloned().collect::<Vec<_>>();
        let keep = Capture::retained(registry, &held).await?;

        let is_planned = |manifest: &StoredManifest| manifest.tags.iter().any(|tag| captures.iter().any(|capture| tag.starts_with(capture.digest())));
        let is_replaced = |manifest: &StoredManifest| match manifest.tags.as_slice() {
            [] => is_cache && !holds_images,
            tags => is_cache && tags.iter().all(|tag| self.is_former_cache(tag)),
        };
        let is_former = |manifest: &StoredManifest| !manifest.tags.is_empty() && manifest.tags.iter().all(|tag| self.is_former_server(tag));
        let may_leave = |manifest: &StoredManifest| self.is_ours(manifest) && !is_planned(manifest) || is_replaced(manifest) || is_former(manifest);
        let removal = registry.removal(repository.as_ref(), &keep, may_leave).await?;

        let is_known = |manifest: &&StoredManifest| self.is_ours(manifest) || keep.contains(&manifest.digest) || manifest.tags.iter().any(|tag| self.cache_of(tag).is_some());
        let foreign = removal.refused.iter().filter(|manifest| !is_known(manifest)).count();
        let needed = grouped::<_, _, Vec<_>>(needs.into_iter().map(|Need { image, capture, because, .. }| {
            let subject = match (image.map(|image| image.whole()), capture) {
                (Some(image), _) => found.get(&image).and_then(Option::as_ref).map_or((image, true), |found| (found.digest.to_string(), false)),
                (None, capture) => (capture.map_or_default(|capture| format!("the files {capture}")), false),
            };
            (subject, [because])
        }));
        let needed = needed.into_iter().map(|((image, is_absent), needs)| NeededImage { image, is_absent, needs }).collect();
        let unneeded = removal.manifests.iter().map(|manifest| (manifest.digest.to_string(), manifest.tags.clone())).collect::<BTreeMap<_, _>>();
        let lists_untagged = removal.lists_untagged;
        let (removed, failure) = OptionFuture::from(self.is_removed.then(|| remove(registry, removal))).await.unwrap_or_default();
        Ok(RepositoryReport { repository, needed, foreign, unneeded: ImageCleanup { unneeded, removed, lists_untagged, failure } })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn review(run: &Run, document: &Document, host: &Host, applies: bool) -> Result<ImageReport, DeploymentError> {
    let holder = applies.then(|| host.claimant("images --apply"));
    let survey = run.bounded(async || Survey::read(run, document, host, holder.as_ref()).await).await?;
    let examining = run.bounded(async || {
        let mut environments = survey.environments.iter().map(Claim::ended).collect::<FuturesUnordered<_>>();
        tokio::select! {
            biased;
            Some(lost) = environments.next() => Err(DeploymentError::from(lost)),
            Some(lost) = OptionFuture::from(survey.previews.as_ref().map(Claim::ended)) => Err(DeploymentError::from(lost)),
            examined = Box::pin(examine(run, (document, host), &survey, applies)) => Ok(examined),
        }
    });
    let examined = examining.await;
    survey.release().await;
    let Survey { obstacles, .. } = survey;
    let (repositories, unread): (Vec<_>, Vec<_>) = examined?.into_iter().partition_result();
    Ok(ImageReport { backend: document.backend.clone(), applied: applies, repositories, obstacles: obstacles.into_iter().chain(unread).collect() })
}

async fn examine(run: &Run, (document, host): (&Document, &Host), survey: &Survey, applies: bool) -> Vec<Result<RepositoryReport, ImageObstacle>> {
    let caches = survey.caches(document);
    let selection = Selection { backend: &document.backend, caches: &caches, is_removed: applies && survey.obstacles.is_empty() };
    let reading = stream::iter(places(document, survey)).map(async |place| {
        let subject = place.repository.to_string();
        let registry = Operator::connecting(run, document, place.named, host).registry();
        let read = match registry {
            Ok(registry) => Box::pin(selection.read(run, &registry, place)).await,
            Err(error) => Err(error.into()),
        };
        read.map_err(|error| ImageObstacle { subject, reason: ObstacleReason::Unread(Report::new(error).to_string()) })
    });
    reading.buffered(run.parallel.get()).collect().await
}

// --- [SERVERS]

pub(crate) async fn keep_servers(operator: &Operator<'_>, instances: &[Instance<Hosting>]) -> Result<(), DeploymentError> {
    let archives = operator.environment.and_then(|named| named.backup.as_ref());
    let Some((repository, _)) = operator.repository().zip(archives) else { return Ok(()) };
    let (state, registry) = (operator.state().await?, operator.registry()?);
    let images = instances.iter().filter_map(|instance| service_image(instance, &state)).filter(|image| database_images().iter().any(|archived| archived.digest == image.digest));
    let keeping = images.unique_by(|image| image.digest.to_string()).map(async |ImageDigest { reference, digest }| {
        let kept = tagged(repository, &format!("{}.{}", operator.document.backend, digest.digest()));
        if registry.find(&kept).await?.is_none() {
            registry.copy(&PinnedImage::new(&reference, digest), &kept).await?;
        }
        Ok::<_, DeploymentError>(())
    });
    let kept = join_all(keeping).await;
    DeploymentError::all(kept.into_iter().filter_map(|kept| Some(kept.err()?.during("keep the image of a server for its archives in the registry"))))
}

// --- [ENVIRONMENTS]

fn declared_as<'document>(document: &'document Document, environment: &Partition) -> Option<&'document Environment> {
    if let Partition::Environment(name) = environment { document.environment(name) } else { None }
}

async fn read(partition: &zirbana_state::Partition, holder: Option<&Holder>) -> Reading {
    let claiming = OptionFuture::from(holder.map(|holder| partition.claim::<Address, Snapshot>(removal_scope(), holder))).await.transpose();
    let refused = match claiming {
        Ok(Some(claim)) => return Reading { state: Some(claim.found().into()), claim: Some(claim), obstacle: None },
        Ok(None) => None,
        Err(failure) => Some(ObstacleReason::from(failure)),
    };
    match partition.inspect::<Address, Snapshot>().await {
        Ok(Inspection { state, claims, .. }) => {
            let artifacts = Address::from(Segment::Artifacts);
            let naming = claims.into_iter().find(|(_, scope)| scope.covers(&artifacts) || scope.covers(&artifacts.operation()));
            Reading { state: Some((&state).into()), claim: None, obstacle: refused.or_else(|| naming.map(|(holder, _)| ObstacleReason::Claimed(holder))) }
        }
        Err(failure) => Reading { state: None, claim: None, obstacle: refused.or_else(|| Some(failure.into())) },
    }
}

async fn jobs(run: &Run, (document, host): (&Document, &Host), named: Option<&Environment>, state: &Snapshot) -> OpenJobs {
    let asking = named.filter(|_| state.archived().next().is_some()).map(async |named| {
        let operator = Operator::connecting(run, document, Some(named), host).access(run).await?;
        Ok::<_, DeploymentError>(Box::pin(open_jobs(run, &operator, (state, RecordSource::Plan(state)))).await)
    });
    let asked = OptionFuture::from(asking).await.transpose();
    asked.inspect_err(|error| tracing::warn!(error = %Report::new(error), "could not ask which images open jobs need")).ok().flatten().unwrap_or(OpenJobs::Unread)
}

// --- [DEFINITION]

fn declared_images(document: &Document) -> impl Iterator<Item = Need> {
    let apps = document.apps.iter().flat_map(|app| app_images(app).into_iter().map(move |image| (None, Address::from(&app.id), image)));
    let containers = document.environments.iter().flat_map(|named| {
        let environment = Partition::Environment(named.id.name().clone());
        named.containers.iter().map(move |container| (Some(environment.clone()), Address::from(&container.id), container.image.as_ref()))
    });
    apps.chain(containers).filter_map(|(environment, owner, image)| Need::of(image.clone(), ImageNeed { environment, owner, reason: ImageReason::Definition }))
}

fn app_images(app: &App) -> Vec<&Reference> {
    let bases = app.source.base().and_then(|base| base.package().images.as_ref()).into_iter().flat_map(|images| [&images.builder.reference, &images.runtime.reference]);
    let named = match &app.source {
        Source::Image(image) => vec![&image.reference.reference],
        Source::Dockerfile(dockerfile) => dockerfile.contexts.values().filter_map(|context| if let BuildContext::Image(image) = context { Some(&image.reference) } else { None }).collect(),
        Source::Base(_) | Source::Files(_) => Vec::new(),
    };
    named.into_iter().chain(bases).collect()
}

fn places<'document>(document: &'document Document, survey: &Survey) -> Vec<Place<'document>> {
    let declared = document.environments.iter().flat_map(|named| {
        let (images, cache) = (document.registry(named), document.build_cache(named));
        images.map(|repository| (repository, false)).into_iter().chain(cache.map(|repository| (repository, true))).map(move |(repository, is_cache)| (repository.clone(), Some(named), is_cache))
    });
    let recorded = survey.known.iter().flat_map(|Known { environment, state, jobs, .. }| {
        let named = declared_as(document, environment);
        let released = state.retained(jobs).into_iter().filter_map(|release| release.contents()?.repository.as_deref().cloned()).collect::<Vec<_>>();
        let planned = state.applicable_plans().flat_map(|plan| plan.images.values()).map(|image| image.repository.clone());
        let former = state.declared.iter().filter_map(|former| document.build_cache(former)).cloned().map(|repository| (repository, true));
        released.into_iter().chain(planned).map(|repository| (repository, false)).chain(former).map(move |(repository, is_cache)| (repository, named, is_cache)).collect::<Vec<_>>()
    });
    let mut needs = grouped::<_, _, Vec<_>>(survey.needs(document).into_iter().map(|need| (need.repository.to_string(), [need])));
    let places = grouped::<_, _, Vec<_>>(declared.chain(recorded).map(|place| (place.0.to_string(), [place])));
    let places = places.into_iter().filter_map(|(text, uses)| {
        let (is_cache, holds_images) = (uses.iter().any(|(.., is_cache)| *is_cache), uses.iter().any(|(.., is_cache)| !is_cache));
        let named = uses.iter().find_map(|(_, named, _)| *named);
        let (repository, ..) = uses.into_iter().next()?;
        Some(Place { repository, named, is_cache, holds_images, needs: needs.remove(&text).unwrap_or_default() })
    });
    places.collect()
}

// --- [REMOVAL]

async fn remove(registry: &Client, removal: Removal) -> (BTreeSet<String>, Option<String>) {
    let planned = removal.manifests.iter().map(|manifest| manifest.digest.to_string()).collect::<BTreeSet<_>>();
    match registry.remove(removal).await {
        Ok(removed) => (removed.into_iter().map(|manifest| manifest.digest.to_string()).collect(), None),
        Err(failure) => {
            let removed = match &failure {
                RegistryError::Removal { left, .. } => &planned - &left.iter().map(ToString::to_string).collect(),
                _ => BTreeSet::new(),
            };
            (removed, Some(Report::new(failure).to_string()))
        }
    }
}
