use core::future::ready;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use futures::{StreamExt, TryStreamExt, stream};
use itertools::{Either, Itertools};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::{As, Same, base64::Base64};
use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;
use zirbana::app::App;
use zirbana::errors::Site;
use zirbana::quantities::{self, Interval};
use zirbana::reference::Address;
use zirbana::resource::Request;
use zirbana_backup::{Capture, Expiry, Repository, Subject, Versions};
use zirbana_docker::ProjectClient;
use zirbana_jobs::postgres::schema::{History, Schema};
use zirbana_placement::services::{Instance, ServicePlacement};
use zirbana_placement::{catalog::postgres_image, postgres};
use zirbana_postgres::docker::{Cleared, Preparation, sanitize};
use zirbana_registry::PinnedImage;
use zirbana_valkey::Server;

use super::archiving::{self, archived};
use super::data::{Captured, Contents, declared, sources};
use super::rehearsal::image;
use super::{ArchiveAccess, CreatedArchives, Exclusion, ExclusionReason, lock_end, lost_machine, named, sanitized};
use crate::accounts::Accounts;
use crate::containers::pinned;
use crate::containers::volumes::records::RecordedVolume;
use crate::host::paths::EngineHome;
use crate::host::{Run, boxed};
use crate::operator::Operator;
use crate::state::Snapshot;
use crate::state::work::continuity::{Data, Omission, Selector};
use crate::state::work::duties::ArchiveFolder;
use crate::{DeploymentError, during};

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

    pub(super) fn is_made_with(&self, next: &Self) -> bool { self.omission.is_none() || self.image.is_some() && self.data.instance() == next.data.instance() }

    pub(super) fn scheduled(self, state: &Snapshot) -> Result<Self, DeploymentError> {
        let volume = self.data.volume(state).map(|volume| RecordedVolume::of(state, volume, None)).transpose()?;
        let owners = if self.omission.is_some() { self.owners } else { BTreeSet::new() };
        Ok(Self { owners, volume, ..self })
    }

    pub(super) fn preparation(&self) -> Preparation {
        let omit = self.omission.as_ref().map_or_default(Omission::tables);
        Preparation { sanitize: self.sanitize.clone(), omit, statements: vec![Schema::default().fork_statement(History::Discard)] }
    }

    pub(super) async fn capture(&self, docker: &ProjectClient, state: &Snapshot, originals: &Repository) -> Result<(Captured, Vec<Cleared>), DeploymentError> {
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
            sanitized::read(originals, &data.subject(state)).await?.ok_or_else(|| DeploymentError::refused(data, "has no archive that could be sanitized. `backup create` makes one"))?;
        let image = image(docker, &contents).await?;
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
            _ => return Err(DeploymentError::refused(data, "its archive holds another kind of data or another database")),
        };
        output.flush().await?;
        Ok((Captured { at, contents, file }, cleared))
    }
}

pub(super) struct Sources {
    pub(super) found: Vec<ArchiveSource>,
    pub(super) unread: Vec<DeploymentError>,
    pub(super) excluded: BTreeSet<Exclusion>,
}

impl Sources {
    pub(super) fn whole(self) -> Result<Vec<ArchiveSource>, DeploymentError> { DeploymentError::all(self.unread).map(|()| self.found) }
}

// --- [ARCHIVER]

pub(super) struct Archiver {
    id: Uuid,
    pub(super) originals: Repository,
    pub(super) repository: Repository,
    expiry: Expiry,
    lock: Option<quantities::Duration>,
}

impl ArchiveAccess<Accounts> {
    pub(super) async fn with_archiver<T>(
        &self,
        run: &Run,
        folder: ArchiveFolder,
        expiry: Expiry,
        lock: Option<quantities::Duration>,
        work: impl AsyncFnOnce(&Archiver) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let opening = async || Ok::<_, DeploymentError>((self.folder(ArchiveFolder::Backups).await?, self.folder(folder).await?));
        let (originals, repository) = run.bounded(opening).await?;
        let archiver = Archiver { id: Uuid::now_v7(), originals, repository, expiry, lock };
        run.settling(boxed(|| work(&archiver)), archiver.repository.finished()).await
    }
}

impl Archiver {
    pub(super) async fn is_due(&self, run: &Run, sources: &[ArchiveSource], state: &Snapshot, every: Interval) -> Result<bool, DeploymentError> {
        let reading = stream::iter(sources).then(async |ArchiveSource { subject, data, .. }| {
            let listed = run.bounded(async || self.repository.list(Some(subject), Versions::Current).await.map_err(during(format_args!("look for archives of {}", named(subject))))).await?;
            let newest = listed.archives.iter().find(|archive| archive.expiry == Expiry::Scheduled);
            Ok::<_, DeploymentError>(newest.is_none_or(|archive| match data.version(state) {
                Some(version) => !archive.read_description::<Contents>().is_ok_and(|contents| contents.version() == Some(version)),
                None => is_past(archive.captured, every),
            }))
        });
        reading.try_any(ready).await
    }

