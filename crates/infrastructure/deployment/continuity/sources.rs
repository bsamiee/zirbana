use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::OptionFuture;
use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use oci_spec::distribution::Reference;
use serde::{Deserialize, Serialize};
use serde_with::{As, Same, base64::Base64};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::errors::Site;
use zirbana::quantities;
use zirbana::reference::Address;
use zirbana::resource::Request;
use zirbana_backup::{Archive, Capture, Expiry, Repository, Subject};
use zirbana_docker::ProjectClient;
use zirbana_jobs::postgres::schema::{History, Schema};
use zirbana_placement::services::{Instance, ServicePlacement, ShareKind};
use zirbana_placement::{catalog::postgres_image, postgres};
use zirbana_postgres::docker::{Cleared, Preparation, sanitize};
use zirbana_registry::{Client, PinnedImage};
use zirbana_valkey::Server;

use super::data::{Captured, Contents, declared, sources};
use super::rehearsal::image;
use super::{CreatedArchives, Exclusion, ExclusionReason, lock_end, lost_machine, named, refused, sanitized};
use crate::DeploymentError;
use crate::containers::pinned;
use crate::containers::volumes::records::RecordedVolume;
use crate::host::paths::EngineHome;
use crate::host::{Run, boxed};
use crate::operator::Operator;
use crate::state::work::continuity::{Data, Omission, Selector};
use crate::state::work::duties::ArchiveFolder;
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SOURCES]

#[derive(Serialize, Deserialize)]
pub(crate) struct ArchiveSource {
    pub(super) subject: Subject,
    pub(super) data: Data,
    pub(super) owners: BTreeSet<Address>,
    pub(super) omission: Option<Omission> = None,
    #[serde(with = "As::<BTreeMap<Same, Base64>>")]
    sanitize: BTreeMap<PathBuf, Vec<u8>> = BTreeMap::new(),
    volume: Option<RecordedVolume> = None,
    #[serde(skip)]
    pub(super) image: Option<PinnedImage> = None,
}

impl ArchiveSource {
    pub(super) const fn reads_server(&self) -> bool { self.omission.is_none() || matches!(self.data, Data::Bucket { .. }) }

    pub(super) fn is_in_turn(&self, next: &Self) -> bool { self.omission.is_some() || self.data.owner().is_none() && self.data.instance() == next.data.instance() }

    pub(super) fn scheduled(self, state: &Snapshot) -> Result<Self, DeploymentError> {
        let volume = self.data.volume(state).map(|volume| RecordedVolume::of(state, volume)).transpose()?;
        let owners = if self.omission.is_some() { self.owners } else { BTreeSet::new() };
        Ok(Self { owners, volume, ..self })
    }

    pub(super) fn preparation(&self) -> Preparation {
        let omit = self.omission.as_ref().map_or_default(Omission::tables);
        Preparation { sanitize: self.sanitize.clone(), omit, statements: vec![Schema::default().fork_statement(History::Discard)] }
    }

    pub(super) async fn capture(&self, Place { docker, state, registry }: Place<'_>, originals: &Repository) -> Result<(Captured, Vec<Cleared>), DeploymentError> {
        let Self { data, omission, volume, .. } = self;
        let omits = |name: &[u8]| omission.as_ref().is_some_and(|omission| omission.omits(name));
        if self.reads_server() {
            let opened = match volume {
                Some(volume) => data.open_recorded(docker, EngineHome::System, state, Some(volume)).await?,
                None => data.open(docker, EngineHome::System, state).await?,
            };
            return Ok((opened.capture(omits, drop).await?, Vec::new()));
        }
        let (_, Captured { at, contents, file: archive }) =
            sanitized::read(originals, &data.subject(state)).await?.ok_or_else(|| refused(data, "has no archive that could be sanitized. `backup create` makes one"))?;
        let image = image(docker, &contents, registry).await?;
        let (copy, file) = (File::from_std(archive.reopen()?), NamedTempFile::new()?);
        let mut output = File::from_std(file.reopen()?);
        let (contents, cleared) = match (contents, data) {
            (Contents::Postgres(snapshot), Data::Database(database)) if snapshot.database == database.name => {
                let (snapshot, prepared) = Box::pin(sanitize(docker, &image, copy, &self.preparation(), &mut output)).await?;
                (Contents::Postgres(snapshot), prepared.cleared)
            }
            (Contents::KeyValue(dataset), Data::Keys { namespace, .. }) => {
                let exporting = async |server: Server| Ok::<_, DeploymentError>(server.export_keys(namespace, omits, &mut output).await?);
                dataset.with_server(docker, &image, copy, exporting).await?;
                (Contents::Keys, Vec::new())
            }
            _ => return Err(refused(data, "its archive holds another kind of data or another database")),
        };
        output.flush().await?;
        Ok((Captured { at, contents, file }, cleared))
    }
}

