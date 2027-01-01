use core::fmt;
use std::collections::{BTreeMap, BTreeSet};

use futures::future::{FutureExt, LocalBoxFuture, OptionFuture, join_all};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::distribution::Reference;
use oci_spec::image::{Digest, Os, Sha256Digest};
use uuid::Uuid;
use zirbana::View;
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
use zirbana_registry::removal::StoredManifest;
use zirbana_registry::{PinnedImage, RegistryError, tagged};
use zirbana_state::{Claim, Holder, Inspection, Scope, StateFailure};

use crate::DeploymentError;
use crate::application::builders::cache_tag;
use crate::continuity::ArchivedImage;
use crate::errors::failure::report;
use crate::host::each;
use crate::host::ownership::{NAMESPACE, WorkloadLabel};
use crate::inspection::Partition;
use crate::operator::{Context, Operator};
use crate::releases::delivery::preview::{self, Active};
use crate::services::RecordSource;
use crate::state::plans::{PlannedImage, SavedPlan};
use crate::state::retention::{Consumer, OpenJobs};
use crate::state::{ClaimStore, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REPORTS]

#[report]
pub struct ImageReport {
    pub backend: Name,
    pub applied: bool,
    pub repositories: Vec<RepositoryReport>,
    pub obstacles: Vec<ImageObstacle>,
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

#[report]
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

#[report(Clone)]
pub struct ImageNeed {
    pub environment: Option<Partition>,
    pub owner: Address,
    pub reason: ImageReason,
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

#[report(Clone)]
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

#[report(derive_more::Display)]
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
}

// --- [SURVEY]

struct Need {
    image: Option<Reference>,
    capture: Option<Digest>,
    because: ImageNeed,
}

struct Use<'run> {
    named: Option<&'run Environment>,
    caches: Option<BTreeSet<String>> = None,
    holds_images: bool = false,
    need: Option<Need> = None,
}

