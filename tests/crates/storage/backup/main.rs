#![feature(default_field_values, nonpoison_mutex, sync_nonpoison, type_changing_struct_update)]

use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, cmp::Reverse, error::Error, fmt, future::pending, future::ready, iter, num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, nonpoison::Mutex};
use std::time::SystemTime;

use async_trait::async_trait;
use futures::stream::{self, BoxStream};
use futures::{FutureExt, StreamExt, TryStreamExt};
use jiff::Timestamp;
use object_store::{
    Attribute, CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart,
};
use object_store::{memory::InMemory, path::Path};
use percent_encoding::percent_decode_str;
use proptest::prelude::{prop_assert, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use tempfile::NamedTempFile;
use tokio::time::{Instant, sleep, timeout};
use url::form_urlencoded;
use uuid::Uuid;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_accounts_tests::{Bytes, Request};
use zirbana_backup::{
    Archive, ArchiveId, Capture, Defect, Expiry, Extent, InvalidArchiveId, Need, Objects, Policy, Problem, Proof, Rehearsal, RemainingPoint, Repository, RepositoryError, RestorePoint, Selection,
    Store, Subject, Terms, Unread, Versions,
};
use zirbana_backup_tests::{a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, capture, contents, file, prune, prune_by, read, subject};
use zirbana_faults::{Failpoint, Fault, Pause, Schedule, SweepError, Unreached, block_on, block_on_paused, sweep};

// --- [MODULES] -------------------------------------------------------------------------

mod azure;
mod google;
mod host;

// --- [VALUES] --------------------------------------------------------------------------

const PART: NonZero<u64> = NonZero::new(1 << 16).unwrap();

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [REQUESTS]

fn query(request: &Request<Bytes>) -> HashMap<String, String> { form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes()).into_owned().collect() }

fn object_name(request: &Request<Bytes>) -> String {
    let name = request.uri().path().rsplit_once('/').map_or("", |(_, name)| name);
    percent_decode_str(name).decode_utf8_lossy().into_owned()
}

// --- [OBJECT_STORE]

#[derive(Debug)]
struct FaultyStore {
    objects: Arc<InMemory>,
    point: Arc<Failpoint>,
    can_read: bool = true,
    denied: Option<Path> = None,
    delayed: Option<(String, Arc<Failpoint>)> = None,
    can_delete: bool = true,
    modified: BTreeMap<Path, SystemTime> = BTreeMap::new(),
    arrivals: Option<Arc<Arrivals>> = None,
    listed: Option<Arc<InMemory>> = None,
    unlisted: Option<Path> = None,
    uploads: Option<Arc<Uploads>> = None,
    readers: Option<Arc<Readers>> = None,
}

#[derive(Debug)]
struct Arrivals {
    began: Instant,
    times: Mutex<BTreeMap<Path, SystemTime>>,
}

impl Arrivals {
    fn new() -> Arc<Self> { Arc::new(Self { began: Instant::now(), times: Mutex::default() }) }

    fn note(&self, path: &Path) { self.times.lock().entry(path.clone()).or_insert_with(|| SystemTime::UNIX_EPOCH + self.began.elapsed()); }
}

#[derive(Debug, Default)]
struct Uploads {
    begun: AtomicUsize,
    open: AtomicUsize,
    parts: AtomicUsize,
}

#[derive(Debug, Default)]
struct Readers {
    current: AtomicUsize,
    peak: AtomicUsize,
}

impl fmt::Display for FaultyStore {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.point.fmt(out) }
}

fn point<'point>(undelayed: &'point Arc<Failpoint>, delayed: Option<&'point (String, Arc<Failpoint>)>, path: &Path) -> &'point Arc<Failpoint> {
    delayed.filter(|(prefix, _)| path.as_ref().starts_with(prefix)).map_or(undelayed, |(_, point)| point)
}

fn connection_reset() -> object_store::Error { object_store::Error::Generic { store: "in-memory", source: "connection reset".into() } }

#[async_trait]
impl ObjectStore for FaultyStore {
    async fn put_opts(&self, path: &Path, payload: PutPayload, options: PutOptions) -> Result<PutResult> {
        self.arrivals.iter().for_each(|arrivals| arrivals.note(path));
        point(&self.point, self.delayed.as_ref(), path).call(self.objects.put_opts(path, payload, options), connection_reset).await
    }

    async fn put_multipart_opts(&self, path: &Path, options: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        let upload = self.point.call(self.objects.put_multipart_opts(path, options), connection_reset).await?;
        if let Some(Uploads { begun, open, .. }) = self.uploads.as_deref() {
            begun.fetch_add(1, Ordering::Relaxed);
            open.fetch_add(1, Ordering::Relaxed);
        }
        Ok(Box::new(FaultyUpload { upload, point: Arc::clone(&self.point), uploads: self.uploads.clone() }))
    }

