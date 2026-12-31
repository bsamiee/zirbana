#![feature(array_try_map, default_field_values, nonpoison_mutex, sync_nonpoison, type_changing_struct_update)]

use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, cmp::Reverse, error::Error, fmt, future::pending, future::ready, iter, num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, nonpoison::Mutex};
use std::{io, path::PathBuf, time::SystemTime};

use async_trait::async_trait;
use futures::stream::{self, BoxStream};
use futures::{FutureExt, StreamExt, TryStreamExt};
use jiff::Timestamp;
use object_store::{
    Attribute, CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart,
};
use object_store::{memory::InMemory, path::Path};
use percent_encoding::percent_decode_str;
use proptest::{prelude::prop_assert_eq, property_test};
use rstest::rstest;
use tempfile::NamedTempFile;
use tokio::time::{Instant, sleep, timeout};
use url::form_urlencoded;
use uuid::Uuid;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_accounts_tests::{Bytes, Request};
use zirbana_backup::{
    Archive, ArchiveId, Capture, Defect, Expiry, Extent, InvalidArchiveId, Need, Objects, Policy, Problem, Proof, Repository, RepositoryError, RetainedArchive, Selection, Store, Subject, Terms,
    Unread, Versions,
};
use zirbana_backup_tests::{Archives, a_cut_backup_keeps_what_it_reports, a_store_keeps_what_a_backup_reports, contents, file, prune, prune_by, read, subject};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    List,
    Delete,
}

#[derive(Debug)]
struct Arrivals {
    began: Instant,
    times: Mutex<BTreeMap<Path, SystemTime>>,
}

impl Arrivals {
    fn new(times: BTreeMap<Path, SystemTime>) -> Arc<Self> { Arc::new(Self { began: Instant::now(), times: Mutex::new(times) }) }
}

#[derive(Debug, Default)]
struct Uploads {
    begun: AtomicUsize,
    ended: AtomicUsize,
}

#[derive(Debug, Clone)]
struct FaultyStore {
    objects: Arc<InMemory>,
    point: Arc<Failpoint>,
    refused: Option<(Access, Path)>,
    arrivals: Option<Arc<Arrivals>>,
    listed: Option<Arc<InMemory>>,
    uploads: Arc<Uploads>,
}

impl FaultyStore {
    fn over(objects: &Arc<InMemory>) -> Self { Self { objects: Arc::clone(objects), point: Failpoint::off(), refused: None, arrivals: None, listed: None, uploads: Arc::default() } }

    fn timed() -> Self { Self { arrivals: Some(Arrivals::new(BTreeMap::new())), ..Self::over(&Arc::default()) } }

    fn repository(self) -> Repository { Repository::new(archive_store(self), "production") }

    fn admit(&self, access: Access, path: &Path) -> Result<()> {
        let is_refused = self.refused.as_ref().is_some_and(|(refused, within)| *refused == access && path.prefix_matches(within));
        (!is_refused).ok_or_else(|| object_store::Error::PermissionDenied { path: path.to_string(), source: "access denied".into() })
    }
}

impl fmt::Display for FaultyStore {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.point.fmt(out) }
}

fn connection_reset() -> object_store::Error { object_store::Error::Generic { store: "in-memory", source: "connection reset".into() } }

#[async_trait]
impl ObjectStore for FaultyStore {
    async fn put_opts(&self, path: &Path, payload: PutPayload, options: PutOptions) -> Result<PutResult> {
        self.arrivals.as_deref().into_iter().for_each(|Arrivals { began, times }| _ = times.lock().entry(path.clone()).or_insert_with(|| SystemTime::UNIX_EPOCH + began.elapsed()));
        self.point.call(self.objects.put_opts(path, payload, options), connection_reset).await
    }

    async fn put_multipart_opts(&self, path: &Path, options: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        let upload = self.point.call(self.objects.put_multipart_opts(path, options), connection_reset).await?;
        self.uploads.begun.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(FaultyUpload { upload, store: self.clone(), parts: 0 }))
    }

    async fn get_opts(&self, path: &Path, options: GetOptions) -> Result<GetResult> {
        self.admit(Access::Read, path)?;
        self.point.call(self.objects.get_opts(path, options), connection_reset).await
    }

    fn delete_stream(&self, paths: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        let store = self.clone();
        let deleting = paths.and_then(move |path| {
            let store = store.clone();
            async move {
                store.admit(Access::Delete, &path)?;
                store.point.call(store.objects.delete(&path), connection_reset).await.map(|()| path)
            }
        });
        deleting.boxed()
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        match self.admit(Access::List, prefix.unwrap_or(&Path::ROOT)) {
            Err(refusal) => stream::once(ready(Err(refusal))).boxed(),
            Ok(()) => {
                let received = self.arrivals.as_ref().map_or_default(|arrivals| arrivals.times.lock().clone());
                let listed = self.listed.as_ref().unwrap_or(&self.objects).list(prefix);
                listed.map_ok(move |meta| ObjectMeta { last_modified: received.get(&meta.location).map_or(meta.last_modified, |time| (*time).into()), ..meta }).boxed()
            }
        }
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> { self.objects.list_with_delimiter(prefix).await }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> { self.objects.copy_opts(from, to, options).await }
}

#[derive(Debug)]
struct FaultyUpload {
    upload: Box<dyn MultipartUpload>,
    store: FaultyStore,
    parts: usize,
}

#[async_trait]
impl MultipartUpload for FaultyUpload {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        const MOST_PARTS: usize = 10_000;
        self.parts += 1;
        let (is_taken, part, point) = (self.parts <= MOST_PARTS, self.upload.put_part(data), Arc::clone(&self.store.point));
        Box::pin(async move {
            is_taken.ok_or_else(connection_reset)?;
            point.call(part, connection_reset).await
        })
    }

    async fn complete(&mut self) -> Result<PutResult> {
        let completed = self.store.point.call(self.upload.complete(), connection_reset).await?;
        self.store.uploads.ended.fetch_add(1, Ordering::Relaxed);
        Ok(completed)
    }

    async fn abort(&mut self) -> Result<()> {
        self.upload.abort().await?;
        self.store.uploads.ended.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }
}

