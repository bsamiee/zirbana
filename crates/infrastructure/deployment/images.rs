use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::{FutureExt, OptionFuture, join_all};
use futures::stream::{FuturesUnordered, StreamExt};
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
use zirbana_registry::removal::{Removal, StoredManifest};
use zirbana_registry::{Client, PinnedImage, RegistryError, tagged};
use zirbana_state::{Claim, Holder, Inspection, Scope, StateFailure};

use crate::application::builders::cache_tag;
use crate::continuity::ArchivedImage;
use crate::host::each;
use crate::host::ownership::{NAMESPACE, WorkloadLabel};
use crate::inspection::Partition;
use crate::operator::{Context, Operator};
use crate::releases::delivery::preview::{self, Active};
use crate::services::RecordSource;
use crate::state::plans::removal_scope;
use crate::state::retention::{Consumer, OpenJobs};
use crate::state::{ClaimStore, Snapshot};
use crate::{DeploymentError, Failure};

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
    pub failure: Option<Failure>,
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
    Unread { subject: String, failure: Failure },
    #[display("{subject} is claimed {holder}")]
    Claimed { subject: String, holder: Holder },
    #[display("{backend} has its state in files of this computer, and another computer can hold a state that needs more")]
    Unshared { backend: Name },
}

impl ImageObstacle {
    fn unread(subject: impl fmt::Display, error: DeploymentError) -> Self { Self::Unread { subject: subject.to_string(), failure: error.into() } }

    fn unclaimed(subject: impl fmt::Display, failure: StateFailure) -> Self {
        match failure {
            StateFailure::Held { holder, .. } => Self::Claimed { subject: subject.to_string(), holder: *holder },
            failure => Self::unread(subject, failure.into()),
        }
    }
}

impl ImageReport {
    fn failures(&self) -> impl Iterator<Item = DeploymentError> + use<> {
        let is_unread = self.obstacles.iter().any(|obstacle| matches!(obstacle, ImageObstacle::Unread { .. }));
        let is_blocked = self.applied && !self.obstacles.is_empty();
        let is_incomplete = self.repositories.iter().any(|repository| repository.failure.is_some());
        let blocked = (is_unread || is_blocked).then_some(DeploymentError::Unresolved("what needs the images"));
        blocked.into_iter().chain(is_incomplete.then_some(DeploymentError::Unresolved("removal of images")))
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
    repository: ImageRepository,
    image: Option<Reference>,
    capture: Option<Digest>,
    because: ImageNeed,
}

impl Need {
    fn of(reference: Reference, because: ImageNeed) -> Option<Self> {
        let repository = format!("{}/{}", reference.registry(), reference.repository()).parse().ok()?;
        Some(Self { repository, image: Some(reference), capture: None, because })
    }
}

struct Known<'run> {
    environment: Partition,
    operator: Option<Operator<'run>>,
    state: Snapshot,
    claim: Option<Claim<Address, Snapshot>>,
    jobs: OpenJobs,
    archived: Vec<ArchivedImage>,
}

impl<'run> Known<'run> {
    fn needs(&self) -> Vec<Need> {
        let because = |owner: Address, reason| ImageNeed { environment: Some(self.environment.clone()), owner, reason };
        let archiving = self.operator.as_ref().and_then(|operator| Some((operator, operator.repository()?)));
        let archived = archiving.into_iter().flat_map(|(operator, repository)| {
            self.archived.iter().filter_map(move |ArchivedImage { image, subject, until }| {
                let because = because((&operator.environment.id).into(), ImageReason::Archive { subject: subject.clone(), until: *until });
                Some(Need { repository: repository.clone(), image: Some(repository.as_ref().clone_with_digest(image.digest()?.to_owned())), capture: None, because })
            })
        });
        let retained = self.state.retained(&self.jobs).into_iter().flat_map(|release| {
            let because = because(release.owner.clone(), ImageReason::Release(release.consumers.iter().cloned().collect()));
            release.references().filter_map(|reference| Need::of(reference, because.clone())).collect::<Vec<_>>()
        });
        let planned = self.state.applicable_plans().flat_map(|plan| {
            plan.images.iter().map(move |(app, planned)| {
                let because = because(Segment::App(app.clone()).into(), ImageReason::Plan { id: plan.revision.id, saved: plan.saved.clone() });
                let image = planned.image.as_ref().map(|digest| planned.repository.as_ref().clone_with_digest(digest.to_string()));
                Need { repository: planned.repository.clone(), image, capture: Some(planned.capture.clone()), because }
            })
        });
        retained.chain(planned).chain(archived).collect()
    }