    async fn get_opts(&self, path: &Path, options: GetOptions) -> Result<GetResult> {
        (self.can_read && self.denied.as_ref() != Some(path)).ok_or_else(|| object_store::Error::PermissionDenied { path: path.to_string(), source: "read denied".into() })?;
        if let Some(Readers { current, peak }) = self.readers.as_deref() {
            peak.fetch_max(current.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
            sleep(Duration::from_secs(1)).await;
            current.fetch_sub(1, Ordering::Relaxed);
        }
        self.point.call(self.objects.get_opts(path, options), connection_reset).await
    }

    fn delete_stream(&self, paths: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        let (objects, undelayed, can_delete, delayed) = (Arc::clone(&self.objects), Arc::clone(&self.point), self.can_delete, self.delayed.clone());
        paths
            .and_then(move |path| {
                let (objects, point) = (Arc::clone(&objects), Arc::clone(point(&undelayed, delayed.as_ref(), &path)));
                async move {
                    can_delete.ok_or_else(|| object_store::Error::PermissionDenied { path: path.to_string(), source: "delete denied".into() })?;
                    point.call(objects.delete(&path), connection_reset).await.map(|()| path)
                }
            })
            .boxed()
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        if self.unlisted.as_ref().zip(prefix).is_some_and(|(unlisted, prefix)| prefix.prefix_matches(unlisted)) {
            return stream::once(ready(Err(connection_reset()))).boxed();
        }
        let modified = self.arrivals.as_ref().map_or_else(|| self.modified.clone(), |arrivals| arrivals.times.lock().clone());
        self.listed
            .as_ref()
            .unwrap_or(&self.objects)
            .list(prefix)
            .map_ok(move |meta| ObjectMeta { last_modified: modified.get(&meta.location).map_or(meta.last_modified, |time| (*time).into()), ..meta })
            .boxed()
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> { self.objects.list_with_delimiter(prefix).await }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> { self.objects.copy_opts(from, to, options).await }
}

#[derive(Debug)]
struct FaultyUpload {
    upload: Box<dyn MultipartUpload>,
    point: Arc<Failpoint>,
    uploads: Option<Arc<Uploads>>,
}

impl FaultyUpload {
    fn end(&self) {
        if let Some(uploads) = &self.uploads {
            uploads.open.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[async_trait]
impl MultipartUpload for FaultyUpload {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        if let Some(uploads) = &self.uploads {
            uploads.parts.fetch_add(1, Ordering::Relaxed);
        }
        let (part, point) = (self.upload.put_part(data), Arc::clone(&self.point));
        Box::pin(async move { point.call(part, connection_reset).await })
    }

    async fn complete(&mut self) -> Result<PutResult> { self.point.call(self.upload.complete(), connection_reset).await.inspect(|_| self.end()) }

    async fn abort(&mut self) -> Result<()> { self.upload.abort().await.inspect(|()| self.end()) }
}

// --- [ARCHIVES]

fn archive_store(client: Arc<dyn ObjectStore>) -> Store { Store::objects(Objects { client, provider: Provider::Google, part_bytes: PART }) }

fn repository(client: Arc<dyn ObjectStore>) -> Repository { Repository::new(archive_store(client), "production") }

fn through(objects: &Arc<InMemory>, point: &Arc<Failpoint>) -> Repository { repository(Arc::new(FaultyStore { objects: Arc::clone(objects), point: Arc::clone(point), .. })) }

fn delaying(objects: &Arc<InMemory>, prefix: String, point: &Arc<Failpoint>) -> Repository {
    repository(Arc::new(FaultyStore { objects: Arc::clone(objects), point: Failpoint::off(), delayed: Some((prefix, Arc::clone(point))), .. }))
}

fn leasing(objects: &Arc<InMemory>, arrivals: &Arc<Arrivals>, point: Arc<Failpoint>) -> Repository {
    repository(Arc::new(FaultyStore { objects: Arc::clone(objects), point, arrivals: Some(Arc::clone(arrivals)), .. }))
}

fn scheduled<'file>(orders: &'file Subject, slot: u64, file: &'file std::path::Path) -> Capture<'file, str> {
    Capture { captured: Timestamp::UNIX_EPOCH + Duration::from_secs(slot), ..capture(orders, Uuid::from_u128(slot.into()), file) }
}

fn ids<'archive>(archives: impl IntoIterator<Item = &'archive Archive>) -> Vec<Uuid> { archives.into_iter().map(|archive| archive.id).collect() }

fn remaining(archive: &Archive, need: Need) -> RemainingPoint<Need> { RemainingPoint { point: archive.into(), need } }

async fn proof(storage: &Repository, archive: &Archive) -> Result<Proof, RepositoryError> {
    storage.fetch(archive, NamedTempFile::new()?).await?.rehearse(async |_| Ok(())).await.map(|(_, proof)| proof)
}

async fn prove(storage: &Repository, archive: &Archive) -> Result<(), RepositoryError> { storage.record_rehearsal(proof(storage, archive).await?).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CAPTURE]

#[rstest]
#[tokio::test]
async fn interrupted_backups_preserve_listed_archives(#[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault) -> Result<(), SweepError<RepositoryError>> {
    let large = contents(200_000);
    sweep(fault, 1, async |point| {
        let objects = Arc::new(InMemory::new());
        let interrupted = archive_store(Arc::new(FaultyStore { objects: Arc::clone(&objects), point: Arc::clone(point), .. }));
        a_cut_backup_keeps_what_it_reports(point, "production", archive_store(objects), interrupted, &large).await
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn archive_ids_preserve_the_first_capture() -> Result<(), RepositoryError> { an_archive_keeps_its_first_contents("production", archive_store(Arc::new(InMemory::new()))).await }

#[tokio::test]
async fn a_folder_keeps_archives_and_drops_what_a_killed_save_left() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let store = Store::folder(folder.path().join("archives"));
    an_archive_keeps_its_first_contents("first", store.clone()).await?;
    a_cut_backup_keeps_what_it_reports(&Failpoint::off(), "kept", store.clone(), store.clone(), b"archive").await?;

    let (repository, orders, source, [killed, running, reserved]) = (Repository::new(store, "open"), subject("orders"), file(b"archive")?, [1, 2, 3].map(Uuid::from_u128));
    let archive = repository.save(capture(&orders, reserved, source.path())).await?;
    repository.reserve(&archive, Uuid::new_v4(), Extent::Archive).await?;
    let staging = |id: Uuid| folder.path().join("archives/.unfinished").join(format!("{}.a1b2c3", repository.key(&orders, id)));
    for id in [killed, running, reserved] {
        fs_err::create_dir_all(staging(id))?;
        fs_err::write(staging(id).join("contents"), b"half")?;
    }
    for path in [killed, reserved].map(staging).into_iter().flat_map(|stage| [stage.join("contents"), stage]) {
        fs_err::File::open(path)?.file().set_modified(SystemTime::UNIX_EPOCH)?;
    }
    let (policy, asked) = (Policy { keep: Duration::MAX, idle: Duration::from_hours(1) }, AtomicUsize::new(0));
    let uploads = || [killed, running, reserved].map(|id| fs_err::exists(staging(id)).ok());
    let refused = prune_by(&repository, &orders, policy, || asked.fetch_add(1, Ordering::Relaxed) == 0, |_| false).await?;
    assert_matches!(refused.findings.as_slice(), [RepositoryError::Unreached { archives, .. }] if archives.is_empty());
    assert_eq!(uploads(), [Some(true); 3], "a run that lost its claim ends no upload");
    assert_matches!(prune_by(&repository, &orders, policy, || true, |_| false).await?.findings.as_slice(), []);
    assert_eq!(uploads(), [Some(false), Some(true), Some(true)], "a reservation keeps the upload of its archive");
    Ok(())
}

#[tokio::test]
async fn a_damaged_archive_in_a_folder_is_listed_as_unread() -> Result<(), Box<dyn Error>> {
    let (folder, orders, source) = (tempfile::tempdir()?, subject("orders"), file(b"archive")?);
    let repository = Repository::new(Store::folder(folder.path().to_owned()), "production");
    let [whole, garbled, emptied] = [1, 2, 3].map(Uuid::from_u128);
    for id in [whole, garbled, emptied] {
        repository.save(capture(&orders, id, source.path())).await?;
    }
    let path = |id, name: &str| folder.path().join(repository.key(&orders, id)).join(name);
    fs_err::write(path(garbled, "metadata.json"), b"half")?;
    fs_err::remove_file(path(emptied, "contents"))?;
    let listing = repository.list(Some(&orders), Versions::Current).await?;
    assert_eq!(ids(&listing.archives), [whole]);
    assert_eq!(listing.unread.iter().map(|unread| (unread.id, matches!(unread.defect, Defect::Malformed { .. }))).collect::<BTreeSet<_>>(), BTreeSet::from([(garbled, true), (emptied, true)]));
    Ok(())
}

#[tokio::test]
async fn a_canceled_save_leaves_no_unfinished_upload() -> Result<(), Box<dyn Error>> {
    let (orders, source, uploads) = (subject("orders"), file(&contents(200_000))?, Arc::<Uploads>::default());
    Pause::before_each(1, async |pause| {
        let store = FaultyStore { objects: Arc::default(), point: Arc::clone(&pause.point), uploads: Some(Arc::clone(&uploads)), .. };
        let writer = repository(Arc::new(store));
        match pause.during(writer.save(capture(&orders, Uuid::nil(), source.path()))).await {
            Ok(paused) => paused.resume(),
            Err(Unreached { output, .. }) => drop(output?),
        }
        writer.finished().await;
        assert_eq!(uploads.open.load(Ordering::Relaxed), 0, "uploads without an end");
        Ok::<_, RepositoryError>(())
    })
    .await?;
    assert_ne!(uploads.begun.load(Ordering::Relaxed), 0, "no save reached its upload");
    Ok(())
}

#[tokio::test]
async fn an_archive_of_more_parts_than_a_store_takes_is_sent_in_larger_ones() -> Result<(), Box<dyn Error>> {
    let (orders, original, uploads) = (subject("orders"), contents(10_001), Arc::<Uploads>::default());
    let client = Arc::new(FaultyStore { objects: Arc::default(), point: Failpoint::off(), uploads: Some(Arc::clone(&uploads)), .. });
    let repository = Repository::new(Store::objects(Objects { client, provider: Provider::Google, part_bytes: NonZero::<u64>::MIN }), "production");
    let saved = repository.save(capture(&orders, Uuid::nil(), file(&original)?.path())).await?;
    assert_eq!((uploads.parts.load(Ordering::Relaxed), read(&repository, &saved).await?), (5_001, original), "10,001 bytes in parts of one byte, of which a store takes 10,000");
    Ok(())
}

#[tokio::test]
async fn a_lock_is_refused_before_the_upload_where_the_store_keeps_none() -> Result<(), Box<dyn Error>> {
    let (folder, orders, source) = (tempfile::tempdir()?, subject("orders"), file(b"archive")?);
    for store in [Store::folder(folder.path().to_owned()), archive_store(Arc::new(InMemory::new()))] {
        let repository = Repository::new(store, "production");
        assert!(!repository.has_object_lock().await?, "{repository:?} locks single archives");
        let refused = repository.save(Capture { retain_until: Some(Timestamp::now()), ..capture(&orders, Uuid::nil(), source.path()) }).await;
        assert_matches!(refused, Err(RepositoryError::Storage(ProviderError::Refused { refusal: Refusal::Unsupported(_), .. })), "{repository:?}");
        assert_eq!(repository.find(&orders, &Uuid::nil().into()).await?, None, "{repository:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_repeated_save_over_damaged_contents_returns_no_receipt() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let repository = repository(objects.clone());
    let saved = repository.save(capture(&orders, Uuid::nil(), source.path())).await?;
    let key = Path::from(repository.key(&orders, Uuid::nil()));
    let attributes = objects.get(&key).await?.attributes;
    objects.put_opts(&key, PutPayload::from_static(b"damaged"), attributes.into()).await?;
    let repeated = repository.save(capture(&orders, Uuid::nil(), source.path())).await;
    assert_matches!(repeated, Err(RepositoryError::Archive { problem: Problem::Damaged { actual }, .. }) if actual != saved.sha256);
    Ok(())
}

#[property_test]
fn descriptions_round_trip_as_printable_ascii(description: String) {
    let (sent, archive) = block_on(async {
        let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let repository = repository(objects.clone());
        repository.save(Capture { description: &description, ..capture(&orders, Uuid::nil(), source.path()) }).await?;
        let sent = objects.get(&repository.key(&orders, Uuid::nil()).into()).await?.attributes.iter().map(|(_, value)| value.to_string()).collect::<String>();
        Ok((sent, repository.find(&orders, &Uuid::nil().into()).await?.ok_or("missing archive")?))
    })?;
    prop_assert!(sent.bytes().all(|byte| matches!(byte, b' '..=b'~')), "{sent}");
    prop_assert_eq!(archive.read_description().ok(), Some(description));
}

#[tokio::test]
async fn the_settings_of_a_database_fit_into_the_metadata_of_an_archive() -> Result<(), Box<dyn Error>> {
    let (repository, orders, source) = (repository(Arc::new(InMemory::new())), subject("orders"), file(b"archive")?);
    let settings = (0..80).map(|index| (format!("autovacuum_vacuum_cost_limit_{index}"), format!("{}MB", index * 64))).collect::<BTreeMap<_, _>>();
    let saved = repository.save(Capture { description: &settings, ..capture(&orders, Uuid::nil(), source.path()) }).await?;
    assert_eq!(saved.read_description::<BTreeMap<String, String>>()?, settings);
    let misread = saved.read_description::<BTreeMap<String, u64>>();
    assert_matches!(misread, Err(RepositoryError::Description { source, .. }) if source.path().to_string() == "autovacuum_vacuum_cost_limit_0", "text read as a number");
    Ok(())
}

#[tokio::test]
async fn write_only_access_allows_creation_but_cannot_resolve_a_retry() -> Result<(), RepositoryError> {
    let (orders, source) = (subject("orders"), file(b"archive")?);
    let writer = repository(Arc::new(FaultyStore { objects: Arc::default(), point: Failpoint::off(), can_read: false, .. }));
    let save = async || writer.save(capture(&orders, Uuid::nil(), source.path())).await;
    assert_eq!(save().await?.bytes, source.as_file().metadata()?.len(), "reported size without read access");
    assert_matches!(save().await, Err(RepositoryError::Storage(_)), "retry requires read access");
    Ok(())
}

#[rstest]
#[case::removed(None, Problem::Missing)]
#[case::replaced(Some("changed"), Problem::Conflict)]
#[tokio::test]
async fn a_save_overtaken_by_a_deletion_returns_no_receipt(#[case] replacement: Option<&'static str>, #[case] want: Problem) -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let uploaded = Pause::after(0);
    let writer = through(&objects, &uploaded.point);
    let mut saving = pin!(writer.save(scheduled(&orders, 1, source.path())));
    let uploaded = uploaded.during(&mut saving).await?;
    storage.remove(&orders, &Uuid::from_u128(1).into()).await?;
    if let Some(text) = replacement {
        let changed = file(text.as_bytes())?;
        storage.save(scheduled(&orders, 1, changed.path())).await?;
    }
    uploaded.resume();
    assert_matches!(saving.await, Err(RepositoryError::Archive { problem, .. }) if problem == want);
    Ok(())
}

// --- [DISCOVERY]

#[property_test]
fn listing_and_removal_match_the_exact_subject(#[strategy = "[a-z0-9 ./=%é-]{1,6}"] service: String, #[strategy = "\\PC{1,6}"] name: String, #[strategy = "[a-z0-9 ./=%é-]{1,3}"] suffix: String) {
    let own = Subject { service: service.clone(), name: name.clone() };
    let others = [Subject { service: format!("{service}{suffix}"), name: name.clone() }, Subject { service, name: format!("{name}{suffix}") }];
    let (listed, left) = block_on(async {
        let objects = Arc::new(InMemory::new());
        let repository = repository(objects.clone());
        for subject in iter::once(&own).chain(&others) {
            objects.put(&repository.key(subject, Uuid::nil()).into(), PutPayload::new()).await?;
        }
        let listed = repository.list(Some(&own), Versions::Current).await?.unread;
        repository.remove(&own, &Uuid::nil().into()).await?;
        Ok((listed, repository.list(None, Versions::Current).await?.unread))
    })?;
    prop_assert_eq!(listed.iter().map(|unread| &unread.subject).collect::<Vec<_>>(), [&own]);
    prop_assert_eq!(left.iter().map(|unread| &unread.subject).collect::<BTreeSet<_>>(), BTreeSet::from(others.each_ref()));
}

#[rstest]
#[case::damaged(Some("half"))]
#[case::read_denied(None)]
#[tokio::test]
async fn unread_archives_block_automatic_selection_despite_earlier_receipts(#[case] metadata: Option<&'static str>) -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let writer = repository(objects.clone());
    let save = async |slot| writer.save(scheduled(&orders, slot, source.path())).await;
    let (older, unread) = (save(10).await?.id, save(20).await?.id);
    let key = Path::from(writer.key(&orders, unread));
    let denied = match metadata {
        Some(text) => {
            let mut attributes = objects.get(&key).await?.attributes;
            attributes.insert(Attribute::Metadata("archive".into()), text.into());
            objects.put_opts(&key, PutPayload::from_static(b"archive"), attributes.into()).await?;
            None
        }
        None => Some(key.clone()),
    };
    let modified = BTreeMap::from([(key, SystemTime::UNIX_EPOCH + Duration::from_secs(9))]);
    let reader = repository(Arc::new(FaultyStore { objects, point: Failpoint::off(), denied, modified, .. }));
    let is_expected = |unreadable: &Unread| unreadable.id == unread && matches!(unreadable.defect, Defect::Malformed { .. }) == metadata.is_some();
    let list = async || reader.list(Some(&orders), Versions::Current).await;
    let current = list().await?;
    assert_matches!((ids(&current.archives).as_slice(), current.unread.as_slice()), ([id], [unreadable]) if *id == older && is_expected(unreadable), "listing before a newer capture");
    let latest = reader.select(&orders, &Selection::Latest).await;
    assert_matches!(latest, Err(RepositoryError::Unread(unreadable)) if is_expected(&unreadable), "unread archive {unread} could be newest");

    let fresh = save(30).await?;
    assert_matches!(list().await?.latest(|archive| archive.id != older), Err(RepositoryError::Unread(unreadable)) if is_expected(&unreadable));
    assert_eq!(reader.select(&orders, &Selection::Exact(ArchiveId::from(&fresh))).await?.as_ref(), Some(&fresh), "explicit archive selection");
    let pruned = prune(&reader, &orders, Duration::ZERO).await?;
    assert_eq!(pruned.expired.iter().map(|point| point.name.as_str()).collect::<Vec<_>>(), [older.to_string()]);
    assert_matches!(pruned.findings.as_slice(), [RepositoryError::Unread(unreadable)] if is_expected(unreadable), "retention reports unread archives");
    reader.remove(&orders, &unread.into()).await?;
    assert_eq!(list().await?.latest(|archive| archive.id != fresh.id)?, None, "only an excluded capture remains");
    Ok(())
}

#[tokio::test]
async fn the_latest_archive_is_none_a_restore_set_aside() -> Result<(), Box<dyn Error>> {
    let (storage, orders, source) = (repository(Arc::new(InMemory::new())), subject("orders"), file(b"archive")?);
    assert_eq!(storage.select(&orders, &Selection::Latest).await?, None, "nobody saved one");
    let backup = storage.save(scheduled(&orders, 1, source.path())).await?;
    let former = storage.save(Capture { expiry: Expiry::At(Timestamp::MAX), ..scheduled(&orders, 2, source.path()) }).await?;
    assert_eq!(storage.select(&orders, &Selection::Latest).await?, Some(backup));
    assert_eq!(storage.select(&orders, &former.id.to_string().parse()?).await?, Some(former));
    let missing = storage.select(&orders, &Uuid::from_u128(3).to_string().parse()?).await;
    assert_matches!(missing, Err(RepositoryError::Archive { problem: Problem::Missing, .. }));
    Ok(())
}

#[test]
fn an_archive_id_keeps_a_version_with_signs_of_its_own() -> Result<(), InvalidArchiveId> {
    let text = "00000000-0000-0000-0000-000000000001@v1@2";
    let id = ArchiveId { id: Uuid::from_u128(1), version: Some("v1@2".to_owned()) };
    let printed = id.to_string();
    assert_eq!((text.parse::<Selection>()?, printed.as_str()), (Selection::Exact(id), text));
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::version_left_out("00000000-0000-0000-0000-000000000001@")]
#[case::version_alone("@v1")]
#[case::other_word("newest")]
fn text_that_names_no_archive_is_refused(#[case] text: &str) {
    assert_matches!(text.parse::<Selection>(), Err(InvalidArchiveId { .. }), "`{text}`");
}

// --- [RESERVATIONS]

#[tokio::test]
async fn a_released_request_cannot_reserve_again() -> Result<(), RepositoryError> {
    let (storage, orders, source, [released, active]) = (repository(Arc::new(InMemory::new())), subject("orders"), file(b"archive")?, [1, 2].map(Uuid::from_u128));
    let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
    storage.reserve(&archive, released, Extent::Subject).await?;
    storage.release(&orders, released).await?;
    storage.reserve(&archive, active, Extent::Subject).await?;
    assert_matches!(storage.reserve(&archive, released, Extent::Subject).await, Err(RepositoryError::Released { request, .. }) if request == released);
    let refused = storage.remove(&orders, &ArchiveId::from(&archive)).await;
    assert_matches!(refused, Err(RepositoryError::Archive { problem: Problem::Reserved { request }, .. }) if request == active, "the concurrent recovery keeps its reservation");
    Ok(())
}

#[rstest]
#[case::archive(Extent::Archive, &[1])]
#[case::subject(Extent::Subject, &[2, 1])]
#[tokio::test]
async fn a_reservation_keeps_its_extent_and_leaves_no_entry_behind(#[case] extent: Extent, #[case] protected: &[u128]) -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, request) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, Uuid::from_u128(9));
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [reserved, _, latest] = [save(1).await?, save(2).await?, save(3).await?];
    let prune = async || prune(&storage, &orders, Duration::ZERO).await;
    prove(&storage, &latest).await?;
    storage.reserve(&reserved, request, extent).await?;
    let needs = prune().await?.remaining.into_iter().map(|remaining| (remaining.point.name, remaining.need));
    let protected = protected.iter().map(|&id| (Uuid::from_u128(id).to_string(), Need::Reserved { request }));
    assert_eq!(needs.collect::<Vec<_>>(), iter::once((latest.id.to_string(), Need::Recent)).chain(protected).collect::<Vec<_>>(), "archives beside the reservation");
    assert_matches!(storage.remove(&orders, &reserved.id.into()).await, Err(RepositoryError::Archive { id, problem: Problem::Reserved { request: by }, .. }) if (id, by) == (reserved.id, request));
    storage.release(&orders, request).await?;
    assert_eq!(prune().await?.remaining, [remaining(&latest, Need::Recent)], "nothing needs the others any more");
    storage.remove(&orders, &latest.id.into()).await?;
    let emptied = prune().await?;
    assert_matches!((emptied.expired.as_slice(), emptied.remaining.as_slice(), emptied.restorable_since), ([], [], None), "every archive is gone");
    let keys = objects.list(None).map_ok(|object| object.location).try_collect::<Vec<_>>().await?;
    assert_matches!(keys.as_slice(), [], "retention clears what finished operations recorded");
    Ok(())
}

#[tokio::test]
async fn an_ended_request_keeps_its_archive_until_the_next_run() -> Result<(), Box<dyn Error>> {
    let (storage, orders, source, request) = (repository(Arc::new(InMemory::new())), subject("orders"), file(b"archive")?, Uuid::from_u128(9));
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [older, latest] = [save(1).await?, save(2).await?];
    storage.reserve(&older, request, Extent::Archive).await?;
    for (has_ended, need) in [(false, Need::Reserved { request }), (true, Need::Released { request })] {
        let pruned = prune_by(&storage, &orders, Policy { keep: Duration::ZERO, idle: Duration::MAX }, || true, |asked| has_ended && asked == request).await?;
        assert_eq!((pruned.expired, pruned.remaining), (Vec::new(), vec![remaining(&latest, Need::Recent), remaining(&older, need)]), "of a request that has ended: {has_ended}");
    }
    assert_eq!(prune(&storage, &orders, Duration::ZERO).await?.expired, [RestorePoint::from(&older)]);
    Ok(())
}

#[property_test]
fn a_reserved_archive_outlives_concurrent_deletions(schedule: Schedule) {
    let (reserved, removed, is_present) = block_on(async {
        let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let [storage, restore, expiry, operator] = [(); 4].map(|()| through(&objects, &Failpoint::off()));
        let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
        let selected = ArchiveId::from(&archive);
        let outcomes = schedule
            .run([restore.reserve(&archive, Uuid::from_u128(9), Extent::Archive).boxed_local(), expiry.remove(&orders, &selected).boxed_local(), operator.remove(&orders, &selected).boxed_local()])
            .await;
        let [reserved, removed @ ..] = <[_; 3]>::try_from(outcomes).map_err(|outcomes| format!("{outcomes:?}"))?;
        Ok((reserved.is_ok(), removed.iter().any(Result::is_ok), storage.find(&orders, &selected).await?.is_some()))
    })?;
    prop_assert_eq!((reserved && removed, is_present), (false, !removed));
}

#[tokio::test]
async fn a_listing_that_lags_admits_neither_a_restore_nor_a_deletion() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
    let listed = Some(Arc::new(objects.fork()));
    let lagging = repository(Arc::new(FaultyStore { objects, point: Failpoint::off(), listed, .. }));
    assert_matches!(lagging.reserve(&archive, Uuid::from_u128(9), Extent::Archive).await, Err(RepositoryError::Storage(ProviderError::Unusable { .. })));
    assert_matches!(lagging.remove(&orders, &archive.id.into()).await, Err(RepositoryError::Storage(ProviderError::Unusable { .. })));
    assert_eq!(storage.refresh(&archive).await?, archive);
    Ok(())
}

// --- [LEASES]

#[property_test]
fn leased_work_takes_turns(schedule: Schedule) {
    let (peak, finished) = block_on_paused(async {
        let (objects, arrivals, orders) = (Arc::new(InMemory::new()), Arrivals::new(), subject("orders"));
        let (inside, peak) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let storages = [(); 3].map(|()| leasing(&objects, &arrivals, Failpoint::off()));
        let working = async |storage: &Repository| {
            let work = async || {
                peak.fetch_max(inside.fetch_add(1, Ordering::Relaxed) + 1, Ordering::Relaxed);
                sleep(Duration::from_mins(1)).await;
                inside.fetch_sub(1, Ordering::Relaxed);
                Ok::<_, RepositoryError>(())
            };
            storage.leased(&orders, Terms { patience: Duration::from_hours(6), .. }, work).await
        };
        let outcomes = schedule.run(storages.iter().map(|storage| working(storage).boxed_local())).await;
        (peak.load(Ordering::Relaxed), outcomes.iter().filter(|outcome| outcome.is_ok()).count())
    })?;
    prop_assert_eq!((peak, finished), (1, 3));
}

#[tokio::test(start_paused = true)]
async fn a_request_that_died_holds_its_subject_until_its_term_ends() -> Result<(), Box<dyn Error>> {
    let (objects, arrivals, orders, terms) = (Arc::new(InMemory::new()), Arrivals::new(), subject("orders"), Terms { .. });
    let [killed, next] = [(); 2].map(|()| leasing(&objects, &arrivals, Failpoint::off()));
    let renewed = timeout(terms.term * 6, killed.leased(&orders, terms, async || pending::<Result<(), RepositoryError>>().await)).await;
    assert!(renewed.is_err(), "ended before it was killed: {renewed:?}");
    assert_matches!(next.leased(&orders, terms, async || Ok::<_, RepositoryError>(())).await, Err(RepositoryError::Leased { .. }));
    sleep(terms.term).await;
    next.leased(&orders, terms, async || Ok::<_, RepositoryError>(())).await?;
    let pruned = prune(&next, &orders, Duration::ZERO).await?;
    assert!(pruned.findings.is_empty(), "{:?}", pruned.findings);
    assert_eq!(objects.list(None).try_collect::<Vec<_>>().await?, []);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_request_that_stalled_until_others_closed_it_does_no_work() -> Result<(), Box<dyn Error>> {
    let (objects, arrivals, orders, terms) = (Arc::new(InMemory::new()), Arrivals::new(), subject("orders"), Terms { .. });
    let stalling = Pause::after(0);
    let [stalled, next] = [Arc::clone(&stalling.point), Failpoint::off()].map(|point| leasing(&objects, &arrivals, point));
    let mut late = pin!(stalled.leased(&orders, terms, async || Ok::<_, RepositoryError>(())));
    let stalling = stalling.during(&mut late).await?;
    sleep(terms.term * 2).await;
    next.leased(&orders, terms, async || Ok::<_, RepositoryError>(())).await?;
    stalling.resume();
    assert_matches!(late.await, Err(RepositoryError::Lapsed { .. }), "a third request would not see it at work");
    Ok(())
}

#[rstest]
#[case::a_renewal_without_an_answer(Fault::LostRequest, true)]
#[case::a_store_that_stays_silent(Fault::CrashBefore, false)]
#[tokio::test(start_paused = true)]
async fn work_outlives_a_failed_renewal_and_ends_before_its_term(#[case] fault: Fault, #[case] is_finished: bool) {
    let (objects, arrivals, orders, terms) = (Arc::new(InMemory::new()), Arrivals::new(), subject("orders"), Terms { .. });
    let (storage, began) = (leasing(&objects, &arrivals, fault.at(1)), Instant::now());
    let outcome = storage
        .leased(&orders, terms, async || {
            sleep(terms.term * 2).await;
            Ok::<_, RepositoryError>(())
        })
        .await;
    let is_lapsed = matches!(outcome, Err(RepositoryError::Lapsed { .. }));
    assert_eq!((outcome.is_ok(), is_lapsed, began.elapsed() < terms.term), (is_finished, !is_finished, !is_finished), "{outcome:?} after {:?}", began.elapsed());
}

#[tokio::test(start_paused = true)]
async fn releasing_the_request_of_a_lease_ends_its_work() {
    let (objects, arrivals, orders, terms) = (Arc::new(InMemory::new()), Arrivals::new(), subject("orders"), Terms { .. });
    let [worker, operator] = [(); 2].map(|()| leasing(&objects, &arrivals, Failpoint::off()));
    let releasing = async {
        sleep(Duration::from_secs(1)).await;
        let refused = operator.leased(&orders, terms, async || Ok::<_, RepositoryError>(())).await;
        if let Err(RepositoryError::Leased { request, .. }) = &refused {
            operator.release(&orders, *request).await?;
        }
        refused
    };
    let working = timeout(terms.term, worker.leased(&orders, terms, async || pending::<Result<(), RepositoryError>>().await));
    let (ended, refused) = tokio::join!(working, releasing);
    assert_matches!((ended, refused), (Ok(Err(RepositoryError::Lapsed { source: None, .. })), Err(RepositoryError::Leased { .. })));
}

// --- [DELETION]

#[tokio::test]
async fn an_id_takes_no_archive_while_its_deletion_is_pending() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, changed) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, file(b"changed")?);
    let storage = repository(objects.clone());
    let uploading = Pause::before(0);
    let writer = through(&objects, &uploading.point);
    let mut replacement = pin!(writer.save(scheduled(&orders, 1, changed.path())));
    let uploading = uploading.during(&mut replacement).await?;
    let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
    let deleting = Pause::before(0);
    let remover = delaying(&objects, storage.key(&orders, archive.id), &deleting.point);
    let selected = ArchiveId::from(&archive);
    let mut removal = pin!(remover.remove(&orders, &selected));
    let deleting = deleting.during(&mut removal).await?;
    storage.remove(&orders, &archive.id.into()).await?;
    assert_matches!(storage.save(scheduled(&orders, 1, changed.path())).await, Err(RepositoryError::Archive { problem: Problem::Deleting { .. }, .. }), "the first request still owns the key");
    uploading.resume();
    assert_matches!(replacement.await, Err(RepositoryError::Archive { problem: Problem::Deleting { .. }, .. }), "the raced save cannot report success");
    let raced = storage.find(&orders, &selected).await?.ok_or("missing raced archive")?;
    let request = Uuid::new_v4();
    assert_matches!(storage.reserve(&raced, request, Extent::Archive).await, Err(RepositoryError::Archive { problem: Problem::Deleting { .. }, .. }), "the raced copy cannot be reserved");
    storage.release(&orders, request).await?;
    deleting.resume();
    removal.await?;
    let recovered = storage.save(scheduled(&orders, 1, changed.path())).await?;
    storage.reserve(&recovered, Uuid::new_v4(), Extent::Archive).await?;
    assert_eq!(storage.refresh(&recovered).await?, recovered, "the reservation protects the replacement");
    Ok(())
}

#[tokio::test]
async fn an_id_whose_deletion_lost_its_reply_takes_no_new_archive_before_its_release() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
    let point = Fault::CrashAfter.at(0);
    let interrupted = delaying(&objects, storage.key(&orders, archive.id), &point);
    assert_matches!(point.run(interrupted.remove(&orders, &archive.id.into())).await, None, "the delete lost its reply");
    storage.remove(&orders, &archive.id.into()).await?;
    let refused = storage.save(scheduled(&orders, 1, source.path())).await;
    let Err(RepositoryError::Archive { problem: Problem::Deleting { request }, .. }) = refused else { return Err(format!("a new capture under {} returned {refused:?}", archive.id).into()) };
    assert_eq!(storage.find(&orders, &archive.id.into()).await?, None, "the key stays empty");
    storage.release(&orders, request).await?;
    assert_eq!(storage.save(scheduled(&orders, 1, source.path())).await?, archive, "the process of the deletion has ended");
    Ok(())
}

#[tokio::test]
async fn a_refused_deletion_is_reported_and_leaves_its_archive_to_a_restore() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, damaged) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, Uuid::from_u128(3));
    let writer = repository(objects.clone());
    let older = writer.save(scheduled(&orders, 1, source.path())).await?;
    writer.save(scheduled(&orders, 2, source.path())).await?;
    objects.put(&writer.key(&orders, damaged).into(), PutPayload::from_static(b"half")).await?;
    let pruner = repository(Arc::new(FaultyStore { objects, point: Failpoint::off(), can_delete: false, .. }));
    let pruned = prune(&pruner, &orders, Duration::ZERO).await?;
    assert_matches!(
        (pruned.expired.as_slice(), pruned.findings.as_slice()),
        ([], [RepositoryError::Unread(unread), RepositoryError::Overdue { archive, source, .. }])
            if (unread.id, archive) == (damaged, &ArchiveId::from(&older)) && matches!(**source, RepositoryError::Storage(_))
    );
    assert_eq!(pruned.restorable_since, Some(older.captured), "what could not be deleted can still be restored");
    writer.reserve(&older, Uuid::new_v4(), Extent::Archive).await?;
    Ok(())
}