// --- [ARCHIVES]

fn archive_store(client: impl ObjectStore) -> Store { Store::objects(Objects { client: Arc::new(client), provider: Provider::Google, part_bytes: PART }) }

fn archived(client: impl ObjectStore) -> io::Result<Archives> { Archives::new(archive_store(client)) }

fn through(objects: &Arc<InMemory>, point: &Arc<Failpoint>) -> Repository { FaultyStore { point: Arc::clone(point), ..FaultyStore::over(objects) }.repository() }

fn remaining(archive: &Archive, need: Need) -> RetainedArchive { RetainedArchive { archive: archive.clone(), need } }

async fn proof(storage: &Repository, archive: &Archive) -> Result<Proof, RepositoryError> {
    storage.fetch(archive, NamedTempFile::new()?).await?.rehearse(async |_| Ok(())).await.map(|(_, proof)| proof)
}

async fn prove(storage: &Repository, archive: &Archive) -> Result<(), RepositoryError> { storage.record_rehearsal(proof(storage, archive).await?).await }

async fn kept(orders: &Archives) -> Result<Vec<(u128, Need)>, RepositoryError> {
    Ok(orders.expire().await?.remaining.iter().map(|remaining| (remaining.archive.id.as_u128(), remaining.need)).collect())
}

fn unfinished(folder: &std::path::Path, key: &str, days: u64) -> io::Result<PathBuf> {
    let received = SystemTime::try_from(Timestamp::now() - Duration::from_hours(24 * days)).map_err(io::Error::other)?;
    let stage = folder.join(".unfinished").join(format!("{key}.a1b2c3"));
    fs_err::create_dir_all(&stage)?;
    fs_err::write(stage.join("contents"), b"half")?;
    [stage.join("contents"), stage.clone()].into_iter().try_for_each(|path| fs_err::File::open(path)?.file().set_modified(received))?;
    Ok(stage)
}

// --- [LEASES]

async fn take_turn(storage: &Repository, terms: Terms) -> Result<(), RepositoryError> { storage.leased(&subject("orders"), terms, async || Ok(())).await }

async fn hang(storage: &Repository, terms: Terms) -> Result<(), RepositoryError> { storage.leased(&subject("orders"), terms, async || pending().await).await }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CAPTURE]

