#![feature(default_field_values, type_changing_struct_update)]

use core::{assert_matches, error::Error, fmt, iter, num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, time::SystemTime};

use async_trait::async_trait;
use futures::{FutureExt, StreamExt, TryStreamExt, stream::BoxStream};
use jiff::Timestamp;
use object_store::{
    Attribute, CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart,
};
use object_store::{memory::InMemory, path::Path};
use proptest::prelude::{prop_assert, prop_assert_eq};
use proptest::property_test;
use proptest::sample::Index;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::{Provider, ProviderError};
use zirbana_backup::{Archive, Capture, Defect, Expiry, Extent, Objects, Repository, RepositoryError, Store, Subject, Unread, Versions};
use zirbana_backup_tests::{a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, capture, contents, file, subject};
use zirbana_faults::{Broken, Fault, Line, interleaved, order, overtaken, ran, sweep};

// --- [MODULES] -------------------------------------------------------------------------

mod host;

// --- [VALUES] --------------------------------------------------------------------------

const ONE: NonZero<usize> = NonZero::<usize>::MIN;
const PART: NonZero<u64> = NonZero::new(1 << 16).unwrap();

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [OBJECT_STORE]

#[derive(Debug)]
struct FaultyStore {
    objects: Arc<InMemory>,
    line: Arc<Line>,
    can_read: bool = true,
    denied: Option<Path> = None,
    deleting: Option<(Path, Arc<Line>)> = None,
    can_delete: bool = true,
    modified: BTreeMap<Path, SystemTime> = BTreeMap::new(),
    listed: Option<Arc<InMemory>> = None,
}

impl fmt::Display for FaultyStore {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.line.fmt(out) }
}

fn connection_reset() -> object_store::Error { object_store::Error::Generic { store: "in-memory", source: "connection reset".into() } }

#[async_trait]
impl ObjectStore for FaultyStore {
    async fn put_opts(&self, path: &Path, payload: PutPayload, options: PutOptions) -> Result<PutResult> { self.line.call(self.objects.put_opts(path, payload, options), connection_reset).await }

    async fn put_multipart_opts(&self, path: &Path, options: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        let upload = self.line.call(self.objects.put_multipart_opts(path, options), connection_reset).await?;
        Ok(Box::new(FaultyUpload { upload, line: Arc::clone(&self.line) }))
    }

    async fn get_opts(&self, path: &Path, options: GetOptions) -> Result<GetResult> {
        (self.can_read && self.denied.as_ref() != Some(path)).ok_or_else(|| object_store::Error::PermissionDenied { path: path.to_string(), source: "read denied".into() })?;
        self.line.call(self.objects.get_opts(path, options), connection_reset).await
    }

    fn delete_stream(&self, paths: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        let (objects, line, can_delete, deleting) = (Arc::clone(&self.objects), Arc::clone(&self.line), self.can_delete, self.deleting.clone());
        paths
            .and_then(move |path| {
                let objects = Arc::clone(&objects);
                let line = Arc::clone(deleting.as_ref().filter(|(key, _)| key == &path).map_or(&line, |(_, delayed)| delayed));
                async move {
                    can_delete.ok_or_else(|| object_store::Error::PermissionDenied { path: path.to_string(), source: "delete denied".into() })?;
                    line.call(objects.delete(&path), connection_reset).await.map(|()| path)
                }
            })
            .boxed()
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let modified = self.modified.clone();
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
    line: Arc<Line>,
}

#[async_trait]
impl MultipartUpload for FaultyUpload {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        let (part, line) = (self.upload.put_part(data), Arc::clone(&self.line));
        Box::pin(async move { line.call(part, connection_reset).await })
    }

    async fn complete(&mut self) -> Result<PutResult> { self.line.call(self.upload.complete(), connection_reset).await }

    async fn abort(&mut self) -> Result<()> { self.upload.abort().await }
}

// --- [ARCHIVES]

fn archive_store(client: Arc<dyn ObjectStore>) -> Store { Store::objects(Objects { client, provider: Provider::Google, part_bytes: PART }) }

fn repository(client: Arc<dyn ObjectStore>) -> Repository { Repository::new(archive_store(client), "production/".to_owned()) }

fn through(objects: &Arc<InMemory>, line: &Arc<Line>) -> Repository { repository(Arc::new(FaultyStore { objects: Arc::clone(objects), line: Arc::clone(line), .. })) }