// --- [REHEARSALS]

#[tokio::test]
async fn a_rehearsal_proves_no_archive_that_pruning_is_deleting() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let [older, _] = [storage.save(scheduled(&orders, 1, source.path())).await?, storage.save(scheduled(&orders, 2, source.path())).await?];
    let proof = proof(&storage, &older).await?;
    let deleting = Pause::before(0);
    let pruning = delaying(&objects, storage.key(&orders, older.id), &deleting.point);
    let mut retention = pin!(prune(&pruning, &orders, Duration::ZERO));
    let deleting = deleting.during(&mut retention).await?;
    assert_matches!(storage.record_rehearsal(proof).await, Err(RepositoryError::Archive { id, problem: Problem::Deleting { .. }, .. }) if id == older.id);
    deleting.resume();
    assert_eq!(retention.await?.expired, [RestorePoint::from(&older)]);
    Ok(())
}

#[tokio::test]
async fn a_replacement_cannot_displace_the_last_rehearsed_copy() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, changed) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, file(b"changed")?);
    let storage = repository(objects.clone());
    let save = async |slot, file: &std::path::Path| storage.save(scheduled(&orders, slot, file)).await;
    let [fallback, proven, stale] = [save(1, source.path()).await?, save(2, source.path()).await?, save(3, source.path()).await?];
    for archive in [&fallback, &proven, &stale] {
        prove(&storage, archive).await?;
    }
    let repeated = proof(&storage, &stale).await?;
    objects.delete(&storage.key(&orders, stale.id).into()).await?;
    let replacement = save(3, changed.path()).await?;
    assert_matches!(storage.record_rehearsal(repeated).await, Err(RepositoryError::Archive { id, problem: Problem::Conflict, .. }) if id == stale.id);
    save(4, changed.path()).await?;
    assert_eq!(prune(&storage, &orders, Duration::ZERO).await?.expired, [&replacement, &fallback].map(RestorePoint::from));
    assert_eq!(storage.refresh(&proven).await?, proven);
    Ok(())
}