    fn uses(&self, document: &Document) -> Vec<Use<'run>> {
        let named = self.operator.as_ref().map(|operator| operator.environment);
        let released = self.state.retained(&self.jobs).into_iter().filter_map(|release| release.contents()?.repository.as_deref().cloned());
        let planned = self.state.applicable_plans().flat_map(|plan| plan.images.values()).map(|image| image.repository.clone());
        let former = self.state.declared.iter().filter_map(|former| View { document, environment: Some(former) }.build_cache()).cloned();
        let images = released.chain(planned).map(|repository| Use { repository, named, is_cache: false });
        images.chain(former.map(|repository| Use { repository, named, is_cache: true })).collect()
    }

    fn caches(&self, document: &Document) -> Vec<String> {
        let (Partition::Environment(name) | Partition::Preview(name)) = &self.environment else { return Vec::new() };
        let named = self.operator.as_ref().map(|operator| operator.environment);
        let declared = named.into_iter().flat_map(|named| document.apps.iter().filter(|app| named.runs(&app.id))).map(|app| app.id.name().clone());
        declared.chain(self.state.apps().map(|(app, _)| app.name().clone())).map(|app| cache_tag(&document.backend, &app, name)).collect()
    }
}

struct Use<'run> {
    repository: ImageRepository,
    named: Option<&'run Environment>,
    is_cache: bool,
}

// --- [SURVEYS]

struct Survey<'run> {
    context: &'run Context<'run>,
    caches: BTreeSet<String>,
    known: Vec<Known<'run>>,
    obstacles: Vec<ImageObstacle>,
    previews: Option<Claim<Name, Active>>,
    applies: bool,
}

impl<'run> Survey<'run> {
    async fn read(context: &'run Context<'run>, holder: Option<&Holder>) -> Result<Self, DeploymentError> {
        let document = context.document;
        let store = ClaimStore::declared(document, context.host, preview::index_environment(document)).await?;
        let names = document.environments.iter().map(|named| named.id.name().clone()).chain(store.environments().await?).collect::<BTreeSet<_>>();
        let previews = store.previews().environments().await?.into_iter().map(Partition::Preview);
        let index = OptionFuture::from(holder.map(async |holder| store.preview_index().claim::<Name, Active>(Scope::default().reading([""]), holder).await)).await.transpose();
        let reading = each(names.into_iter().map(Partition::Environment).chain(previews), context.run.parallel, async |environment| {
            let operator = environment.declared(document).and_then(|named| context.operator(named.id.name()).ok());
            let opened = match &operator {
                Some(operator) => operator.partition().await,
                None => Ok(environment.stored_in(&store)),
            };
            let (state, claim, refused) = match opened {
                Ok(partition) => read(&environment, &partition, holder.filter(|_| matches!(environment, Partition::Environment(_)))).await,
                Err(error) => (None, None, Some(ImageObstacle::unread(&environment, error))),
            };
            let archiving = operator.as_ref().filter(|operator| operator.environment.backup.is_some() && operator.repository().is_some());
            let (archived, unread) = match OptionFuture::from(archiving.map(|operator| Box::pin(operator.archived_images()))).await.transpose() {
                Ok(archived) => (archived.unwrap_or_default(), None),
                Err(error) => (Vec::new(), Some(ImageObstacle::unread(&environment, error.during("read which images its archives need")))),
            };
            let known = OptionFuture::from(state.map(async |state| {
                let jobs = match operator.as_ref().filter(|_| state.archived().next().is_some()) {
                    Some(operator) => Box::pin(operator.open_jobs(&state, RecordSource::Plan(&state))).await,
                    None => OpenJobs::Unread,
                };
                Known { environment, operator, state, claim, jobs, archived }
            }));
            (known.await, refused.or(unread))
        });
        let (known, obstacles): (Vec<_>, Vec<_>) = reading.await.into_iter().unzip();
        let (previews, unclaimed) = match index {
            Ok(claim) => (claim, None),
            Err(failure) => (None, Some(ImageObstacle::unclaimed(Partition::PreviewIndex, failure))),
        };
        let known = known.into_iter().flatten().collect::<Vec<_>>();
        Ok(Self {
            context,
            caches: known.iter().flat_map(|known| known.caches(document)).collect(),
            known,
            obstacles: document.state.is_none().then(|| ImageObstacle::Unshared { backend: document.backend.clone() }).into_iter().chain(unclaimed).chain(obstacles.into_iter().flatten()).collect(),
            previews,
            applies: holder.is_some(),
        })
    }