#[derive(Default)]
pub(super) struct Sources {
    pub(super) found: Vec<ArchiveSource>,
    pub(super) unread: Vec<(Address, DeploymentError)>,
    pub(super) excluded: BTreeSet<Exclusion>,
}

impl Sources {
    pub(super) fn whole(self) -> Result<Vec<ArchiveSource>, DeploymentError> { DeploymentError::all(self.unread.into_iter().map(|(owner, error)| error.at(owner))).map(|()| self.found) }
}

// --- [ARCHIVER]

#[derive(Clone, Copy)]
pub(super) struct Place<'run> {
    pub(super) docker: &'run ProjectClient,
    pub(super) state: &'run Snapshot,
    pub(super) registry: (&'run Client, Option<&'run Reference>),
}

pub(super) struct Archiver {
    pub(super) id: Uuid,
    pub(super) originals: Repository,
    pub(super) repository: Repository,
    pub(super) expiry: Expiry,
    pub(super) lock: Option<quantities::Duration>,
}

impl Archiver {
    pub(super) async fn save(&self, subject: &Subject, Captured { at, contents, file }: &Captured) -> Result<Archive, DeploymentError> {
        let capture = Capture { subject, id: self.id, captured: *at, expiry: self.expiry, description: contents, file: file.path(), retain_until: self.lock.map(lock_end), .. };
        Ok(self.repository.save(capture).await?)
    }