#[tokio::test]
async fn an_archive_with_an_unfinished_deletion_cannot_displace_the_last_rehearsed_copy() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [fallback, abandoned, _] = [save(1).await?, save(2).await?, save(3).await?];
    prove(&storage, &fallback).await?;
    prove(&storage, &abandoned).await?;
    let point = Fault::CrashAfter.at(0);
    assert_matches!(point.run(through(&objects, &point).remove(&orders, &abandoned.id.into())).await, None, "the deletion was announced");
    let restore = Uuid::new_v4();
    let refused = storage.reserve(&abandoned, restore, Extent::Archive).await;
    let Err(RepositoryError::Archive { problem: Problem::Deleting { request }, .. }) = refused else { return Err(format!("reserving {} returned {refused:?}", abandoned.id).into()) };
    assert_matches!(prune(&storage, &orders, Duration::ZERO).await?.expired.as_slice(), []);
    assert_eq!(storage.refresh(&fallback).await?, fallback);
    storage.release(&orders, request).await?;
    storage.reserve(&abandoned, restore, Extent::Archive).await?;
    assert_eq!(prune(&storage, &orders, Duration::ZERO).await?.expired, [RestorePoint::from(&fallback)], "the reserved copy is proven again");
    Ok(())
}

#[tokio::test]
async fn losing_the_newer_proof_during_pruning_preserves_the_last_rehearsed_copy() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [fallback, proven, _] = [save(1).await?, save(2).await?, save(3).await?];
    prove(&storage, &fallback).await?;
    prove(&storage, &proven).await?;
    let announcing = Pause::before(0);
    let pruning = delaying(&objects, storage.key(&orders, fallback.id).replace(&fallback.id.to_string(), ".journal/"), &announcing.point);
    let mut retention = pin!(prune(&pruning, &orders, Duration::ZERO));
    let announcing = announcing.during(&mut retention).await?;
    storage.remove(&orders, &proven.id.into()).await?;
    announcing.resume();
    let needs = retention.await?.remaining.into_iter().map(|remaining| remaining.need).collect::<Vec<_>>();
    assert_eq!(needs, [Need::Recent, Need::Proven], "the newest archive and the last proven one");
    assert_eq!(storage.refresh(&fallback).await?, fallback);
    Ok(())
}