fn deleting_through(objects: &Arc<InMemory>, key: String, line: &Arc<Line>) -> Repository {
    repository(Arc::new(FaultyStore { objects: Arc::clone(objects), line: Arc::new(Line::intact()), deleting: Some((key.into(), Arc::clone(line))), .. }))
}

fn scheduled<'file>(orders: &'file Subject, slot: u64, file: &'file std::path::Path) -> Capture<'file, str> {
    Capture { captured: Timestamp::UNIX_EPOCH + Duration::from_secs(slot), ..capture(orders, Uuid::from_u128(slot.into()), file) }
}

fn ids<'archive>(archives: impl IntoIterator<Item = &'archive Archive>) -> Vec<Uuid> { archives.into_iter().map(|archive| archive.id).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CAPTURE]

#[rstest]
#[tokio::test(start_paused = true)]
async fn interrupted_backups_preserve_listed_archives(#[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault) -> Result<(), Broken<RepositoryError>> {
    let large = contents(200_000);
    sweep(fault, 1, async |line| {
        let objects = Arc::new(InMemory::new());
        let interrupted = archive_store(Arc::new(FaultyStore { objects: Arc::clone(&objects), line: Arc::clone(line), .. }));
        a_cut_backup_keeps_what_it_reports(line, "production/", archive_store(objects), interrupted, &large).await
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn archive_ids_preserve_the_first_capture() -> Result<(), RepositoryError> { an_archive_keeps_its_first_contents("production/", archive_store(Arc::new(InMemory::new()))).await }

#[tokio::test]
async fn a_folder_keeps_archives_and_drops_what_a_killed_save_left() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let store = Store::folder(folder.path().join("archives"));
    an_archive_keeps_its_first_contents("first/", store.clone()).await?;
    a_cut_backup_keeps_what_it_reports(&Line::intact(), "kept/", store.clone(), store.clone(), b"archive").await?;

    let (repository, orders, [killed, running]) = (Repository::new(store, "open/".to_owned()), subject("orders"), [1, 2].map(Uuid::from_u128));
    let staging = |id: Uuid| folder.path().join("archives/.unfinished").join(format!("{}.a1b2c3", repository.key(&orders, id)));
    for id in [killed, running] {
        fs_err::create_dir_all(staging(id))?;
        fs_err::write(staging(id).join("contents"), b"half")?;
    }
    repository.discard_unfinished(&orders, |id, _| id == killed, ONE).await?;
    assert_eq!([killed, running].map(|id| fs_err::exists(staging(id)).ok()), [Some(false), Some(true)]);
    Ok(())
}

#[tokio::test]
async fn a_damaged_archive_in_a_folder_is_listed_as_unread() -> Result<(), Box<dyn Error>> {
    let (folder, orders, source) = (tempfile::tempdir()?, subject("orders"), file(b"archive")?);
    let repository = Repository::new(Store::folder(folder.path().to_owned()), "production/".to_owned());
    let [whole, garbled, emptied] = [1, 2, 3].map(Uuid::from_u128);
    for id in [whole, garbled, emptied] {
        repository.save(capture(&orders, id, source.path())).await?;
    }
    let path = |id, name: &str| folder.path().join(repository.key(&orders, id)).join(name);
    fs_err::write(path(garbled, "metadata.json"), b"half")?;
    fs_err::remove_file(path(emptied, "contents"))?;
    let listing = repository.list(Some(&orders), Versions::Current, ONE).await?;
    assert_eq!(ids(&listing.archives), [whole]);
    assert_eq!(listing.unread.iter().map(|unread| (unread.id, matches!(unread.defect, Defect::Malformed { .. }))).collect::<BTreeSet<_>>(), BTreeSet::from([(garbled, true), (emptied, true)]));
    Ok(())
}

#[property_test]
fn descriptions_round_trip_as_printable_ascii_and_report_type_errors(description: String) {
    let description = BTreeMap::from([("system".to_owned(), description)]);
    let (sent, archive) = ran(async {
        let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let repository = repository(objects.clone());
        repository.save(Capture { description: &description, ..capture(&orders, Uuid::nil(), source.path()) }).await?;
        let sent = objects.get(&repository.key(&orders, Uuid::nil()).into()).await?.attributes.iter().map(|(_, value)| value.to_string()).collect::<String>();
        Ok((sent, repository.find(&orders, Uuid::nil(), None).await?.ok_or("missing archive")?))
    })?;
    prop_assert!(sent.bytes().all(|byte| matches!(byte, b' '..=b'~')), "{sent}");
    prop_assert_eq!(archive.read_description().ok(), Some(description));
    let misread = archive.read_description::<BTreeMap<String, u64>>();
    let is_named = matches!(&misread, Err(RepositoryError::Description { subject, id, source }) if (subject, id) == (&archive.subject, &archive.id) && source.path().to_string() == "system");
    prop_assert!(is_named, "expected archive identity and field path, got {:?}", misread);
}

#[tokio::test]
async fn the_settings_of_a_database_fit_into_the_metadata_of_an_s3_object() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let repository = repository(objects.clone());
    let settings = (0..80).map(|index| (format!("autovacuum_vacuum_cost_limit_{index}"), format!("{}MB", index * 64))).collect::<BTreeMap<_, _>>();
    let saved = repository.save(Capture { description: &settings, ..capture(&orders, Uuid::nil(), source.path()) }).await?;
    assert_eq!(saved.read_description::<BTreeMap<String, String>>()?, settings);
    let attributes = objects.get(&repository.key(&orders, Uuid::nil()).into()).await?.attributes;
    let bytes = attributes.iter().filter_map(|(attribute, value)| if let Attribute::Metadata(name) = attribute { Some(name.len() + value.len()) } else { None }).sum::<usize>();
    assert!(bytes <= 2048, "{bytes} bytes of metadata");
    Ok(())
}

#[tokio::test]
async fn a_description_the_store_cannot_hold_is_refused_before_the_upload() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let repository = repository(objects.clone());
    let random = iter::repeat_with(|| Uuid::new_v4().to_string()).take(160).collect::<Vec<_>>();
    let refused = repository.save(Capture { description: &random, ..capture(&orders, Uuid::nil(), source.path()) }).await;
    assert_matches!(refused, Err(RepositoryError::Oversized { bytes, limit: 2048, .. }) if bytes > 2048);
    assert_matches!(objects.head(&repository.key(&orders, Uuid::nil()).into()).await, Err(object_store::Error::NotFound { .. }));
    Ok(())
}