#[rstest]
#[case::memory(|_: &std::path::Path| archive_store(InMemory::new()))]
#[case::folder(|folder: &std::path::Path| Store::folder(folder.join("archives")))]
#[tokio::test]
async fn a_store_keeps_first_contents_and_refuses_a_lock_it_cannot_keep(#[case] open: fn(&std::path::Path) -> Store) -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let store = open(folder.path());
    a_store_keeps_what_a_backup_reports(store.clone(), b"archive").await?;
    let orders = Archives::new(store)?;
    assert!(!orders.has_object_lock().await?, "{orders:?} locks single archives");
    let refused = orders.save(Capture { retain_until: Some(Timestamp::now()), ..orders.capture(1) }).await;
    assert_matches!(refused, Err(RepositoryError::Storage(ProviderError::Refused { refusal: Refusal::Unsupported(_), .. })));
    assert_eq!(orders.find(&orders.subject, &Uuid::from_u128(1).into()).await?, None, "refused before the upload");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn interrupted_backups_preserve_listed_archives(#[values(Fault::LostRequest, Fault::LostReply, Fault::CrashBefore, Fault::CrashAfter)] fault: Fault) -> Result<(), SweepError<RepositoryError>> {
    let large = contents(200_000);
    sweep(fault, 1, async |point| {
        let objects = Arc::<InMemory>::default();
        let interrupted = archive_store(FaultyStore { point: Arc::clone(point), ..FaultyStore::over(&objects) });
        a_cut_backup_keeps_what_it_reports(point, "production", archive_store(objects), interrupted, &large).await
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn a_canceled_save_leaves_no_unfinished_upload() -> Result<(), Box<dyn Error>> {
    let uploads = Arc::<Uploads>::default();
    Pause::before_each(1, async |pause| {
        let store = FaultyStore { point: Arc::clone(&pause.point), uploads: Arc::clone(&uploads), ..FaultyStore::over(&Arc::default()) };
        let orders = Archives { source: file(&contents(200_000))?, ..archived(store)? };
        match pause.during(orders.save(orders.capture(1))).await {
            Ok(paused) => paused.resume(),
            Err(Unreached { output, .. }) => drop(output?),
        }
        orders.finished().await;
        assert_eq!(uploads.begun.load(Ordering::Relaxed), uploads.ended.load(Ordering::Relaxed), "uploads that began and that ended");
        Ok::<_, RepositoryError>(())
    })
    .await?;
    assert_ne!(uploads.begun.load(Ordering::Relaxed), 0, "no save reached its upload");
    Ok(())
}

#[tokio::test]
async fn an_archive_of_more_parts_than_a_store_takes_is_sent_in_larger_ones() -> Result<(), Box<dyn Error>> {
    let (client, original) = (Arc::new(FaultyStore::over(&Arc::default())), contents(10_001));
    let store = Store::objects(Objects { client, provider: Provider::Google, part_bytes: NonZero::<u64>::MIN });
    let orders = Archives { source: file(&original)?, ..Archives::new(store)? };
    let [saved] = orders.saved([1]).await?;
    assert_eq!(read(&orders, &saved).await?, original, "one byte in each part makes one part too many");
    Ok(())
}

#[tokio::test]
async fn the_settings_of_a_database_fit_into_the_metadata_amazon_takes() -> Result<(), Box<dyn Error>> {
    const MOST_BYTES: usize = 2 << 10;
    let objects = Arc::<InMemory>::default();
    let orders = archived(Arc::clone(&objects))?;
    let settings = (0..80).map(|index| (format!("autovacuum_vacuum_cost_limit_{index}"), format!("{}MB", index * 64))).collect::<BTreeMap<_, _>>();
    let saved = orders.save(Capture { description: &settings, ..orders.capture(1) }).await?;
    let attributes = objects.get(&orders.key(&orders.subject, saved.id).into()).await?.attributes;
    let sizes = attributes.iter().filter_map(|(name, value)| if let Attribute::Metadata(name) = name { Some(name.len() + value.len()) } else { None });
    let bytes = sizes.sum::<usize>();
    assert!(bytes <= MOST_BYTES, "{bytes} bytes of names and values");
    assert_eq!(orders.refresh(&saved).await?.read_description::<BTreeMap<String, String>>()?, settings);
    Ok(())
}

#[tokio::test]
async fn write_only_access_allows_creation_but_cannot_resolve_a_retry() -> Result<(), Box<dyn Error>> {
    let orders = archived(FaultyStore { refused: Some((Access::Read, Path::ROOT)), ..FaultyStore::over(&Arc::default()) })?;
    let [saved] = orders.saved([1]).await?;
    assert_eq!(saved.bytes, orders.source.as_file().metadata()?.len(), "reported size without read access");
    assert_matches!(orders.saved([1]).await, Err(RepositoryError::Storage(_)), "retry requires read access");
    Ok(())
}

#[tokio::test]
async fn a_repeated_save_over_damaged_contents_returns_no_receipt() -> Result<(), Box<dyn Error>> {
    let objects = Arc::<InMemory>::default();
    let orders = archived(Arc::clone(&objects))?;
    let [saved] = orders.saved([1]).await?;
    let key = Path::from(orders.key(&orders.subject, saved.id));
    let attributes = objects.get(&key).await?.attributes;
    objects.put_opts(&key, PutPayload::from_static(b"damaged"), attributes.into()).await?;
    assert_matches!(orders.saved([1]).await, Err(RepositoryError::Archive { problem: Problem::Damaged { actual }, .. }) if actual != saved.sha256);
    Ok(())
}

#[rstest]
#[case::removed(None, Problem::Missing)]
#[case::replaced(Some("changed"), Problem::Conflict)]
#[tokio::test]
async fn a_save_overtaken_by_a_deletion_returns_no_receipt(#[case] replacement: Option<&'static str>, #[case] want: Problem) -> Result<(), Box<dyn Error>> {
    let (objects, uploaded) = (Arc::<InMemory>::default(), Pause::after(0));
    let (orders, writer) = (archived(Arc::clone(&objects))?, through(&objects, &uploaded.point));
    let mut saving = pin!(writer.save(orders.capture(1)));
    let uploaded = uploaded.during(&mut saving).await?;
    orders.remove(&orders.subject, &Uuid::from_u128(1).into()).await?;
    if let Some(text) = replacement {
        let changed = file(text.as_bytes())?;
        orders.save(Capture { file: changed.path(), ..orders.capture(1) }).await?;
    }
    uploaded.resume();
    assert_matches!(saving.await, Err(RepositoryError::Archive { problem, .. }) if problem == want);
    Ok(())
}

// --- [FOLDERS]

#[tokio::test]
async fn a_run_drops_what_a_killed_save_left_in_a_folder() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let orders = Archives::new(Store::folder(folder.path().to_owned()))?;
    let [archive] = orders.saved([1]).await?;
    orders.reserve(&archive, Uuid::new_v4(), Extent::Archive).await?;
    let stages = [(1, 1), (2, 1), (3, 0)].try_map(|(slot, days)| unfinished(folder.path(), &orders.key(&orders.subject, Uuid::from_u128(slot)), days))?;
    let (policy, asked) = (Policy { keep: Duration::MAX, idle: Duration::from_hours(1) }, AtomicUsize::new(0));
    let left = || stages.each_ref().map(|stage| fs_err::exists(stage).ok());
    let refused = prune_by(&orders, &orders.subject, policy, || asked.fetch_add(1, Ordering::Relaxed) == 0, |_| false).await?;
    assert_matches!(refused.findings.as_slice(), [RepositoryError::Unreached { archives, .. }] if archives.is_empty());
    assert_eq!(left(), [Some(true); 3], "a run that lost its claim ends no upload");
    assert_matches!(prune_by(&orders, &orders.subject, policy, || true, |_| false).await?.findings.as_slice(), []);
    assert_eq!(left(), [Some(true), Some(false), Some(true)], "the upload of a reserved archive, of a killed save and of one that runs");
    Ok(())
}

#[tokio::test]
async fn the_next_archive_ends_what_a_killed_save_of_its_subject_left_a_week_ago() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let orders = Archives::new(Store::folder(folder.path().to_owned()))?;
    let (mail, killed, running) = (subject("mail"), Uuid::from_u128(2), Uuid::from_u128(3));
    let stages = [(&orders.subject, killed, 8), (&orders.subject, running, 6), (&mail, killed, 8)].try_map(|(subject, id, days)| unfinished(folder.path(), &orders.key(subject, id), days))?;
    orders.saved([1]).await?;
    assert_eq!(stages.map(|stage| fs_err::exists(stage).ok()), [Some(false), Some(true), Some(true)], "the upload of a killed save, of one that can still run and of another subject");
    Ok(())
}

#[tokio::test]
async fn a_damaged_archive_in_a_folder_is_listed_as_unread() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let orders = Archives::new(Store::folder(folder.path().to_owned()))?;
    let [whole, garbled, emptied] = orders.saved([1, 2, 3]).await?;
    let path = |archive: &Archive, name: &str| folder.path().join(orders.key(&orders.subject, archive.id)).join(name);
    fs_err::write(path(&garbled, "metadata.json"), b"half")?;
    fs_err::remove_file(path(&emptied, "contents"))?;
    let listing = orders.list(Some(&orders.subject), Versions::Current).await?;
    assert_eq!(listing.archives, [whole]);
    assert_eq!(listing.unread.iter().map(|unread| unread.id).collect::<BTreeSet<_>>(), BTreeSet::from([garbled.id, emptied.id]));
    Ok(())
}

// --- [DISCOVERY]

#[property_test]
fn listing_and_removal_match_the_exact_subject(#[strategy = "[a-z0-9 ./=%é-]{1,6}"] service: String, #[strategy = "\\PC{1,6}"] name: String, #[strategy = "[a-z0-9 ./=%é-]{1,3}"] suffix: String) {
    let own = Subject { service: service.clone(), name: name.clone() };
    let others = [Subject { service: format!("{service}{suffix}"), name: name.clone() }, Subject { service, name: format!("{name}{suffix}") }];
    let (listed, left) = block_on(async {
        let objects = Arc::<InMemory>::default();
        let repository = FaultyStore::over(&objects).repository();
        for subject in iter::once(&own).chain(&others) {
            objects.put(&repository.key(subject, Uuid::nil()).into(), PutPayload::new()).await?;
        }
        let listed = repository.list(Some(&own), Versions::Current).await?.unread;
        repository.remove(&own, &Uuid::nil().into()).await?;
        Ok((listed, repository.subjects(Versions::Current).await?))
    })?;
    prop_assert_eq!(listed.iter().map(|unread| &unread.subject).collect::<Vec<_>>(), [&own]);
    prop_assert_eq!(left, BTreeSet::from(others));
}

#[rstest]
#[case::damaged(Some("half"))]
#[case::read_denied(None)]
#[tokio::test]
async fn an_unread_archive_blocks_automatic_selection(#[case] metadata: Option<&'static str>) -> Result<(), Box<dyn Error>> {
    let objects = Arc::<InMemory>::default();
    let orders = archived(Arc::clone(&objects))?;
    let [older, unread] = orders.saved([10, 20]).await?;
    let key = Path::from(orders.key(&orders.subject, unread.id));
    let refused = match metadata {
        Some(text) => {
            let mut attributes = objects.get(&key).await?.attributes;
            attributes.insert(Attribute::Metadata("archive".into()), text.into());
            objects.put_opts(&key, PutPayload::from_static(b"archive"), attributes.into()).await?;
            None
        }
        None => Some((Access::Read, key)),
    };
    let reader = FaultyStore { refused, ..FaultyStore::over(&objects) }.repository();
    let latest = async || reader.select(&orders.subject, &Selection::Latest).await;
    let is_expected = |found: &Unread| found.id == unread.id && matches!(found.defect, Defect::Malformed { .. }) == metadata.is_some();
    assert_matches!(latest().await, Err(RepositoryError::Unread(found)) if is_expected(&found), "the unread archive could be the newest");
    let [fresh] = orders.saved([30]).await?;
    assert_matches!(latest().await, Err(RepositoryError::Unread(found)) if is_expected(&found), "nobody knows when it was captured");
    assert_eq!(reader.select(&orders.subject, &Selection::Exact(ArchiveId::from(&fresh))).await?.as_ref(), Some(&fresh), "explicit archive selection");
    let pruned = prune(&reader, &orders.subject, Duration::ZERO).await?;
    assert_eq!(pruned.expired, [older]);
    assert_matches!(pruned.findings.as_slice(), [RepositoryError::Unread(found)] if is_expected(found), "retention reports unread archives");
    reader.remove(&orders.subject, &unread.id.into()).await?;
    assert_eq!(latest().await?, Some(fresh));
    Ok(())
}

#[tokio::test]
async fn the_latest_archive_is_none_a_restore_set_aside() -> Result<(), Box<dyn Error>> {
    let orders = archived(InMemory::new())?;
    let select = async |text: &str| orders.select(&orders.subject, &text.parse()?).await.map_err(Box::<dyn Error>::from);
    assert_eq!(select("latest").await?, None, "nobody saved one");
    let [backup] = orders.saved([1]).await?;
    let former = orders.save(Capture { expiry: Expiry::At(Timestamp::MAX), ..orders.capture(2) }).await?;
    assert_eq!(select("latest").await?, Some(backup));
    let id = former.id.to_string();
    assert_eq!(select(&id).await?, Some(former), "asked for by its ID");
    assert_matches!(format!("{id}@").parse::<Selection>(), Err(InvalidArchiveId { .. }), "a version left empty selects no current archive");
    Ok(())
}

// --- [RESERVATIONS]

#[rstest]
#[case::archive(Extent::Archive, &[1])]
#[case::subject(Extent::Subject, &[2, 1])]
#[tokio::test]
async fn a_reservation_keeps_its_extent_and_leaves_no_entry_behind(#[case] extent: Extent, #[case] protected: &[u128]) -> Result<(), Box<dyn Error>> {
    let (objects, request) = (Arc::<InMemory>::default(), Uuid::from_u128(9));
    let orders = archived(Arc::clone(&objects))?;
    let [reserved, _, latest] = orders.saved([1, 2, 3]).await?;
    for _ in 0..2 {
        prove(&orders, &latest).await?;
    }
    orders.reserve(&reserved, request, extent).await?;
    let protected = protected.iter().map(|&id| (id, Need::Reserved { request }));
    assert_eq!(kept(&orders).await?, iter::once((3, Need::Recent)).chain(protected).collect::<Vec<_>>(), "archives beside the reservation");
    let refused = orders.remove(&orders.subject, &reserved.id.into()).await;
    assert_matches!(refused, Err(RepositoryError::Archive { id, problem: Problem::Needed(Need::Reserved { request: by }), .. }) if (id, by) == (reserved.id, request));
    orders.release(&orders.subject, request).await?;
    assert_matches!(orders.reserve(&reserved, request, extent).await, Err(RepositoryError::Released { .. }), "a late repetition would protect nothing");
    assert_eq!(orders.expire().await?.remaining, [remaining(&latest, Need::Recent)], "nothing needs the others any more");
    orders.remove(&orders.subject, &latest.id.into()).await?;
    let emptied = orders.expire().await?;
    assert_matches!((emptied.expired.as_slice(), emptied.remaining.as_slice(), emptied.restorable_since), ([], [], None), "every archive is gone");
    let keys = objects.list(None).map_ok(|object| object.location).try_collect::<Vec<_>>().await?;
    assert_matches!(keys.as_slice(), [], "retention clears what finished operations recorded");
    Ok(())
}

#[tokio::test]
async fn an_ended_request_keeps_its_archive_until_the_next_run() -> Result<(), Box<dyn Error>> {
    let (orders, request) = (archived(InMemory::new())?, Uuid::from_u128(9));
    let [older, latest] = orders.saved([1, 2]).await?;
    orders.reserve(&older, request, Extent::Archive).await?;
    for (has_ended, need) in [(false, Need::Reserved { request }), (true, Need::Released { request })] {
        let pruned = prune_by(&orders, &orders.subject, Policy { keep: Duration::ZERO, idle: Duration::MAX }, || true, |asked| has_ended && asked == request).await?;
        assert_eq!((pruned.expired, pruned.remaining), (Vec::new(), vec![remaining(&latest, Need::Recent), remaining(&older, need)]), "of a request that has ended: {has_ended}");
    }
    assert_eq!(orders.expire().await?.expired, [older]);
    Ok(())
}

#[property_test]
fn a_reserved_archive_outlives_concurrent_deletions(schedule: Schedule) {
    let (reserved, deleted, is_present) = block_on(async {
        let objects = Arc::<InMemory>::default();
        let orders = archived(Arc::clone(&objects))?;
        let [archive, _] = orders.saved([1, 2]).await?;
        let selected = ArchiveId::from(&archive);
        let [restore, expiry, operator] = [(); 3].map(|()| through(&objects, &Failpoint::off()));
        let programs = [
            async { restore.reserve(&archive, Uuid::from_u128(9), Extent::Archive).await.is_ok() }.boxed_local(),
            async { prune(&expiry, &orders.subject, Duration::ZERO).await.is_ok_and(|pruned| pruned.expired.contains(&archive)) }.boxed_local(),
            async { operator.remove(&orders.subject, &selected).await.is_ok() }.boxed_local(),
        ];
        let [reserved, deletions @ ..] = <[bool; 3]>::try_from(schedule.run(programs).await).map_err(|outcomes| format!("{outcomes:?}"))?;
        Ok((reserved, deletions.contains(&true), orders.find(&orders.subject, &selected).await?.is_some()))
    })?;
    prop_assert_eq!((reserved && deleted, is_present), (false, !deleted));
}

#[tokio::test]
async fn a_listing_that_lags_admits_neither_a_restore_nor_a_deletion() -> Result<(), Box<dyn Error>> {
    let objects = Arc::<InMemory>::default();
    let orders = archived(Arc::clone(&objects))?;
    let [archive] = orders.saved([1]).await?;
    let lagging = FaultyStore { listed: Some(Arc::new(objects.fork())), ..FaultyStore::over(&objects) }.repository();
    assert_matches!(lagging.reserve(&archive, Uuid::from_u128(9), Extent::Archive).await, Err(RepositoryError::Storage(ProviderError::Unusable { .. })));
    assert_matches!(lagging.remove(&orders.subject, &archive.id.into()).await, Err(RepositoryError::Storage(ProviderError::Unusable { .. })));
    assert_eq!(orders.refresh(&archive).await?, archive);
    Ok(())
}

// --- [LEASES]

#[property_test]
fn leased_work_takes_turns(schedule: Schedule) {
    let (peak, finished) = block_on_paused(async {
        let (store, orders, inside, peak) = (FaultyStore::timed(), subject("orders"), AtomicUsize::new(0), AtomicUsize::new(0));
        let storages = [(); 3].map(|()| store.clone().repository());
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
async fn a_request_that_died_holds_its_subject_for_the_term_it_stated() -> Result<(), Box<dyn Error>> {
    let (store, [long, short]) = (FaultyStore::timed(), [60, 1].map(|minutes| Terms { term: Duration::from_mins(minutes), .. }));
    let [killed, next] = [(); 2].map(|()| store.clone().repository());
    let renewed = timeout(long.term * 6, hang(&killed, long)).await;
    assert!(renewed.is_err(), "ended before it was killed: {renewed:?}");
    sleep(short.term * 2).await;
    assert_matches!(take_turn(&next, short).await, Err(RepositoryError::Leased { .. }), "the next request asks for a shorter term");
    sleep(long.term).await;
    take_turn(&next, short).await?;
    assert_matches!(prune(&next, &subject("orders"), Duration::ZERO).await?.findings.as_slice(), []);
    assert_eq!(store.objects.list(None).try_collect::<Vec<_>>().await?, [], "a run clears the entries of ended leases");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_request_that_stalled_until_others_closed_it_does_no_work() -> Result<(), Box<dyn Error>> {
    let (store, stalling, terms) = (FaultyStore::timed(), Pause::after(0), Terms { .. });
    let [stalled, next] = [Arc::clone(&stalling.point), Failpoint::off()].map(|point| FaultyStore { point, ..store.clone() }.repository());
    let mut late = pin!(take_turn(&stalled, terms));
    let stalling = stalling.during(&mut late).await?;
    sleep(terms.term * 2).await;
    take_turn(&next, terms).await?;
    stalling.resume();
    assert_matches!(late.await, Err(RepositoryError::Lapsed { .. }), "a third request would not see it at work");
    Ok(())
}

#[rstest]
#[case::a_renewal_without_an_answer(Fault::LostRequest, true)]
#[case::a_store_that_stays_silent(Fault::CrashBefore, false)]
#[tokio::test(start_paused = true)]
async fn work_outlives_a_failed_renewal_and_ends_before_its_term(#[case] fault: Fault, #[case] is_finished: bool) {
    let (terms, began) = (Terms { .. }, Instant::now());
    let storage = FaultyStore { point: fault.at(1), ..FaultyStore::timed() }.repository();
    let working = async || {
        sleep(terms.term * 2).await;
        Ok::<_, RepositoryError>(())
    };
    let outcome = storage.leased(&subject("orders"), terms, working).await;
    let is_lapsed = matches!(outcome, Err(RepositoryError::Lapsed { .. }));
    assert_eq!((outcome.is_ok(), is_lapsed, began.elapsed() < terms.term), (is_finished, !is_finished, !is_finished), "{outcome:?} after {:?}", began.elapsed());
}

#[tokio::test(start_paused = true)]
async fn releasing_the_request_of_a_lease_ends_its_work() {
    let (store, terms) = (FaultyStore::timed(), Terms { .. });
    let [worker, operator] = [(); 2].map(|()| store.clone().repository());
    let releasing = async {
        sleep(Duration::from_secs(1)).await;
        let refused = take_turn(&operator, terms).await;
        if let Err(RepositoryError::Leased { request, .. }) = &refused {
            operator.release(&subject("orders"), *request).await?;
        }
        refused
    };
    let (ended, refused) = tokio::join!(timeout(terms.term, hang(&worker, terms)), releasing);
    assert_matches!((ended, refused), (Ok(Err(RepositoryError::Lapsed { source: None, .. })), Err(RepositoryError::Leased { .. })));
}

// --- [DELETION]

#[tokio::test]
async fn an_id_takes_no_archive_while_its_deletion_is_pending() -> Result<(), Box<dyn Error>> {
    let objects = Arc::<InMemory>::default();
    let orders = archived(Arc::clone(&objects))?;
    let changed = Archives { source: file(b"changed")?, ..archived(Arc::clone(&objects))? };
    let (uploading, deleting) = (Pause::before(0), Pause::before(1));
    let [writer, remover] = [&uploading, &deleting].map(|pause| through(&objects, &pause.point));
    let mut replacement = pin!(writer.save(changed.capture(1)));
    let uploading = uploading.during(&mut replacement).await?;
    let [archive] = orders.saved([1]).await?;
    let selected = ArchiveId::from(&archive);
    let mut removal = pin!(remover.remove(&orders.subject, &selected));
    let deleting = deleting.during(&mut removal).await?;
    orders.remove(&orders.subject, &selected).await?;
    assert_matches!(changed.saved([1]).await, Err(RepositoryError::Archive { problem: Problem::Deleting { .. }, .. }), "the first request still owns the key");
    uploading.resume();
    assert_matches!(replacement.await, Err(RepositoryError::Archive { problem: Problem::Deleting { .. }, .. }), "the raced save cannot report success");
    let raced = orders.find(&orders.subject, &selected).await?.ok_or("missing raced archive")?;
    let request = Uuid::new_v4();
    assert_matches!(orders.reserve(&raced, request, Extent::Archive).await, Err(RepositoryError::Archive { problem: Problem::Deleting { .. }, .. }), "the raced copy cannot be reserved");
    orders.release(&orders.subject, request).await?;
    deleting.resume();
    removal.await?;
    let [recovered] = changed.saved([1]).await?;
    orders.reserve(&recovered, Uuid::new_v4(), Extent::Archive).await?;
    assert_eq!(orders.refresh(&recovered).await?, recovered, "the reservation protects the replacement");
    Ok(())
}

#[tokio::test]
async fn a_refused_deletion_is_reported_and_leaves_its_archive_to_a_restore() -> Result<(), Box<dyn Error>> {
    let (objects, damaged) = (Arc::<InMemory>::default(), Uuid::from_u128(3));
    let orders = archived(Arc::clone(&objects))?;
    let [older, _] = orders.saved([1, 2]).await?;
    objects.put(&orders.key(&orders.subject, damaged).into(), PutPayload::from_static(b"half")).await?;
    let pruner = FaultyStore { refused: Some((Access::Delete, Path::ROOT)), ..FaultyStore::over(&objects) }.repository();
    let pruned = prune(&pruner, &orders.subject, Duration::ZERO).await?;
    assert_matches!(
        (pruned.expired.as_slice(), pruned.findings.as_slice()),
        ([], [RepositoryError::Unread(unread), RepositoryError::Overdue { archive, source, .. }])
            if (unread.id, archive) == (damaged, &ArchiveId::from(&older)) && matches!(**source, RepositoryError::Storage(_))
    );
    assert_eq!(pruned.restorable_since, Some(older.captured), "what could not be deleted can still be restored");
    orders.reserve(&older, Uuid::new_v4(), Extent::Archive).await?;
    Ok(())
}

// --- [REHEARSALS]

#[rstest]
#[case::the_newer_proof_is_removed(2, async |orders: &Archives, [_, newer, _]: &[Archive; 3]| orders.remove(&orders.subject, &newer.id.into()).await)]
#[case::the_older_copy_is_proven(0, async |orders: &Archives, [older, ..]: &[Archive; 3]| prove(orders, older).await)]
#[tokio::test]
async fn a_run_deletes_no_copy_that_becomes_the_last_proven_one_meanwhile(
    #[case] proven: usize,
    #[case] rival: impl AsyncFn(&Archives, &[Archive; 3]) -> Result<(), RepositoryError>,
) -> Result<(), Box<dyn Error>> {
    Pause::before_each(1, async |pause| {
        let objects = Arc::<InMemory>::default();
        let orders = archived(Arc::clone(&objects))?;
        let archives = orders.saved([1, 2, 3]).await?;
        for archive in archives.iter().take(proven) {
            prove(&orders, archive).await?;
        }
        let [older, ..] = &archives;
        let point = Arc::clone(&pause.point);
        let pruner = through(&objects, &point);
        let mut run = pin!(prune(&pruner, &orders.subject, Duration::ZERO));
        let paused = pause.during(&mut run).await;
        let was_present = orders.find(&orders.subject, &older.id.into()).await?.is_some();
        let answer = rival(&orders, &archives).await;
        if let Ok(paused) = paused {
            paused.resume();
            assert_matches!(run.await?.findings.as_slice(), [], "{point}");
        }
        assert_matches!(
            (was_present, &answer, kept(&orders).await?.as_slice()),
            (true, Ok(()), [(3, Need::Recent), (1, Need::Proven)])
                | (true, Err(RepositoryError::Archive { problem: Problem::Needed(Need::Reserved { .. }), .. }), [(3, Need::Recent), (2, Need::Proven)])
                | (true, Err(RepositoryError::Archive { problem: Problem::Deleting { .. }, .. }), [(3, Need::Recent)])
                | (false, Ok(()) | Err(RepositoryError::Archive { problem: Problem::Missing, .. }), [(3, Need::Recent)]),
            "whether the older copy was still there, what its rival was told and what the next run keeps at {point}"
        );
        Ok::<_, RepositoryError>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_rehearsal_proves_no_copy_that_a_run_deletes_meanwhile() -> Result<(), Box<dyn Error>> {
    Pause::before_each(1, async |pause| {
        let objects = Arc::<InMemory>::default();
        let orders = archived(Arc::clone(&objects))?;
        let [former, tested, _] = orders.saved([1, 2, 3]).await?;
        prove(&orders, &former).await?;
        let (proof, point) = (proof(&orders, &tested).await?, Arc::clone(&pause.point));
        let prover = through(&objects, &point);
        let mut recording = pin!(prover.record_rehearsal(proof));
        let paused = pause.during(&mut recording).await;
        let deleted = orders.expire().await?.expired.iter().map(|archive| archive.id.as_u128()).collect::<Vec<_>>();
        let answer = match paused {
            Ok(paused) => {
                paused.resume();
                recording.await
            }
            Err(Unreached { output, .. }) => output,
        };
        assert_matches!(
            (&answer, deleted.as_slice(), kept(&orders).await?.as_slice()),
            (Ok(()), [1], [(3, Need::Recent), (2, Need::Proven)]) | (Err(RepositoryError::Archive { problem: Problem::Missing, .. }), [2], [(3, Need::Recent), (1, Need::Proven)]),
            "what the rehearsal of the second archive was told, what the run deleted and what the next one keeps at {point}"
        );
        Ok::<_, RepositoryError>(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn a_replacement_cannot_displace_the_last_rehearsed_copy() -> Result<(), Box<dyn Error>> {
    let objects = Arc::<InMemory>::default();
    let orders = archived(Arc::clone(&objects))?;
    let changed = Archives { source: file(b"changed")?, ..archived(Arc::clone(&objects))? };
    let archives = orders.saved([1, 2, 3]).await?;
    for archive in &archives {
        prove(&orders, archive).await?;
    }
    let [fallback, proven, stale] = archives;
    let repeated = proof(&orders, &stale).await?;
    objects.delete(&orders.key(&orders.subject, stale.id).into()).await?;
    let [replacement, _] = changed.saved([3, 4]).await?;
    assert_matches!(orders.record_rehearsal(repeated).await, Err(RepositoryError::Archive { id, problem: Problem::Conflict, .. }) if id == stale.id);
    assert_eq!(orders.expire().await?.expired, [replacement, fallback]);
    assert_eq!(orders.refresh(&proven).await?, proven);
    Ok(())
}

#[tokio::test]
async fn an_archive_with_an_unfinished_deletion_cannot_displace_the_last_rehearsed_copy() -> Result<(), Box<dyn Error>> {
    let (objects, point, restore) = (Arc::<InMemory>::default(), Fault::CrashAfter.at(0), Uuid::new_v4());
    let orders = archived(Arc::clone(&objects))?;
    let [fallback, abandoned, _] = orders.saved([1, 2, 3]).await?;
    prove(&orders, &fallback).await?;
    prove(&orders, &abandoned).await?;
    assert_matches!(point.run(through(&objects, &point).remove(&orders.subject, &abandoned.id.into())).await, None, "the deletion was announced");
    let refused = orders.reserve(&abandoned, restore, Extent::Archive).await;
    let Err(RepositoryError::Archive { problem: Problem::Deleting { request }, .. }) = refused else { return Err(format!("reserving {} returned {refused:?}", abandoned.id).into()) };
    assert_matches!(orders.expire().await?.expired.as_slice(), []);
    assert_eq!(orders.refresh(&fallback).await?, fallback);
    orders.release(&orders.subject, request).await?;
    orders.reserve(&abandoned, restore, Extent::Archive).await?;
    assert_eq!(orders.expire().await?.expired, [fallback], "the reserved copy is proven again");
    Ok(())
}

#[tokio::test]
async fn only_a_restore_that_worked_proves_its_archive() -> Result<(), Box<dyn Error>> {
    let orders = archived(InMemory::new())?;
    let [proven, broken, latest] = orders.saved([1, 2, 3]).await?;
    let (rehearsal, proof) = orders.fetch(&proven, NamedTempFile::new()?).await?.rehearse(async |copy| fs_err::read(copy.path())).await?;
    assert_eq!(rehearsal.checked, b"archive", "what the restore got");
    orders.record_rehearsal(proof).await?;
    let refused = orders.fetch(&broken, NamedTempFile::new()?).await?.rehearse(async |_| Err::<(), _>("the server refused it")).await;
    assert_eq!(refused.map(drop), Err("the server refused it"));
    let pruned = orders.expire().await?;
    assert_eq!((pruned.expired, pruned.remaining), (vec![broken], vec![remaining(&latest, Need::Recent), remaining(&proven, Need::Proven)]));
    Ok(())
}

// --- [EXPIRY]

#[tokio::test]
async fn an_archive_with_an_open_deletion_expires_no_other() -> Result<(), Box<dyn Error>> {
    let (objects, point) = (Arc::<InMemory>::default(), Fault::CrashAfter.at(0));
    let orders = archived(Arc::clone(&objects))?;
    let [older, newest] = orders.saved([1, 9]).await?;
    assert_matches!(point.run(through(&objects, &point).remove(&orders.subject, &newest.id.into())).await, None, "the deletion was announced");
    assert_matches!(orders.expire().await?.expired.as_slice(), []);
    assert_eq!(orders.refresh(&older).await?, older);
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
    let (objects, damaged) = (Arc::<InMemory>::default(), Uuid::from_u128(100));
    let orders = archived(Arc::clone(&objects))?;
    objects.put(&orders.key(&orders.subject, damaged).into(), PutPayload::from_static(b"half")).await?;
    let saving = stream::iter(iter::zip(0.., captures)).then(async |(id, &(second, expiry))| orders.save(Capture { expiry, id: Uuid::from_u128(id), ..orders.capture(second) }).await);
    let saved = saving.try_collect::<Vec<_>>().await?;
    let received = receipts.iter().filter_map(|&(index, second)| Some((orders.key(&orders.subject, saved.get(index)?.id).into(), SystemTime::UNIX_EPOCH + Duration::from_secs(second)))).collect();
    let pruner = FaultyStore { arrivals: Some(Arrivals::new(received)), ..FaultyStore::over(&objects) }.repository();
    let keep = Duration::from_secs(3);
    let expired = iter::zip(&saved, needs).filter(|(_, need)| need.is_none()).map(|(archive, _)| archive.clone()).collect::<Vec<_>>();
    let mut staying = iter::zip(&saved, needs).filter_map(|(archive, need)| Some(remaining(archive, (*need)?))).collect::<Vec<_>>();
    staying.sort_by_key(|remaining| Reverse(remaining.archive.captured));

    let previews = pruner.preview([&orders.subject], keep).map(|(_, previewed)| previewed).try_collect::<Vec<_>>().await?;
    for pruned in previews.into_iter().chain([prune(&pruner, &orders.subject, keep).await?]) {
        assert_eq!((&pruned.expired, &pruned.remaining, pruned.restorable_since), (&expired, &staying, staying.last().map(|remaining| remaining.archive.captured)));
        assert_matches!(pruned.findings.as_slice(), [RepositoryError::Unread(unread)] if unread.id == damaged);
    }
    let current = pruner.list(Some(&orders.subject), Versions::Current).await?;
    assert_eq!(current.archives, staying.into_iter().map(|remaining| remaining.archive).collect::<Vec<_>>());
    Ok(())
}

#[tokio::test]
async fn a_run_names_what_it_did_not_reach_once_it_is_refused() -> Result<(), Box<dyn Error>> {
    let (orders, request, asked) = (archived(InMemory::new())?, Uuid::from_u128(9), AtomicUsize::new(0));
    let [oldest, reserved, next, latest] = orders.saved([1, 2, 3, 4]).await?;
    orders.reserve(&reserved, request, Extent::Archive).await?;
    let policy = Policy { keep: Duration::ZERO, idle: Duration::MAX };
    let unbegun = prune_by(&orders, &orders.subject, policy, || false, |_| true).await?;
    assert_matches!(unbegun.findings.as_slice(), [RepositoryError::Unreached { subject, archives }] if (subject, archives.len()) == (&orders.subject, 0));
    let pruned = prune_by(&orders, &orders.subject, policy, || asked.fetch_add(1, Ordering::Relaxed) < 2, |_| true).await?;
    assert_matches!(pruned.findings.as_slice(), [RepositoryError::Unreached { archives, .. }] if *archives == [ArchiveId::from(&oldest)]);
    assert_eq!((pruned.expired, pruned.restorable_since), (vec![next], Some(oldest.captured)));
    assert_eq!(pruned.remaining, [remaining(&latest, Need::Recent), remaining(&reserved, Need::Reserved { request })]);
    assert!(orders.is_reserved(&orders.subject, &ArchiveId::from(&reserved)).await?, "nobody released the request of {}", reserved.id);
    assert_eq!(orders.list(Some(&orders.subject), Versions::Current).await?.archives, [latest, reserved, oldest]);
    Ok(())
}

#[tokio::test]
async fn a_subject_that_cannot_be_listed_holds_up_no_other() -> Result<(), Box<dyn Error>> {
    let objects = Arc::<InMemory>::default();
    let mail = Archives { subject: subject("mail"), ..archived(Arc::clone(&objects))? };
    let [older, _] = mail.saved([1, 2]).await?;
    let subjects = [subject("orders"), mail.subject.clone()];
    let [unlisted, _] = subjects.each_ref().map(|subject| Path::from(mail.key(subject, Uuid::nil())).parent());
    let pruner = FaultyStore { refused: unlisted.map(|folder| (Access::List, folder)), ..FaultyStore::over(&objects) }.repository();
    let (admit, has_ended) = (async || true, async |_| false);
    let pruned = pruner.prune(&subjects, Policy { keep: Duration::ZERO, idle: Duration::MAX }, &admit, &has_ended).collect::<Vec<_>>().await;
    assert_matches!(pruned.as_slice(), [(first, Err(RepositoryError::Storage(_))), (second, Ok(emptied))] if [*first, *second] == subjects.each_ref() && emptied.expired.iter().eq([&older]));
    Ok(())
}