#[tokio::test]
async fn pruning_reserves_the_newer_proof_until_the_older_delete_returns() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [fallback, proven, _] = [save(1).await?, save(2).await?, save(3).await?];
    prove(&storage, &fallback).await?;
    prove(&storage, &proven).await?;
    let deleting = Pause::before(0);
    let pruning = delaying(&objects, storage.key(&orders, fallback.id), &deleting.point);
    let mut retention = pin!(prune(&pruning, &orders, Duration::ZERO));
    let deleting = deleting.during(&mut retention).await?;
    assert_matches!(storage.remove(&orders, &proven.id.into()).await, Err(RepositoryError::Archive { problem: Problem::Reserved { .. }, .. }), "pruning needs the successor");
    deleting.resume();
    assert_eq!(retention.await?.expired, [RestorePoint::from(&fallback)], "only the older copy expires");
    assert_eq!(storage.refresh(&proven).await?, proven, "the newer rehearsed copy remains");
    Ok(storage.remove(&orders, &proven.id.into()).await?)
}

#[tokio::test]
async fn a_lost_reply_frees_the_newer_proof_once_the_older_copy_is_gone() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [fallback, proven, _] = [save(1).await?, save(2).await?, save(3).await?];
    prove(&storage, &fallback).await?;
    prove(&storage, &proven).await?;
    let point = Fault::CrashAfter.at(0);
    let interrupted = delaying(&objects, storage.key(&orders, fallback.id), &point);
    assert_matches!(point.run(prune(&interrupted, &orders, Duration::ZERO)).await, None, "the older deletion lost its reply");
    storage.remove(&orders, &proven.id.into()).await
}