#[tokio::test]
async fn write_only_access_allows_creation_but_cannot_resolve_a_retry() -> Result<(), RepositoryError> {
    let (orders, source) = (subject("orders"), file(b"archive")?);
    let writer = repository(Arc::new(FaultyStore { objects: Arc::default(), line: Arc::new(Line::intact()), can_read: false, .. }));
    let save = async || writer.save(capture(&orders, Uuid::nil(), source.path())).await;
    assert_eq!(save().await?.bytes, source.as_file().metadata()?.len(), "reported size without read access");
    assert_matches!(save().await, Err(RepositoryError::Storage(_)), "retry requires read access");
    Ok(())
}

#[tokio::test]
async fn a_save_overtaken_by_a_deletion_and_another_capture_returns_no_false_receipt() -> Result<(), Box<dyn Error>> {
    let (orders, source, changed) = (subject("orders"), file(b"archive")?, file(b"changed")?);
    for polls in 0..24 {
        let objects = Arc::new(InMemory::new());
        let [writer, storage] = [(); 2].map(|()| through(&objects, &Arc::new(Line::intact())));
        let replacing = async {
            storage.remove(&orders, Uuid::from_u128(1), None).await?;
            storage.save(scheduled(&orders, 1, changed.path())).await
        };
        let (saved, replacement, is_first) = overtaken(polls, writer.save(scheduled(&orders, 1, source.path())), replacing).await;
        if let Some(receipt) = saved.ok().filter(|_| !is_first) {
            assert_eq!(storage.refresh(&receipt).await.ok().as_ref(), Some(&receipt), "after {polls} polls, beside {replacement:?}");
        }
    }
    Ok(())
}

// --- [DISCOVERY]