impl<'run> Use<'run> {
    fn of(image: Reference, named: Option<&'run Environment>, because: ImageNeed) -> (String, Self) {
        (format!("{}/{}", image.registry(), image.repository()), Self { named, need: Some(Need { image: Some(image), capture: None, because }), .. })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Context<'run> {
    pub async fn images(&self, applies: bool) -> Result<(ImageReport, Vec<DeploymentError>), DeploymentError> {
        let (document, holder) = (self.document, applies.then(|| self.run.claimant("images --apply")));
        let reading = async || {
            let store = ClaimStore::declared(&View::new(document, preview::index_environment(document)), self.run, self.host).await?;
            let names = document.environments.iter().map(|named| named.id.name().clone()).chain(store.environments().await?).collect::<BTreeSet<_>>();
            let previews = store.previews().environments().await?.into_iter().map(Partition::Preview);
            let index = claimed::<Name, Active>(&Partition::PreviewIndex, &store.preview_index(), Scope::default().reading([""]), holder.as_ref()).await;
            let partitions = names.into_iter().map(Partition::Environment).chain(previews);
            Ok::<_, DeploymentError>((index, each(partitions, self.run.parallel, async |partition| self.uses(&store, partition, holder.as_ref()).await).await))
        };
        let (index, recorded) = self.run.bounded(reading).await?;
        let (recorded, unread): (Vec<_>, Vec<_>) = recorded.into_iter().partition_result();
        let (recorded, claims, hindered): (Vec<_>, Vec<_>, Vec<_>) = recorded.into_iter().multiunzip();
        let (index, unclaimed) = index.map_or_else(|obstacle| (None, Some(obstacle)), |claim| (claim, None));
        let unshared = document.state.is_none().then(|| ImageObstacle::Unshared { backend: document.backend.clone() });
        let mut obstacles = unshared.into_iter().chain(unclaimed).chain(unread).chain(hindered.into_iter().flatten()).collect::<Vec<_>>();

        let declared = document.environments.iter().flat_map(|named| {
            let view = View::new(document, named);
            let images = view.repository().map(|repository| (repository.to_string(), Use { named: Some(named), holds_images: true, .. }));
            images.into_iter().chain(view.build_cache().map(|repository| (repository.to_string(), Use { named: Some(named), caches: Some(BTreeSet::new()), .. })))
        });
        let uses = declared.chain(recorded.into_iter().flatten()).chain(declared_images(document));
        let uses = grouped::<_, _, Vec<_>>(uses.map(|(repository, used)| (repository, [used])));
        let stored = uses.into_iter().filter(|(_, uses)| uses.iter().any(|used| used.holds_images || used.caches.is_some()));
        let removes = applies && obstacles.is_empty();
        let review = async |(name, uses): (String, Vec<Use<'run>>)| Box::pin(self.review(&name, &uses, removes)).await.map_err(|error| ImageObstacle::unread(name, error));
        let reviewing = self.run.bounded(async || Ok::<_, DeploymentError>(each(stored, self.run.parallel, review).await)).boxed_local();
        let reviewing = index.into_iter().fold(claims.into_iter().flatten().fold(reviewing, while_held), while_held);
        let (repositories, unread): (Vec<_>, Vec<_>) = reviewing.await?.into_iter().partition_result();
        obstacles.extend(unread);

        let is_blocked = obstacles.iter().any(|obstacle| applies || matches!(obstacle, ImageObstacle::Unread { .. }));
        let is_incomplete = repositories.iter().any(|repository| repository.failure.is_some());
        let unresolved = is_blocked.then_some("what needs the images").into_iter().chain(is_incomplete.then_some("removal of images"));
        Ok((ImageReport { backend: document.backend.clone(), applied: applies, repositories, obstacles }, unresolved.map(DeploymentError::unresolved).collect()))
    }

    async fn uses(
        &self,
        store: &ClaimStore,
        environment: Partition,
        holder: Option<&Holder>,
    ) -> Result<(Vec<(String, Use<'run>)>, Option<Claim<Address, Snapshot>>, Vec<ImageObstacle>), ImageObstacle> {
        let (document, unread) = (self.document, |failure| ImageObstacle::unread(&environment, failure));
        let named = environment.declared(document);
        let operator = named.map(|named| self.recorded(named));
        let partition = match &operator {
            Some(operator) => operator.partition().await.map_err(unread)?,
            None => environment.stored_in(store),
        };
        let holder = holder.filter(|_| matches!(environment, Partition::Environment(_)));
        let artifacts = Address::from(Segment::Artifacts);
        let (state, claim, claimed) = match claimed::<Address, Snapshot>(&environment, &partition, Scope::write([&artifacts.operation(), &artifacts]), holder).await {
            Ok(Some(claim)) => (Snapshot::from(claim.found()), Some(claim), None),
            unclaimed => {
                let Inspection { state, claims, .. } = partition.inspect::<Address, Snapshot>().await.map_err(|failure| unread(failure.into()))?;
                let naming = claims.into_iter().find(|(_, scope)| scope.covers(&artifacts) || scope.covers(&artifacts.operation()));
                let naming = naming.map(|(holder, _)| ImageObstacle::Claimed { subject: environment.to_string(), holder: Box::new(holder) });
                (Snapshot::from(&state), None, unclaimed.err().or(naming))
            }
        };
        let archiving = operator.as_ref().filter(|operator| operator.environment.backup.is_some()).and_then(|operator| Some((operator, operator.repository()?)));
        let archived = OptionFuture::from(archiving.map(|(operator, _)| Box::pin(operator.archived_images()))).await.transpose();
        let (archived, unlisted) = archived.map_or_else(|failure| (None, Some(unread(failure.during("read which images its archives need")))), |archived| (archived, None));
        let asking = operator.as_ref().filter(|_| state.archived().next().is_some());
        let jobs = OptionFuture::from(asking.map(|operator| Box::pin(operator.open_jobs(&state, RecordSource::Plan(&state))))).await.unwrap_or(OpenJobs::Unread);

        let because = |owner: Address, reason| ImageNeed { environment: Some(environment.clone()), owner, reason };
        let name = if let Partition::Environment(name) | Partition::Preview(name) = &environment { Some(name) } else { None };
        let apps = named.into_iter().flat_map(|named| View::new(document, named).apps()).map(|app| app.id.name().clone()).chain(state.apps().map(|(app, _)| app.name().clone()));
        let tags = apps.cartesian_product(name).map(|(app, name)| cache_tag(&document.backend, &app, name)).collect::<BTreeSet<_>>();
        let caching = if named.is_none() && state.declared.is_none() { document.environments.iter().collect() } else { named.into_iter().chain(state.declared.as_deref()).collect::<Vec<_>>() };
        let caches = caching.into_iter().filter_map(|declared| Some((View::new(document, declared).build_cache()?.to_string(), Use { named, caches: Some(tags.clone()), .. })));
        let retained = state.retained(&jobs).into_iter().flat_map(|release| {
            let because = because(release.owner.clone(), ImageReason::Release(release.consumers.iter().cloned().collect()));
            let stored = release.contents().and_then(|contents| contents.repository.as_deref()).map(|repository| (repository.to_string(), Use { named, holds_images: true, .. }));
            stored.into_iter().chain(release.references().map(|image| Use::of(image, named, because.clone()))).collect::<Vec<_>>()
        });
        let planned = state.applicable_plans().flat_map(|plan| plan.images.iter().map(move |image| (plan, image)));
        let planned = planned.map(|(SavedPlan { revision, saved, .. }, (app, PlannedImage { repository, capture, image }))| {
            let because = because(Segment::App(app.clone()).into(), ImageReason::Plan { id: revision.id, saved: saved.clone() });
            let image = image.as_ref().map(|digest| repository.as_ref().clone_with_digest(digest.to_string()));
            (repository.to_string(), Use { named, holds_images: true, need: Some(Need { image, capture: Some(capture.clone()), because }), .. })
        });
        let archived = archiving.zip(archived).into_iter().flat_map(|((operator, repository), archived)| {
            archived.into_iter().filter_map(move |ArchivedImage { image, subject, until }| {
                let image = repository.as_ref().clone_with_digest(image.digest()?.to_owned());
                Some(Use::of(image, named, because(Address::from(&operator.environment.id), ImageReason::Archive { subject, until })))
            })
        });
        Ok((caches.chain(retained).chain(planned).chain(archived).collect(), claim, claimed.into_iter().chain(unlisted).collect()))
    }

    async fn review(&self, name: &str, uses: &[Use<'_>], removes: bool) -> Result<RepositoryReport, DeploymentError> {
        let (repository, operator) = (name.parse::<ImageRepository>()?, uses.iter().find_map(|used| used.named).map(|named| self.recorded(named)));
        let (registry, backend) = (operator.as_deref().unwrap_or(self).registry()?, &self.document.backend);
        let (caches, needs) = (uses.iter().filter_map(|used| used.caches.as_ref()).collect::<Vec<_>>(), uses.iter().filter_map(|used| used.need.as_ref()).collect::<Vec<_>>());
        let named = needs.iter().filter_map(|need| need.image.as_ref()).unique_by(|image| image.whole());
        let finding = each(named, self.run.parallel, async |image| Ok::<_, DeploymentError>((image.whole(), registry.find(image).await?)));
        let found = DeploymentError::collected::<_, BTreeMap<_, _>>(finding.await)?;
        let held = found.values().flatten().unique_by(|image| image.digest.to_string()).cloned().collect::<Vec<_>>();
        let keep = Capture::retained(&registry, &held).await?;

        let (label, prefix, platform) = (NAMESPACE.key(WorkloadLabel::Backend), format!("{backend}."), format!("-{}-", Os::Linux));
        let is_ours = |manifest: &StoredManifest| manifest.annotations.get(&label).is_some_and(|owner| owner.as_str() == backend.as_ref());
        let cache_of = |tag: &String| tag.rsplit_once(&platform).map(|(cache, _)| cache.to_owned()).filter(|cache| cache.starts_with(&prefix));
        let is_planned = |tag: &String| needs.iter().filter_map(|need| need.capture.as_ref()).any(|capture| tag.starts_with(capture.digest()));
        let is_outdated = |tag: &String| match cache_of(tag) {
            Some(cache) => !caches.is_empty() && !caches.iter().any(|tags| tags.contains(&cache)),
            None => {
                let digest = tag.strip_prefix(&prefix).and_then(|digest| digest.parse::<Sha256Digest>().ok()).map(Digest::from);
                digest.is_some_and(|digest| database_images().all(|current| current.digest != digest))
            }
        };
        let may_leave = |manifest: &StoredManifest| match manifest.tags.as_slice() {
            _ if is_ours(manifest) && !manifest.tags.iter().any(is_planned) => true,
            [] => !caches.is_empty() && !uses.iter().any(|used| used.holds_images),
            tags => tags.iter().all(is_outdated),
        };
        let removal = registry.removal(repository.as_ref(), &keep, may_leave).await?;

        let is_known = |manifest: &&StoredManifest| is_ours(manifest) || keep.contains(&manifest.digest) || manifest.tags.iter().any(|tag| cache_of(tag).is_some());
        let foreign = removal.refused.iter().filter(|manifest| !is_known(manifest)).count();
        let needed = needs.into_iter().filter_map(|Need { image, capture, because }| {
            let image = image.as_ref().map(Reference::whole);
            let stored = image.as_ref().and_then(|image| found.get(image)?.as_ref()).map(|stored| stored.digest.to_string());
            Some((stored.or(image).or_else(|| Some(format!("the files {}", capture.as_ref()?)))?, [because.clone()]))
        });
        let needed = grouped(needed);
        let absent = found.iter().filter(|(_, stored)| stored.is_none()).map(|(image, _)| image.clone()).collect();
        let unneeded = removal.manifests.iter().map(|manifest| (manifest.digest.to_string(), manifest.tags.clone())).collect();
        let lists_untagged = removal.lists_untagged;
        let (removed, failure) = match OptionFuture::from(removes.then(|| registry.remove(removal))).await {
            None => (Vec::new(), None),
            Some(Ok(removed)) => (removed, None),
            Some(Err(failure)) => (if let RegistryError::Removal { removed, .. } = &failure { removed.clone() } else { Vec::new() }, Some(failure.into())),
        };
        let removed = removed.into_iter().map(|manifest| manifest.digest.to_string()).collect();
        Ok(RepositoryReport { repository, needed, absent, unneeded, removed, foreign, lists_untagged, failure })
    }
}

impl Operator<'_> {
    pub(crate) async fn keep_server_images(&self, instances: &[Instance<Hosting>]) -> Result<(), DeploymentError> {
        let Some(repository) = self.repository().filter(|_| self.environment.backup.is_some()) else { return Ok(()) };
        let (state, registry) = (self.state().await?, self.registry()?);
        let images = instances.iter().filter_map(|instance| state.service_image(instance)).filter(|image| database_images().any(|archived| archived.digest == image.digest));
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

async fn claimed<A: zirbana_state::Address, V: zirbana_state::Value>(
    subject: &Partition,
    partition: &zirbana_state::Partition,
    scope: Scope,
    holder: Option<&Holder>,
) -> Result<Option<Claim<A, V>>, ImageObstacle> {
    let claiming = OptionFuture::from(holder.map(async |holder| partition.claim(scope, holder).await)).await.transpose();
    claiming.map_err(|failure| match failure {
        StateFailure::Held { holder, .. } => ImageObstacle::Claimed { subject: subject.to_string(), holder },
        failure => ImageObstacle::unread(subject, failure.into()),
    })
}

fn while_held<'work, T: 'work, A: zirbana_state::Address, V: zirbana_state::Value>(
    work: LocalBoxFuture<'work, Result<T, DeploymentError>>,
    claim: Claim<A, V>,
) -> LocalBoxFuture<'work, Result<T, DeploymentError>> {
    claim.during(async |claim| claim.while_held(work).await).boxed_local()
}

fn declared_images(document: &Document) -> impl Iterator<Item = (String, Use<'_>)> {
    let apps = document.apps.iter().flat_map(|app| {
        let images = match &app.source {
            Source::Image(source) => vec![&source.reference],
            Source::Dockerfile(source) => source.contexts.values().filter_map(BuildContext::try_as_image_ref).collect(),
            Source::Base(_) | Source::Files(_) => app.source.base().and_then(|base| base.package().images.as_ref()).map_or_default(|images| vec![&images.builder, &images.runtime]),
        };
        images.into_iter().map(move |image| (None, Address::from(&app.id), &image.reference))
    });
    let containers = document.environments.iter().flat_map(|named| named.containers.iter().map(move |container| (Some(named), Address::from(&container.id), container.image.as_ref())));
    apps.chain(containers).map(|(named, owner, image)| {
        let environment = named.map(|named| Partition::Environment(named.id.name().clone()));
        Use::of(image.clone(), named, ImageNeed { environment, owner, reason: ImageReason::Definition })
    })
}