#[tokio::test]
async fn only_a_restore_that_worked_proves_its_archive() -> Result<(), Box<dyn Error>> {
    let (storage, orders, source) = (repository(Arc::new(InMemory::new())), subject("orders"), file(b"archive")?);
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [proven, broken, latest] = [save(1).await?, save(2).await?, save(3).await?];
    let (rehearsal, proof) = storage.fetch(&proven, NamedTempFile::new()?).await?.rehearse(async |copy| fs_err::read(copy.path())).await?;
    let Rehearsal { subject, name, instant, checked, .. } = rehearsal;
    assert_eq!((&subject, name, instant, checked.as_slice()), (&orders, proven.id.to_string(), proven.captured, b"archive".as_slice()));
    storage.record_rehearsal(proof).await?;
    let refused = storage.fetch(&broken, NamedTempFile::new()?).await?.rehearse(async |_| Err::<(), _>("the server refused it")).await;
    assert_eq!(refused.map(drop), Err("the server refused it"));
    let pruned = prune(&storage, &orders, Duration::ZERO).await?;
    assert_eq!((pruned.expired, pruned.remaining), (vec![RestorePoint::from(&broken)], vec![remaining(&latest, Need::Recent), remaining(&proven, Need::Proven)]));
    Ok(())
}

#[tokio::test]
async fn a_rehearsal_killed_after_any_request_is_repeated_and_leaves_nothing_behind() -> Result<(), SweepError<RepositoryError>> {
    sweep(Fault::CrashAfter, 4, async |point| {
        let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let storage = repository(objects.clone());
        let [tested, latest] = [storage.save(scheduled(&orders, 1, source.path())).await?, storage.save(scheduled(&orders, 2, source.path())).await?];
        let ended = point.run(prove(&through(&objects, point), &tested)).await;
        prove(&storage, &tested).await?;
        assert_eq!(prune(&storage, &orders, Duration::ZERO).await?.remaining, [remaining(&latest, Need::Recent), remaining(&tested, Need::Proven)], "after {ended:?}");
        for archive in [&tested, &latest] {
            storage.remove(&orders, &archive.id.into()).await?;
        }
        assert_matches!(prune(&storage, &orders, Duration::ZERO).await?.findings.as_slice(), []);
        assert_eq!(objects.list(None).count().await, 0, "objects after {ended:?}");
        Ok(())
    })
    .await
    .map(drop)
}