#[property_test]
fn listing_and_removal_match_the_exact_subject(#[strategy = "[a-z0-9 ./=%é-]{1,6}"] service: String, #[strategy = "\\PC{1,6}"] name: String, #[strategy = "[a-z0-9 ./=%é-]{1,3}"] suffix: String) {
    let own = Subject { service: service.clone(), name: name.clone() };
    let others = [Subject { service: format!("{service}{suffix}"), name: name.clone() }, Subject { service, name: format!("{name}{suffix}") }];
    let (listed, left) = ran(async {
        let objects = Arc::new(InMemory::new());
        let repository = repository(objects.clone());
        for subject in iter::once(&own).chain(&others) {
            objects.put(&repository.key(subject, Uuid::nil()).into(), PutPayload::new()).await?;
        }
        let listed = repository.list(Some(&own), Versions::Current, ONE).await?.unread;
        repository.remove(&own, Uuid::nil(), None).await?;
        Ok((listed, repository.list(None, Versions::Current, ONE).await?.unread))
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
    let reader = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), denied, modified, .. }));
    let is_expected = |unreadable: &Unread| unreadable.id == unread && matches!(unreadable.defect, Defect::Malformed { .. }) == metadata.is_some();
    let list = async || reader.list(Some(&orders), Versions::Current, ONE).await;
    let current = list().await?;
    assert_matches!((ids(&current.archives).as_slice(), current.unread.as_slice()), ([id], [unreadable]) if *id == older && is_expected(unreadable), "listing before a newer capture");
    assert_matches!(current.latest(|_| true), Err(RepositoryError::Unread(unreadable)) if is_expected(&unreadable), "unread archive {unread} could be newest");

    let fresh = save(30).await?;
    assert_matches!(list().await?.latest(|archive| archive.id != older), Err(RepositoryError::Unread(unreadable)) if is_expected(&unreadable));
    assert_eq!(reader.find(&orders, fresh.id, None).await?.as_ref(), Some(&fresh), "explicit archive selection");
    let pruned = reader.prune(&orders, Duration::ZERO, ONE).await?;
    assert_matches!((ids(&pruned.archives).as_slice(), pruned.unread.as_slice()), ([id], [unreadable]) if *id == older && is_expected(unreadable), "retention reports unread archives");
    reader.remove(&orders, unread, None).await?;
    assert_eq!(list().await?.latest(|archive| archive.id != fresh.id)?, None, "only an excluded capture remains");
    Ok(())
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
    assert_eq!(storage.reservations(&orders).await?, BTreeSet::from([active]), "the concurrent recovery keeps its reservation");
    Ok(())
}

#[rstest]
#[case::archive(Extent::Archive, &[2])]
#[case::subject(Extent::Subject, &[])]
#[tokio::test]
async fn a_reservation_keeps_its_extent_and_leaves_no_entry_behind(#[case] extent: Extent, #[case] expired: &[u128]) -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, request) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, Uuid::from_u128(9));
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [reserved, _, latest] = [save(1).await?, save(2).await?, save(3).await?];
    let prune = async || storage.prune(&orders, Duration::ZERO, ONE).await.map(|pruned| ids(&pruned.archives));
    storage.record_rehearsal(&latest).await?;
    storage.reserve(&reserved, request, extent).await?;
    assert_eq!(prune().await?, expired.iter().copied().map(Uuid::from_u128).collect::<Vec<_>>(), "archives that expire beside the reservation");
    assert_matches!(storage.remove(&orders, reserved.id, None).await, Err(RepositoryError::Reserved { id, .. }) if id == reserved.id);
    storage.release(&orders, request).await?;
    prune().await?;
    storage.remove(&orders, latest.id, None).await?;
    assert_matches!(prune().await?.as_slice(), [], "every archive is gone");
    let keys = objects.list(None).map_ok(|object| object.location).try_collect::<Vec<_>>().await?;
    assert_matches!(keys.as_slice(), [], "retention clears what finished operations recorded");
    Ok(())
}

#[property_test]
fn a_reserved_archive_outlives_concurrent_deletions(#[strategy = order()] schedule: Vec<Index>) {
    let (reserved, removed, is_present) = ran(async {
        let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let [storage, restore, expiry, operator] = [(); 4].map(|()| through(&objects, &Arc::new(Line::intact())));
        let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
        let outcomes = interleaved(&schedule, [
            restore.reserve(&archive, Uuid::from_u128(9), Extent::Archive).boxed_local(),
            expiry.remove(&orders, archive.id, None).boxed_local(),
            operator.remove(&orders, archive.id, None).boxed_local(),
        ])
        .await;
        let [reserved, removed @ ..] = <[_; 3]>::try_from(outcomes).map_err(|outcomes| format!("{outcomes:?}"))?;
        Ok((reserved.is_ok(), removed.iter().any(Result::is_ok), storage.find(&orders, archive.id, None).await?.is_some()))
    })?;
    prop_assert_eq!((reserved && removed, is_present), (false, !removed));
}