    fn claims(&self) -> impl Iterator<Item = &Claim<Address, Snapshot>> { self.known.iter().filter_map(|known| known.claim.as_ref()) }

    async fn release(&self) {
        let releasing = self.claims().map(|claim| claim.release().left_future()).chain(self.previews.iter().map(|claim| claim.release().right_future()));
        join_all(releasing).await.into_iter().filter_map(Result::err).for_each(|error| tracing::warn!(error = %Report::new(error), "could not release a claim. It ends with this program"));
    }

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
            let view = View { document, environment: Some(named) };
            let places = [(view.repository(), false), (view.build_cache(), true)];
            places.into_iter().filter_map(move |(repository, is_cache)| Some(Use { repository: repository?.clone(), named: Some(named), is_cache }))
        });
        let uses = declared.chain(self.known.iter().flat_map(|known| known.uses(document)));
        let uses = grouped::<_, _, Vec<_>>(uses.map(|used| (used.repository.to_string(), [used])));
        let needs = self.known.iter().flat_map(Known::needs).chain(declared_images(document));
        let mut needs = grouped::<_, _, Vec<_>>(needs.map(|need| (need.repository.to_string(), [need])));
        let places = uses.into_iter().filter_map(|(name, uses)| Some((uses.first()?.repository.clone(), needs.remove(&name).unwrap_or_default(), uses)));
        let reading = each(places.collect::<Vec<_>>(), self.context.run.parallel, async |(repository, needs, uses)| {
            let subject = repository.to_string();
            Box::pin(self.review(repository, needs, &uses)).await.map_err(|error| ImageObstacle::unread(subject, error))
        });
        reading.await.into_iter().partition_result()
    }

    async fn review(&self, repository: ImageRepository, needs: Vec<Need>, uses: &[Use<'_>]) -> Result<RepositoryReport, DeploymentError> {
        let operator = uses.iter().find_map(|used| used.named).map(|named| self.context.operator(named.id.name())).transpose()?;
        let registry = operator.as_deref().unwrap_or(self.context).registry()?;
        let named = needs.iter().filter_map(|need| need.image.as_ref()).unique_by(|image| image.whole()).collect::<Vec<_>>();
        let finding = each(named, self.context.run.parallel, async |image| Ok::<_, DeploymentError>((image.whole(), registry.find(image).await?)));
        let found = DeploymentError::collected(finding.await)?.into_iter().collect::<BTreeMap<_, _>>();
        let captures = needs.iter().filter_map(|need| need.capture.as_ref()).unique().cloned().collect::<Vec<_>>();
        let held = found.values().flatten().unique_by(|image| image.digest.to_string()).cloned().collect::<Vec<_>>();
        let keep = Capture::retained(&registry, &held).await?;

        let [is_cache, holds_images] = [true, false].map(|cache| uses.iter().any(|used| used.is_cache == cache));
        let is_planned = |manifest: &StoredManifest| manifest.tags.iter().any(|tag| captures.iter().any(|capture| tag.starts_with(capture.digest())));
        let is_replaced = |manifest: &StoredManifest| match manifest.tags.as_slice() {
            [] => is_cache && !holds_images,
            tags => is_cache && tags.iter().all(|tag| self.cache_of(tag).is_some_and(|cache| !self.caches.contains(cache))),
        };
        let is_former = |manifest: &StoredManifest| !manifest.tags.is_empty() && manifest.tags.iter().all(|tag| self.is_former_server(tag));
        let may_leave = |manifest: &StoredManifest| self.is_ours(manifest) && !is_planned(manifest) || is_replaced(manifest) || is_former(manifest);
        let removal = registry.removal(repository.as_ref(), &keep, may_leave).await?;

        let is_known = |manifest: &&StoredManifest| self.is_ours(manifest) || keep.contains(&manifest.digest) || manifest.tags.iter().any(|tag| self.cache_of(tag).is_some());
        let foreign = removal.refused.iter().filter(|manifest| !is_known(manifest)).count();
        let needed = needs.into_iter().map(|Need { image, capture, because, .. }| {
            let image = image.map(|image| image.whole());
            let stored = image.as_ref().and_then(|image| found.get(image)?.as_ref()).map(|stored| stored.digest.to_string());
            (stored.or(image).or_else(|| Some(format!("the files {}", capture?))).unwrap_or_default(), [because])
        });
        let needed = grouped(needed);
        let absent = found.iter().filter(|(_, stored)| stored.is_none()).map(|(image, _)| image.clone()).collect();
        let unneeded = removal.manifests.iter().map(|manifest| (manifest.digest.to_string(), manifest.tags.clone())).collect();
        let lists_untagged = removal.lists_untagged;
        let (removed, failure) = if self.applies && self.obstacles.is_empty() { remove(&registry, removal).await } else { Default::default() };
        Ok(RepositoryReport { repository, needed, absent, unneeded, removed, foreign, lists_untagged, failure })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Context<'_> {
    pub async fn images(&self, applies: bool) -> Result<(ImageReport, Vec<DeploymentError>), DeploymentError> {
        let holder = applies.then(|| self.host.claimant("images --apply"));
        let survey = self.run.bounded(async || Survey::read(self, holder.as_ref()).await).await?;
        let examining = self.run.bounded(async || {
            let ending = survey.claims().map(|claim| claim.ended().left_future()).chain(survey.previews.iter().map(|claim| claim.ended().right_future()));
            let mut ending = ending.collect::<FuturesUnordered<_>>();
            tokio::select! {
                biased;
                Some(lost) = ending.next() => Err(DeploymentError::from(lost)),
                examined = Box::pin(survey.examine()) => Ok(examined),
            }
        });
        let examined = examining.await;
        survey.release().await;
        let (repositories, unread) = examined?;
        let report = ImageReport { backend: self.document.backend.clone(), applied: applies, repositories, obstacles: survey.obstacles.into_iter().chain(unread).collect() };
        let failures = report.failures().collect();
        Ok((report, failures))
    }
}

async fn read(environment: &Partition, partition: &zirbana_state::Partition, holder: Option<&Holder>) -> (Option<Snapshot>, Option<Claim<Address, Snapshot>>, Option<ImageObstacle>) {
    let claiming = OptionFuture::from(holder.map(|holder| partition.claim::<Address, Snapshot>(removal_scope(), holder))).await.transpose();
    let refused = match claiming {
        Ok(Some(claim)) => return (Some(claim.found().into()), Some(claim), None),
        Ok(None) => None,
        Err(failure) => Some(ImageObstacle::unclaimed(environment, failure)),
    };
    match partition.inspect::<Address, Snapshot>().await {
        Ok(Inspection { state, claims, .. }) => {
            let artifacts = Address::from(Segment::Artifacts);
            let naming = claims.into_iter().find(|(_, scope)| scope.covers(&artifacts) || scope.covers(&artifacts.operation()));
            let naming = naming.map(|(holder, _)| ImageObstacle::Claimed { subject: environment.to_string(), holder });
            (Some((&state).into()), None, refused.or(naming))
        }
        Err(failure) => (None, None, refused.or_else(|| Some(ImageObstacle::unclaimed(environment, failure)))),
    }
}

fn declared_images(document: &Document) -> impl Iterator<Item = Need> {
    let apps = document.apps.iter().flat_map(|app| {
        let bases = app.source.base().and_then(|base| base.package().images.as_ref()).into_iter().flat_map(|images| [&images.builder.reference, &images.runtime.reference]);
        let named = match &app.source {
            Source::Image(image) => vec![&image.reference.reference],
            Source::Dockerfile(dockerfile) => dockerfile.contexts.values().filter_map(|context| if let BuildContext::Image(image) = context { Some(&image.reference) } else { None }).collect(),
            Source::Base(_) | Source::Files(_) => Vec::new(),
        };
        named.into_iter().chain(bases).map(move |image| (None, Address::from(&app.id), image))
    });
    let containers = document
        .environments
        .iter()
        .flat_map(|named| named.containers.iter().map(move |container| (Some(Partition::Environment(named.id.name().clone())), Address::from(&container.id), container.image.as_ref())));
    apps.chain(containers).filter_map(|(environment, owner, image)| Need::of(image.clone(), ImageNeed { environment, owner, reason: ImageReason::Definition }))
}

async fn remove(registry: &Client, removal: Removal) -> (BTreeSet<String>, Option<Failure>) {
    let planned = removal.manifests.iter().map(|manifest| manifest.digest.to_string()).collect::<BTreeSet<_>>();
    match registry.remove(removal).await {
        Ok(removed) => (removed.into_iter().map(|manifest| manifest.digest.to_string()).collect(), None),
        Err(failure) => {
            let removed = match &failure {
                RegistryError::Removal { left, .. } => &planned - &left.iter().map(ToString::to_string).collect(),
                _ => BTreeSet::new(),
            };
            (removed, Some(DeploymentError::from(failure).into()))
        }
    }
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