    pub(super) async fn each<'source>(
        &self,
        run: &Run,
        sources: &'source [ArchiveSource],
        capture: impl AsyncFn(&'source ArchiveSource) -> Result<(Captured, Vec<Cleared>), DeploymentError>,
    ) -> Result<CreatedArchives, DeploymentError> {
        let making = async |source: &'source ArchiveSource| {
            let (Captured { at, contents, file }, cleared) = capture(source).await?;
            let ArchiveSource { subject, owners, omission, .. } = source;
            let captured = Capture { subject, id: self.id, captured: at, expiry: self.expiry, description: &contents, file: file.path(), retain_until: self.lock.map(lock_end), .. };
            Ok::<_, DeploymentError>((self.repository.save(captured).await?, omission.as_ref().and(owners.first()).map(|owner| (owner.clone(), cleared))))
        };
        let attributed = async |source: &'source ArchiveSource| {
            let made = DeploymentError::contained(run.bounded(async || making(source).await).await)?;
            Ok::<_, DeploymentError>(made.map_err(during(format_args!("archive {}", named(&source.subject)))))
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
        match folder {
            ArchiveFolder::Sanitized => return self.sanitized_sources(instances, state, selector).await,
            ArchiveFolder::Continuous => {
                let found = archived(instances).map(Instance::name).map(|name| ArchiveSource {
                    subject: archiving::subject(name.as_ref()),
                    data: Data::Server(name.clone().into()),
                    owners: BTreeSet::new(),
                    ..
                });
                return Sources { found: found.collect(), unread: Vec::new(), excluded: BTreeSet::new() };
            }
            ArchiveFolder::Backups => {}
        }
        let lost = lost_machine::Awaited::of(state);
        let selected = declared(instances, volumes).filter(|declared| selector.is_none_or(|selector| selector.selects(&declared.data)));
        let (found, excluded): (Vec<_>, _) = selected.map(|declared| declared.exclusion(state, &lost, self.name()).map_or(Ok(declared), Err)).partition_result();
        let found = sources(found).into_iter().map(|(data, owners)| ArchiveSource { subject: data.subject(state), data, owners, .. }).collect();
        Sources { found, unread: Vec::new(), excluded }
    }

    async fn sanitized_sources<'placed, P: ServicePlacement + 'placed>(&self, instances: impl IntoIterator<Item = &'placed Instance<P>>, state: &Snapshot, selector: Option<&Selector>) -> Sources {
        let lost = lost_machine::Awaited::of(state);
        let shares = instances.into_iter().flat_map(|instance| instance.shares.iter().map(move |share| (&share.owner, (instance, share)))).collect::<BTreeMap<_, _>>();
        let is_selected = |owner: &Address| selector.is_none_or(|selector| matches!(selector, Selector::Resource(selected) if selected == owner));
        let requests = self.apps().flat_map(|app| app.resources.iter().filter_map(move |(key, request)| Some((request.address(&app.id, key), (app, request, Omission::of(request)?)))));
        let reading = stream::iter(requests.filter(|(owner, _)| is_selected(owner)).sorted_by(|(one, _), (next, _)| one.cmp(next))).then(async |(owner, (app, request, omission))| {
            let share = shares.get(&owner).copied();
            let found = match (share.and_then(|(instance, share)| Data::copied(instance, share)), share) {
                (None, None) => Err(ExclusionReason::Endpoint),
                (None, Some(_)) => Err(ExclusionReason::ObjectStorage),
                (Some(data @ Data::Bucket { .. }), _) if lost.includes(&data) => Err(ExclusionReason::Awaited),
                (Some(data), _) => data.excluded(state).map_or(Ok(data), Err),
            };
            let excluded = |reason| Either::Left(Exclusion { resource: owner.clone(), instance: share.map_or(self.name(), |(instance, _)| instance.name()).clone(), reason });
            let data = found.map_err(excluded)?;
            let preparing = async {
                let hosted = share.filter(|(instance, _)| instance.hosting.engine().is_none()).and_then(|(_, share)| Some([(share.object(), &share.kind.try_as_database_ref()?.extensions)]));
                let installation = hosted.map(postgres::installation).transpose().map_err(|unusable| DeploymentError::refused(&owner, unusable))?;
                Ok::<_, DeploymentError>((self.sanitizer(app, request, &owner).await?, installation.map(|installation| pinned(postgres_image(&installation)))))
            };
            let (sanitize, image) = preparing.await.map_err(|unread: DeploymentError| Either::Right(unread.at(owner.clone())))?;
            Ok::<_, Either<_, _>>(ArchiveSource { subject: sanitized::subject(&owner), data, owners: [owner].into(), omission: Some(omission), sanitize, image, .. })
        });
        let (found, left): (Vec<_>, Vec<_>) = reading.collect::<Vec<_>>().await.into_iter().partition_result();
        let (excluded, unread) = left.into_iter().partition_map(|left| left);
        Sources { found: found.into_iter().sorted_by(|one, next| one.data.cmp(&next.data)).collect(), unread, excluded }
    }

    async fn sanitizer(&self, app: &App, request: &Request, owner: &Address) -> Result<BTreeMap<PathBuf, Vec<u8>>, DeploymentError> {
        let folder = if let Request::Postgres(declared) = request { app.sanitizer(declared) } else { None };
        let Some(folder) = folder else { return Ok(BTreeMap::new()) };
        let files = Arc::unwrap_or_clone(self.host.read_sql(&folder).await?);
        let site = Site::from(owner.clone()).keys(&["copies", "sanitize"]);
        Ok((!files.is_empty()).then_some(files).ok_or_else(|| site.refuse("names a folder without an `.sql` file, so its rows would be copied as they are"))?)
    }

    pub(super) async fn capture(&self, archiver: &Archiver, source: &ArchiveSource, state: &Snapshot) -> Result<(Captured, Vec<Cleared>), DeploymentError> {
        if let Some(id) = source.data.shared(state) {
            return Ok((Box::pin(self.capture_shared(state, id)).await?, Vec::new()));
        }
        let docker = source.data.docker(self, state).await?;
        Box::pin(source.capture(&docker, state, &archiver.originals)).await
    }
}

pub(super) fn is_past(at: Timestamp, every: Interval) -> bool { Timestamp::now().duration_since(at).unsigned_abs() >= Duration::from(quantities::Duration::from(every)) }