#[tokio::test]
async fn a_listing_that_lags_admits_neither_a_restore_nor_a_deletion() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
    let listed = Some(Arc::new(objects.fork()));
    let lagging = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), listed, .. }));
    assert_matches!(lagging.reserve(&archive, Uuid::from_u128(9), Extent::Archive).await, Err(RepositoryError::Storage(ProviderError::Unusable { .. })));
    assert_matches!(lagging.remove(&orders, archive.id, None).await, Err(RepositoryError::Storage(ProviderError::Unusable { .. })));
    assert_eq!(storage.refresh(&archive).await?, archive);
    Ok(())
}

// --- [DELETION]

#[tokio::test]
async fn an_id_takes_no_archive_while_its_deletion_is_pending() -> Result<(), RepositoryError> {
    let (objects, orders, source, changed) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, file(b"changed")?);
    let storage = repository(objects.clone());
    let uploading = Arc::new(Line::new(Fault::Held, 0));
    let writer = through(&objects, &uploading);
    let mut replacement = pin!(writer.save(scheduled(&orders, 1, changed.path())));
    assert_matches!(uploading.until_killed(&mut replacement).await, None, "the save reached the store");
    let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
    let line = Arc::new(Line::new(Fault::Held, 0));
    let remover = deleting_through(&objects, storage.key(&orders, archive.id), &line);
    let mut removal = pin!(remover.remove(&orders, archive.id, None));
    assert_matches!(line.until_killed(&mut removal).await, None, "the key delete is pending");
    storage.remove(&orders, archive.id, None).await?;
    assert_matches!(storage.save(scheduled(&orders, 1, changed.path())).await, Err(RepositoryError::Deleting { .. }), "the first request still owns the key");
    uploading.release();
    assert_matches!(replacement.await, Err(RepositoryError::Deleting { .. }), "the raced save cannot report success");
    let raced = storage.find(&orders, archive.id, None).await?.ok_or_else(|| RepositoryError::Missing { subject: orders.clone(), id: archive.id })?;
    let request = Uuid::new_v4();
    assert_matches!(storage.reserve(&raced, request, Extent::Archive).await, Err(RepositoryError::Deleting { .. }), "the raced copy cannot be reserved");
    storage.release(&orders, request).await?;
    line.release();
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
    let line = Arc::new(Line::new(Fault::KilledAfter, 0));
    let interrupted = deleting_through(&objects, storage.key(&orders, archive.id), &line);
    assert_matches!(line.until_killed(interrupted.remove(&orders, archive.id, None)).await, None, "the delete lost its reply");
    storage.remove(&orders, archive.id, None).await?;
    let refused = storage.save(scheduled(&orders, 1, source.path())).await;
    let Err(RepositoryError::Deleting { request, .. }) = refused else { return Err(format!("a new capture under {} returned {refused:?}", archive.id).into()) };
    assert_eq!(storage.find(&orders, archive.id, None).await?, None, "the key stays empty");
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
    let pruned = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), can_delete: false, .. })).prune(&orders, Duration::ZERO, ONE).await?;
    assert_matches!(
        (pruned.archives.as_slice(), pruned.failures.as_slice(), pruned.unread.as_slice()),
        ([], [(refused, RepositoryError::Storage(_))], [unread]) if *refused == older && unread.id == damaged
    );
    writer.reserve(&older, Uuid::new_v4(), Extent::Archive).await?;
    Ok(())
}

// --- [REHEARSALS]

#[tokio::test]
async fn a_rehearsal_proves_no_archive_that_pruning_is_deleting() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let [older, _] = [storage.save(scheduled(&orders, 1, source.path())).await?, storage.save(scheduled(&orders, 2, source.path())).await?];
    let line = Arc::new(Line::new(Fault::Held, 0));
    let pruning = deleting_through(&objects, storage.key(&orders, older.id), &line);
    let mut retention = pin!(pruning.prune(&orders, Duration::ZERO, ONE));
    assert_matches!(line.until_killed(&mut retention).await, None, "the deletion is pending");
    assert_matches!(storage.record_rehearsal(&older).await, Err(RepositoryError::Deleting { id, .. }) if id == older.id);
    line.release();
    assert_eq!(retention.await?.archives, [older]);
    Ok(())
}