// --- [EXPIRY]

#[tokio::test]
async fn an_archive_with_an_open_deletion_expires_no_other() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let [older, newest] = [storage.save(scheduled(&orders, 1, source.path())).await?, storage.save(scheduled(&orders, 9, source.path())).await?];
    let point = Fault::CrashAfter.at(0);
    assert_matches!(point.run(through(&objects, &point).remove(&orders, &newest.id.into())).await, None, "the deletion was announced");
    assert_matches!(prune(&storage, &orders, Duration::ZERO).await?.expired.as_slice(), []);
    assert_eq!(storage.refresh(&older).await?, older);
    Ok(())
}

#[rstest]
#[case::age_counts_from_the_newest_capture(&[(1, Expiry::Scheduled), (2, Expiry::Scheduled), (5, Expiry::Scheduled)], &[], &[None, Some(Need::Recent), Some(Need::Recent)])]
#[case::a_capture_ahead_of_its_receipt_counts_from_the_receipt(&[(1, Expiry::Scheduled), (3, Expiry::Scheduled), (90, Expiry::Scheduled)], &[(2, 5)], &[None, Some(Need::Recent), Some(Need::Recent)])]
#[case::a_capture_ahead_of_all_receipts_holds_up_no_expiry(&[(90, Expiry::Scheduled), (1, Expiry::Scheduled), (9, Expiry::Scheduled)], &[(0, 1)], &[Some(Need::Recent), None, Some(Need::Recent)])]
#[case::archives_outside_the_schedule_set_no_age(&[(1, Expiry::Scheduled), (90, Expiry::Never)], &[], &[Some(Need::Recent), Some(Need::Requested)])]
#[case::ends_need_no_schedule(&[(1, Expiry::At(Timestamp::UNIX_EPOCH)), (2, Expiry::At(Timestamp::MAX)), (3, Expiry::Never)], &[], &[None, Some(Need::Until(Timestamp::MAX)), Some(Need::Requested)])]
#[tokio::test]
async fn pruning_deletes_what_its_preview_lists(#[case] captures: &[(u64, Expiry)], #[case] receipts: &[(usize, u64)], #[case] needs: &[Option<Need>]) -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, damaged) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, Uuid::from_u128(100));
    let writer = repository(objects.clone());
    objects.put(&writer.key(&orders, damaged).into(), PutPayload::from_static(b"half")).await?;
    let saving =
        stream::iter(iter::zip(0.., captures)).then(async |(id, &(second, expiry))| writer.save(Capture { expiry, id: Uuid::from_u128(id), ..scheduled(&orders, second, source.path()) }).await);
    let saved = saving.try_collect::<Vec<_>>().await?;
    let modified = receipts.iter().filter_map(|&(index, second)| Some((writer.key(&orders, saved.get(index)?.id).into(), SystemTime::UNIX_EPOCH + Duration::from_secs(second)))).collect();
    let pruner = repository(Arc::new(FaultyStore { objects, point: Failpoint::off(), modified, .. }));
    let keep = Duration::from_secs(3);
    let expired = iter::zip(&saved, needs).filter(|(_, need)| need.is_none()).map(|(archive, _)| RestorePoint::from(archive)).collect::<Vec<_>>();
    let mut staying = iter::zip(&saved, needs).filter_map(|(archive, need)| Some(remaining(archive, (*need)?))).collect::<Vec<_>>();
    staying.sort_by_key(|remaining| Reverse(remaining.point.instant));

    let previews = pruner.preview([&orders], keep).map(|(_, previewed)| previewed).try_collect::<Vec<_>>().await?;
    for pruned in previews.into_iter().chain([prune(&pruner, &orders, keep).await?]) {
        assert_eq!((&pruned.expired, &pruned.remaining, pruned.restorable_since), (&expired, &staying, staying.last().map(|remaining| remaining.point.instant)));
        assert_matches!(pruned.findings.as_slice(), [RepositoryError::Unread(unread)] if unread.id == damaged);
    }
    let current = pruner.list(Some(&orders), Versions::Current).await?;
    assert_eq!(current.archives.iter().map(RestorePoint::from).collect::<Vec<_>>(), staying.into_iter().map(|remaining| remaining.point).collect::<Vec<_>>());
    Ok(())
}