    pub(super) async fn each<'source>(
        &self,
        run: &Run,
        sources: &'source [ArchiveSource],
        work: impl AsyncFn(&'source ArchiveSource) -> Result<(Archive, Vec<Cleared>), DeploymentError>,
    ) -> Result<CreatedArchives, DeploymentError> {
        let attributed = async |source: &'source ArchiveSource| {
            let made = DeploymentError::contained(run.bounded(async || work(source).await).await)?;
            let made = made.map(|(archive, cleared)| (archive, source.omission.as_ref().and(source.owners.first()).map(|owner| (owner.clone(), cleared))));
            Ok::<_, DeploymentError>(made.map_err(|error| error.during(format!("archive {}", named(&source.subject)))))
        };
        let lines = stream::iter(sources.chunk_by(ArchiveSource::is_in_turn));
        let working = lines.map(async |line| stream::iter(line).then(async |source| attributed(source).await).try_collect::<Vec<_>>().await);
        let done = boxed(|| working.buffered(run.parallel.get()).try_collect::<Vec<_>>()).await?;
        let (made, failures) = done.into_iter().flatten().partition_result::<Vec<_>, Vec<_>, _, _>();
        let (archives, cleared) = made.into_iter().unzip::<_, _, Vec<_>, Vec<_>>();
        Ok(CreatedArchives { archives, failures, cleared: cleared.into_iter().flatten().collect(), ..CreatedArchives::default() })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Operator<'_> {
    pub(super) async fn sources<'placed, P: ServicePlacement + 'placed>(
        &self,
        folder: ArchiveFolder,
        instances: impl IntoIterator<Item = &'placed Instance<P>, IntoIter: Clone>,
        volumes: impl IntoIterator<Item = Address>,
        state: &Snapshot,
        selector: Option<&Selector>,
    ) -> Sources {
        let lost = lost_machine::Awaited::of(state);
        if folder == ArchiveFolder::Backups {
            let covered = sources(declared(instances, volumes)).into_iter().filter(|(data, _)| data.covered(state) && selector.is_none_or(|selector| selector.selects(data)));
            let (found, excluded) = covered.partition_map(|(data, owners)| match owners.first().filter(|_| lost.includes(&data)) {
                Some(owner) => Either::Right(Exclusion { resource: owner.clone(), instance: data.instance().unwrap_or(self.name()).clone(), reason: ExclusionReason::Awaited }),
                None => Either::Left(ArchiveSource { subject: data.subject(state), data, owners, .. }),
            });
            return Sources { found, unread: Vec::new(), excluded };
        }
        let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (&share.owner, (instance, share)))).collect::<BTreeMap<_, _>>();
        let is_selected = |owner: &Address| selector.is_none_or(|selector| matches!(selector, Selector::Resource(selected) if selected == owner));
        let requests = self.apps().flat_map(|app| app.resources.iter().filter_map(move |(key, request)| Some((request.address(&app.id, key), (app, request, Omission::of(request)?)))));
        let mut sources = Sources::default();
        for (owner, (app, request, omission)) in requests.filter(|(owner, _)| is_selected(owner)).sorted_by(|(one, _), (next, _)| one.cmp(next)) {
            let share = shares.get(&owner).copied();
            let found = match (share.and_then(|(instance, share)| Data::copied(instance, share)), share) {
                (None, None) => Err(ExclusionReason::Endpoint),
                (None, Some(_)) => Err(ExclusionReason::ObjectStorage),
                (Some(data @ Data::Bucket { .. }), _) if lost.includes(&data) => Err(ExclusionReason::Awaited),
                (Some(data), _) if !data.covered(state) => Err(ExclusionReason::Occupied),
                (Some(data), _) => Ok(data),
            };
            let excluded = |reason| Exclusion { resource: owner.clone(), instance: share.map_or(self.name(), |(instance, _)| instance.name()).clone(), reason };
            let data = match found.map_err(excluded) {
                Ok(data) => data,
                Err(excluded) => {
                    _ = sources.excluded.insert(excluded);
                    continue;
                }
            };
            let reading = async {
                let hosted = share.filter(|(instance, _)| instance.hosting.engine().is_none()).and_then(|(_, share)| match &share.kind {
                    ShareKind::Database { extensions, .. } => Some([(share.object(), extensions)]),
                    _ => None,
                });
                let installation = hosted.map(postgres::installation).transpose().map_err(|unusable| refused(&owner, unusable))?;
                Ok::<_, DeploymentError>((self.sanitizer(app, request, &owner).await?, installation.map(|installation| pinned(postgres_image(&installation)))))
            };
            match reading.await {
                Ok((sanitize, image)) => sources.found.push(ArchiveSource { subject: sanitized::subject(&owner), data, owners: [owner].into(), omission: Some(omission), sanitize, image, .. }),
                Err(unread) => sources.unread.push((owner, unread)),
            }
        }
        sources.found.sort_by(|one, next| one.data.cmp(&next.data));
        sources
    }

    async fn sanitizer(&self, app: &App, request: &Request, owner: &Address) -> Result<BTreeMap<PathBuf, Vec<u8>>, DeploymentError> {
        let folder = if let Request::Postgres(declared) = request { app.sanitizer(declared) } else { None };
        let Some(folder) = folder else { return Ok(BTreeMap::new()) };
        let files = Arc::unwrap_or_clone(self.host.read_sql(&folder).await?);
        let site = Site::from(owner.clone()).keys(&["copies", "sanitize"]);
        Ok((!files.is_empty()).then_some(files).ok_or_else(|| site.refuse("names a folder without an `.sql` file, so its rows would be copied as they are"))?)
    }

    pub(super) async fn archive(&self, archiver: &Archiver, source: &ArchiveSource, state: &Snapshot, claim: Option<&Claim>) -> Result<(Archive, Vec<Cleared>), DeploymentError> {
        let (captured, cleared) = match source.data.shared(state) {
            Some((id, _)) => (Box::pin(self.capture_shared(state, id)).await?, Vec::new()),
            None => {
                let (docker, registry) = (source.data.docker(self, state).await?, self.registry()?);
                let place = Place { docker: &docker, state, registry: (&registry, self.repository().map(AsRef::as_ref)) };
                Box::pin(source.capture(place, &archiver.originals)).await?
            }
        };
        OptionFuture::from(claim.map(Claim::require_current)).await.transpose()?;
        Ok((archiver.save(&source.subject, &captured).await?, cleared))
    }
}