#[tokio::test]
async fn a_replacement_cannot_displace_the_last_rehearsed_copy() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, changed) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, file(b"changed")?);
    let storage = repository(objects.clone());
    let save = async |slot, file: &std::path::Path| storage.save(scheduled(&orders, slot, file)).await;
    let [fallback, proven, stale] = [save(1, source.path()).await?, save(2, source.path()).await?, save(3, source.path()).await?];
    for archive in [&fallback, &proven, &stale] {
        storage.record_rehearsal(archive).await?;
    }
    objects.delete(&storage.key(&orders, stale.id).into()).await?;
    let replacement = save(3, changed.path()).await?;
    assert_matches!(storage.record_rehearsal(&stale).await, Err(RepositoryError::Conflict { id, .. }) if id == stale.id);
    save(4, changed.path()).await?;
    assert_eq!(storage.prune(&orders, Duration::ZERO, ONE).await?.archives, [replacement, fallback]);
    assert_eq!(storage.refresh(&proven).await?, proven);
    Ok(())
}

#[tokio::test]
async fn an_archive_with_an_unfinished_deletion_cannot_displace_the_last_rehearsed_copy() -> Result<(), Box<dyn Error>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [fallback, abandoned, _] = [save(1).await?, save(2).await?, save(3).await?];
    storage.record_rehearsal(&fallback).await?;
    storage.record_rehearsal(&abandoned).await?;
    let line = Arc::new(Line::new(Fault::KilledAfter, 0));
    assert_matches!(line.until_killed(through(&objects, &line).remove(&orders, abandoned.id, None)).await, None, "the deletion was announced");
    let restore = Uuid::new_v4();
    let refused = storage.reserve(&abandoned, restore, Extent::Archive).await;
    let Err(RepositoryError::Deleting { request, .. }) = refused else { return Err(format!("reserving {} returned {refused:?}", abandoned.id).into()) };
    assert_matches!(storage.prune(&orders, Duration::ZERO, ONE).await?.archives.as_slice(), []);
    assert_eq!(storage.refresh(&fallback).await?, fallback);
    storage.release(&orders, request).await?;
    storage.reserve(&abandoned, restore, Extent::Archive).await?;
    assert_eq!(storage.prune(&orders, Duration::ZERO, ONE).await?.archives, [fallback], "the reserved copy is proven again");
    Ok(())
}

#[tokio::test]
async fn losing_the_newer_proof_during_pruning_preserves_the_last_rehearsed_copy() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let archives = [save(1).await?, save(2).await?, save(3).await?];
    let [fallback, proven, _] = &archives;
    storage.record_rehearsal(fallback).await?;
    storage.record_rehearsal(proven).await?;

    let line = Arc::new(Line::new(Fault::Held, archives.len()));
    let pruning = through(&objects, &line);
    let mut retention = pin!(pruning.prune(&orders, Duration::ZERO, ONE));
    assert_matches!(line.until_killed(&mut retention).await, None, "retention read every archive and announces a deletion");
    storage.remove(&orders, proven.id, None).await?;
    line.release();

    assert_matches!(retention.await?.archives.as_slice(), []);
    assert_eq!(storage.refresh(fallback).await?, *fallback);
    Ok(())
}

#[tokio::test]
async fn pruning_reserves_the_newer_proof_until_the_older_delete_returns() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [fallback, proven, _] = [save(1).await?, save(2).await?, save(3).await?];
    storage.record_rehearsal(&fallback).await?;
    storage.record_rehearsal(&proven).await?;
    let line = Arc::new(Line::new(Fault::Held, 0));
    let pruning = deleting_through(&objects, storage.key(&orders, fallback.id), &line);
    let mut retention = pin!(pruning.prune(&orders, Duration::ZERO, ONE));
    assert_matches!(line.until_killed(&mut retention).await, None, "the older deletion is pending");
    assert_matches!(storage.remove(&orders, proven.id, None).await, Err(RepositoryError::Reserved { .. }), "pruning needs the successor");
    line.release();
    assert_eq!(retention.await?.archives, [fallback], "only the older copy expires");
    assert_eq!(storage.refresh(&proven).await?, proven, "the newer rehearsed copy remains");
    storage.remove(&orders, proven.id, None).await
}