#[tokio::test]
async fn a_run_names_what_it_did_not_reach_once_it_is_refused() -> Result<(), Box<dyn Error>> {
    let (storage, orders, source, request) = (repository(Arc::new(InMemory::new())), subject("orders"), file(b"archive")?, Uuid::from_u128(9));
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [oldest, reserved, next, latest] = [save(1).await?, save(2).await?, save(3).await?, save(4).await?];
    storage.reserve(&reserved, request, Extent::Archive).await?;
    let asked = AtomicUsize::new(0);
    let policy = Policy { keep: Duration::ZERO, idle: Duration::MAX };
    let unbegun = prune_by(&storage, &orders, policy, || false, |_| true).await;
    assert_matches!(unbegun, Err(RepositoryError::Unreached { subject, archives }) if (&subject, archives.len()) == (&orders, 0));
    let pruned = prune_by(&storage, &orders, policy, || asked.fetch_add(1, Ordering::Relaxed) < 2, |_| true).await?;
    assert_matches!(pruned.findings.as_slice(), [RepositoryError::Unreached { archives, .. }] if *archives == [ArchiveId::from(&oldest)]);
    assert_eq!((pruned.expired, pruned.restorable_since), (vec![RestorePoint::from(&next)], Some(oldest.captured)));
    assert_eq!(pruned.remaining, [remaining(&latest, Need::Recent), remaining(&reserved, Need::Reserved { request })]);
    assert!(storage.is_reserved(&orders, &ArchiveId::from(&reserved)).await?, "nobody released the request of {}", reserved.id);
    assert_eq!(storage.list(Some(&orders), Versions::Current).await?.archives, [latest, reserved, oldest]);
    Ok(())
}

#[tokio::test]
async fn a_subject_that_cannot_be_listed_holds_up_no_other() -> Result<(), Box<dyn Error>> {
    let (objects, source, subjects) = (Arc::new(InMemory::new()), file(b"archive")?, ["orders", "mail"].map(subject));
    let [orders, mail] = &subjects;
    let storage = repository(objects.clone());
    let older = storage.save(scheduled(mail, 1, source.path())).await?;
    storage.save(scheduled(mail, 2, source.path())).await?;
    let unlisted = Path::from(storage.key(orders, Uuid::nil())).parent();
    let pruner = repository(Arc::new(FaultyStore { objects, point: Failpoint::off(), unlisted, .. }));
    let (admit, has_ended) = (async || true, async |_| false);
    let pruning = pruner.prune(&subjects, Policy { keep: Duration::ZERO, idle: Duration::MAX }, &admit, &has_ended);
    let pruned = pruning.collect::<Vec<_>>().await;
    assert_matches!(pruned.as_slice(), [(first, Err(RepositoryError::Storage(_))), (second, Ok(emptied))] if (*first, *second) == (orders, mail) && emptied.expired == [RestorePoint::from(&older)]);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_run_reads_archives_of_all_subjects_under_one_limit() -> Result<(), Box<dyn Error>> {
    let (objects, source, subjects, readers) = (Arc::new(InMemory::new()), file(b"archive")?, ["orders", "mail"].map(subject), Arc::<Readers>::default());
    let writer = repository(objects.clone());
    for (subject, slot) in subjects.iter().flat_map(|subject| [(subject, 1), (subject, 2), (subject, 3)]) {
        writer.save(scheduled(subject, slot, source.path())).await?;
    }
    let reader = repository(Arc::new(FaultyStore { objects, point: Failpoint::off(), readers: Some(Arc::clone(&readers)), .. })).with_concurrency(NonZero::new(2).ok_or("a limit")?);
    let previews = reader.preview(&subjects, Duration::ZERO).map(|(_, previewed)| previewed.map(|pruned| pruned.expired.len())).try_collect::<Vec<_>>().await?;
    assert_eq!((previews, readers.peak.load(Ordering::Relaxed)), (vec![2, 2], 2), "expired archives of each subject, and the most reads at once");
    Ok(())
}