#[tokio::test]
async fn a_lost_reply_frees_the_newer_proof_once_the_older_copy_is_gone() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = async |slot| storage.save(scheduled(&orders, slot, source.path())).await;
    let [fallback, proven, _] = [save(1).await?, save(2).await?, save(3).await?];
    storage.record_rehearsal(&fallback).await?;
    storage.record_rehearsal(&proven).await?;
    let line = Arc::new(Line::new(Fault::KilledAfter, 0));
    let interrupted = deleting_through(&objects, storage.key(&orders, fallback.id), &line);
    assert_matches!(line.until_killed(interrupted.prune(&orders, Duration::ZERO, ONE)).await, None, "the older deletion lost its reply");
    storage.remove(&orders, proven.id, None).await
}

// --- [EXPIRY]

#[tokio::test]
async fn an_archive_with_an_open_deletion_expires_no_other() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let [older, newest] = [storage.save(scheduled(&orders, 1, source.path())).await?, storage.save(scheduled(&orders, 9, source.path())).await?];
    let line = Arc::new(Line::new(Fault::KilledAfter, 0));
    assert_matches!(line.until_killed(through(&objects, &line).remove(&orders, newest.id, None)).await, None, "the deletion was announced");
    assert_matches!(storage.prune(&orders, Duration::ZERO, ONE).await?.archives.as_slice(), []);
    assert_eq!(storage.refresh(&older).await?, older);
    Ok(())
}

#[rstest]
#[case::age_counts_from_the_newest_capture(&[(1, Expiry::Scheduled), (2, Expiry::Scheduled), (5, Expiry::Scheduled)], &[], &[0])]
#[case::a_capture_ahead_of_its_receipt_counts_from_the_receipt(&[(1, Expiry::Scheduled), (3, Expiry::Scheduled), (90, Expiry::Scheduled)], &[(2, 5)], &[0])]
#[case::a_capture_ahead_of_all_receipts_holds_up_no_expiry(&[(90, Expiry::Scheduled), (1, Expiry::Scheduled), (9, Expiry::Scheduled)], &[(0, 1)], &[1])]
#[case::archives_outside_the_schedule_set_no_age(&[(1, Expiry::Scheduled), (90, Expiry::Never)], &[], &[])]
#[case::a_stated_end_needs_no_schedule(&[(1, Expiry::At(Timestamp::UNIX_EPOCH)), (1, Expiry::At(Timestamp::MAX)), (1, Expiry::Never)], &[], &[0])]
#[tokio::test]
async fn pruning_deletes_what_its_preview_lists(#[case] captures: &[(u64, Expiry)], #[case] receipts: &[(usize, u64)], #[case] expired: &[u128]) -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, damaged) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, Uuid::from_u128(100));
    let writer = repository(objects.clone());
    let numbered = || captures.iter().zip((0..).map(Uuid::from_u128));
    objects.put(&writer.key(&orders, damaged).into(), PutPayload::from_static(b"half")).await?;
    for (&(second, expiry), id) in numbered() {
        writer.save(Capture { expiry, id, ..scheduled(&orders, second, source.path()) }).await?;
    }
    let modified = receipts.iter().filter_map(|&(index, second)| Some((writer.key(&orders, numbered().nth(index)?.1).into(), SystemTime::UNIX_EPOCH + Duration::from_secs(second)))).collect();
    let pruner = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), modified, .. }));
    let (keep, expired) = (Duration::from_secs(3), expired.iter().copied().map(Uuid::from_u128).collect::<BTreeSet<_>>());
    let found = |archives: &[Archive], unread: &[Unread]| (ids(archives).into_iter().collect::<BTreeSet<_>>(), unread.iter().map(|unread| unread.id).collect::<Vec<_>>());
    let preview = pruner.expired(&orders, keep, ONE).await?;
    assert_eq!(found(&preview.archives, &preview.unread), (expired.clone(), vec![damaged]));
    let pruned = pruner.prune(&orders, keep, ONE).await?;
    assert_eq!(found(&pruned.archives, &pruned.unread), (expired.clone(), vec![damaged]));
    let current = pruner.list(Some(&orders), Versions::Current, ONE).await?;
    assert_eq!(found(&current.archives, &current.unread), (numbered().map(|(_, id)| id).filter(|id| !expired.contains(id)).collect(), vec![damaged]));
    Ok(())
}
