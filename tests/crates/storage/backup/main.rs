#![feature(default_field_values, type_changing_struct_update)]

use core::{assert_matches, error::Error, fmt, iter, num::NonZero, pin::pin, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, time::SystemTime};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream, stream::BoxStream};
use jiff::Timestamp;
use object_store::{
    Attribute, CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart,
};
use object_store::{memory::InMemory, path::Path};
use proptest::collection::vec;
use proptest::prelude::{any, prop_assert, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::{Provider, Refusal};
use zirbana_backup::{Archive, Capture, Defect, Objects, Repository, RepositoryError, Store, Subject, Unread};
use zirbana_backup_tests::{FORMAT, a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, capture, file, subject};
use zirbana_faults::{Broken, Fault, Line, ran, sweep};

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
    can_finish: bool = true,
    modified: BTreeMap<Path, SystemTime> = BTreeMap::new(),
}

impl fmt::Display for FaultyStore {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.line.fmt(out) }
}

fn connection_reset() -> object_store::Error { object_store::Error::Generic { store: "in-memory", source: "connection reset".into() } }

#[async_trait]
impl ObjectStore for FaultyStore {
    async fn put_opts(&self, path: &Path, payload: PutPayload, options: PutOptions) -> Result<PutResult> {
        (self.can_finish || !path.as_ref().contains("/.retention/finished/")).ok_or_else(connection_reset)?;
        self.line.call(self.objects.put_opts(path, payload, options), connection_reset).await
    }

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
                let line = Arc::clone(deleting.as_ref().filter(|(key, _)| key == &path).map_or(&line, |(_, held)| held));
                async move {
                    can_delete.ok_or_else(|| object_store::Error::PermissionDenied { path: path.to_string(), source: "delete denied".into() })?;
                    line.call(objects.delete(&path), connection_reset).await.map(|()| path)
                }
            })
            .boxed()
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let modified = self.modified.clone();
        self.objects.list(prefix).map_ok(move |meta| ObjectMeta { last_modified: modified.get(&meta.location).map_or(meta.last_modified, |time| (*time).into()), ..meta }).boxed()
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

fn archive_store(store: Arc<dyn ObjectStore>) -> Arc<dyn Store> { Arc::new(Objects::new(store, Provider::Google)) }

fn repository(store: Arc<dyn ObjectStore>) -> Repository { Repository::new(archive_store(store), "production/".to_owned(), FORMAT) }

fn scheduled<'file>(orders: &'file Subject, slot: u64, file: &'file std::path::Path) -> Capture<'file, str> {
    Capture { captured: Timestamp::UNIX_EPOCH + Duration::from_secs(slot), ..capture(orders, Uuid::from_u128(slot.into()), file) }
}

const fn defect(Unread { id, defect, .. }: &Unread) -> (Uuid, Option<&'static str>) {
    match defect {
        Defect::Field { field, .. } => (*id, Some(*field)),
        Defect::Undescribed { .. } => (*id, None),
    }
}

fn ids_and_defects((archives, unread): (Vec<Archive>, Vec<Unread>)) -> (Vec<Uuid>, Vec<(Uuid, Option<&'static str>)>) {
    (archives.into_iter().map(|archive| archive.id).collect(), unread.iter().map(defect).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CAPTURE]

#[rstest]
#[tokio::test(start_paused = true)]
async fn interrupted_backups_preserve_listed_archives(#[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault) -> Result<(), Broken<RepositoryError>> {
    sweep(fault, 1, async |line| {
        let objects = Arc::new(InMemory::new());
        let interrupted = archive_store(Arc::new(FaultyStore { objects: Arc::clone(&objects), line: Arc::clone(line), .. }));
        a_cut_backup_keeps_what_it_reports(line, "production/", archive_store(objects), interrupted).await
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn archive_ids_preserve_the_first_capture() -> Result<(), RepositoryError> { an_archive_keeps_its_first_contents("production/", archive_store(Arc::new(InMemory::new()))).await }

#[property_test]
fn descriptions_round_trip_as_printable_ascii_and_report_type_errors(description: String) {
    let stated = BTreeMap::from([("system".to_owned(), description)]);
    let (sent, found) = ran(async {
        let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let repository = repository(objects.clone());
        repository.save(Capture { description: &stated, ..capture(&orders, Uuid::nil(), source.path()) }).await?;
        let sent = objects.get(&repository.key(&orders, Uuid::nil()).into()).await?.attributes.iter().map(|(_, value)| value.to_string()).collect::<String>();
        Ok((sent, repository.find(&orders, Uuid::nil()).await?.ok_or("missing archive")?))
    })?;
    prop_assert!(sent.bytes().all(|byte| matches!(byte, b' '..=b'~')), "{sent}");
    prop_assert_eq!(found.read_description().ok(), Some(stated));
    let misread = found.read_description::<BTreeMap<String, u64>>();
    let is_named = matches!(&misread, Err(RepositoryError::Description { subject, id, source }) if (subject, id) == (&found.subject, &found.id) && source.path().to_string() == "system");
    prop_assert!(is_named, "expected archive identity and field path, got {:?}", misread);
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

// --- [DISCOVERY]

#[property_test]
fn latest_matches_capture_order_despite_store_clock_skew(#[strategy = vec((0..6_i64, -3..4_i64), 0..8)] archives: Vec<(i64, i64)>) {
    let captures = (0..).map(Uuid::from_u128).zip(&archives);
    let expected = captures.clone().map(|(id, &(second, _))| (second, id)).max();
    let (latest, first) = ran(async {
        let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let writer = repository(objects.clone());
        let modified = stream::iter(captures)
            .then(async |(id, &(second, lag))| {
                writer.save(Capture { captured: Timestamp::from_second(second)?, ..capture(&orders, id, source.path()) }).await?;
                Ok::<_, Box<dyn Error + Send + Sync>>((Path::from(writer.key(&orders, id)), SystemTime::try_from(Timestamp::from_second(second + lag)?)?))
            })
            .try_collect()
            .await?;
        let reader = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), modified, .. }));
        let identity = |archive: Archive| (archive.captured.as_second(), archive.id);
        Ok((reader.latest(&orders).await?.map(identity), reader.list(Some(&orders), NonZero::<usize>::MIN).await?.0.into_iter().next().map(identity)))
    })?;
    prop_assert_eq!(latest, expected);
    prop_assert_eq!(first, expected);
}

#[property_test]
fn listing_and_removal_match_the_exact_subject(#[strategy = "[a-z0-9 ./=%é-]{1,6}"] service: String, #[strategy = "\\PC{1,6}"] name: String, #[strategy = "[a-z0-9 ./=%é-]{1,3}"] suffix: String) {
    let own = Subject { service: service.clone(), name: name.clone() };
    let others = [Subject { service: format!("{service}{suffix}"), name: name.clone() }, Subject { service, name: format!("{name}{suffix}") }];
    let (listed, left) = ran(async {
        let (repository, source, one) = (repository(Arc::new(InMemory::new())), file(b"archive")?, NonZero::<usize>::MIN);
        for subject in iter::once(&own).chain(&others) {
            repository.save(capture(subject, Uuid::nil(), source.path())).await?;
        }
        let (listed, _) = repository.list(Some(&own), one).await?;
        assert!(repository.remove(&own, Uuid::nil(), None).await?.is_none());
        Ok((listed, repository.list(None, one).await?.0))
    })?;
    prop_assert_eq!(listed.iter().map(|archive| &archive.subject).collect::<Vec<_>>(), [&own]);
    prop_assert_eq!(left.iter().map(|archive| &archive.subject).collect::<BTreeSet<_>>(), BTreeSet::from(others.each_ref()));
}

#[rstest]
#[case::content_type(Some(Attribute::ContentType), Some("content-type"))]
#[case::capture_time(Some(Attribute::Metadata("captured".into())), Some("captured"))]
#[case::schedule(Some(Attribute::Metadata("scheduled".into())), Some("scheduled"))]
#[case::description(Some(Attribute::Metadata(FORMAT.metadata_name.into())), Some(FORMAT.metadata_name))]
#[case::read_denied(None, None)]
#[tokio::test]
async fn unread_archives_block_automatic_selection_despite_earlier_receipts(#[case] damaged: Option<Attribute>, #[case] field: Option<&'static str>) -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, one) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, NonZero::<usize>::MIN);
    let writer = repository(objects.clone());
    let captures = [1_u64, 2, 3].map(|slot| (Uuid::from_u128(slot.into()), Duration::from_secs(slot * 10)));
    let [(older, first), (unread, second), (newer, third)] = captures;
    let save = async |id, offset: Duration| writer.save(Capture { captured: Timestamp::UNIX_EPOCH + offset, ..capture(&orders, id, source.path()) }).await;
    save(older, first).await?;
    save(unread, second).await?;
    let key = Path::from(writer.key(&orders, unread));
    let denied = match damaged {
        Some(attribute) => {
            let mut attributes = objects.get(&key).await?.attributes;
            attributes.insert(attribute, "half".into());
            objects.put_opts(&key, PutPayload::from_static(b"archive"), attributes.into()).await?;
            None
        }
        None => Some(key),
    };
    let modified = BTreeMap::from([(writer.key(&orders, unread).into(), SystemTime::UNIX_EPOCH + first - Duration::from_secs(1))]);
    let reader = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), denied, modified, .. }));
    let listed = async || reader.list(Some(&orders), one).await.map(ids_and_defects);
    let named = (unread, field);
    assert_matches!(reader.latest(&orders).await, Err(RepositoryError::Unread(archive)) if defect(&archive) == named, "unread archive {unread} could be newest");
    assert_eq!(listed().await?, (vec![older], vec![named]), "listing before a newer capture");

    let fresh = save(newer, third).await?;
    assert_matches!(reader.latest_matching(&orders, |archive| archive.id != older).await, Err(RepositoryError::Unread(archive)) if defect(&archive) == named);
    assert_eq!(reader.find(&orders, newer).await?.as_ref(), Some(&fresh), "explicit archive selection");
    assert_eq!(ids_and_defects(reader.retain(&fresh, Duration::ZERO, one).await?), (vec![older], vec![named]), "retention reports unread archives");
    assert_eq!(listed().await?, (vec![newer], vec![named]), "listing after retention");
    assert_matches!(reader.remove(&orders, unread, None).await?, None);
    assert_eq!(reader.latest_matching(&orders, |archive| archive.id != newer).await?, None, "only an excluded capture remains");
    Ok(())
}

// --- [RETENTION]

#[tokio::test]
async fn a_retired_request_cannot_reserve_a_subject_again() -> Result<(), RepositoryError> {
    let (storage, orders, retired, active) = (repository(Arc::new(InMemory::new())), subject("orders"), Uuid::new_v4(), Uuid::new_v4());
    storage.reserve_subject(&orders, retired).await?;
    storage.discard_reservation(&orders, retired).await?;
    storage.reserve_subject(&orders, active).await?;
    assert_matches!(
        storage.reserve_subject(&orders, retired).await,
        Err(RepositoryError::Storage(error)) if matches!(error.refusal(), Some(Refusal::State(_))),
        "retrying abandoned request {retired}"
    );
    assert_eq!(storage.pending(&orders).await?, BTreeSet::from([active]), "the concurrent recovery keeps its reservation");
    Ok(())
}

#[rstest]
#[case::replaced(None)]
#[case::deletion_interrupted(Some(Fault::KilledAfter))]
#[tokio::test]
async fn a_rejected_rehearsal_cannot_displace_the_last_proven_copy(#[case] interruption: Option<Fault>) -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, changed) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, file(b"changed")?);
    let storage = repository(objects.clone());
    let save = async |slot, file: &std::path::Path| storage.save(scheduled(&orders, slot, file)).await;
    let fallback = save(0, source.path()).await?;
    storage.rehearsed(&fallback).await?;
    let proven = save(1, source.path()).await?;
    storage.rehearsed(&proven).await?;
    let stale = save(2, source.path()).await?;
    let expiring = match interruption {
        None => {
            storage.rehearsed(&stale).await?;
            objects.delete(&storage.key(&orders, stale.id).into()).await?;
            let replacement = save(2, changed.path()).await?;
            assert_matches!(storage.rehearsed(&stale).await, Err(RepositoryError::Conflict { id, .. }) if id == stale.id, "replaced copy {}", stale.id);
            vec![replacement, fallback]
        }
        Some(fault) => {
            let interrupt = async |id| {
                let line = Arc::new(Line::new(fault, 0));
                let interrupted = repository(Arc::new(FaultyStore { objects: Arc::clone(&objects), line: Arc::clone(&line), .. }));
                line.until_killed(interrupted.remove(&orders, id, None)).await
            };
            assert_matches!(interrupt(stale.id).await, None);
            assert_matches!(storage.rehearsed(&stale).await, Err(RepositoryError::Storage(error)) if matches!(error.refusal(), Some(Refusal::State(_))));
            assert_matches!(interrupt(proven.id).await, None);
            vec![stale]
        }
    };
    let latest = save(3, changed.path()).await?;
    let (expired, _) = storage.retain(&latest, Duration::ZERO, NonZero::<usize>::MIN).await?;
    assert_eq!(expired, expiring, "a rejected rehearsal must leave {} available", proven.id);
    assert_eq!(storage.reviewed(&proven).await?, proven);
    let retry = save(2, changed.path()).await?;
    storage.reserve(&retry, Uuid::new_v4()).await?;
    assert_matches!(storage.remove(&orders, retry.id, None).await, Err(error) if matches!(error.refusal(), Some(Refusal::State(_))));
    Ok(())
}

#[tokio::test]
async fn losing_the_newer_proof_during_pruning_preserves_the_last_rehearsed_copy() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = |slot| storage.save(scheduled(&orders, slot, source.path()));
    let fallback = save(1).await?;
    let proven = save(2).await?;
    let latest = save(3).await?;
    storage.rehearsed(&fallback).await?;
    storage.rehearsed(&proven).await?;

    let line = Arc::new(Line::new(Fault::Held, 3));
    let pruning = repository(Arc::new(FaultyStore { objects, line: Arc::clone(&line), .. }));
    let mut retention = pin!(pruning.retain(&latest, Duration::ZERO, NonZero::<usize>::MIN));
    assert_matches!(line.until_killed(&mut retention).await, None);
    assert_matches!(storage.remove(&orders, proven.id, None).await?, None);
    line.release();

    assert_matches!(retention.await?.0.as_slice(), []);
    assert_eq!(storage.reviewed(&fallback).await?, fallback);
    Ok(())
}

#[tokio::test]
async fn pruning_reserves_the_newer_proof_until_the_older_delete_returns() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = |slot| storage.save(scheduled(&orders, slot, source.path()));
    let fallback = save(1).await?;
    let proven = save(2).await?;
    let latest = save(3).await?;
    storage.rehearsed(&fallback).await?;
    storage.rehearsed(&proven).await?;
    let line = Arc::new(Line::new(Fault::Held, 0));
    let deleting = Some((storage.key(&orders, fallback.id).into(), Arc::clone(&line)));
    let pruning = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), deleting, .. }));
    let mut retention = pin!(pruning.retain(&latest, Duration::ZERO, NonZero::<usize>::MIN));
    assert_matches!(line.until_killed(&mut retention).await, None, "the older deletion is pending");
    assert_matches!(storage.remove(&orders, proven.id, None).await, Err(error) if matches!(error.refusal(), Some(Refusal::State(_))), "pruning needs the successor");
    line.release();
    assert_eq!(retention.await?.0, [fallback], "only the older copy expires");
    assert_eq!(storage.reviewed(&proven).await?, proven, "the newer rehearsed copy remains");
    assert_matches!(storage.remove(&orders, proven.id, None).await?, None, "completion releases the successor");
    Ok(())
}

#[tokio::test]
async fn a_retry_cannot_release_a_key_while_the_first_delete_is_pending() -> Result<(), RepositoryError> {
    let (objects, orders, source, changed) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, file(b"changed")?);
    let storage = repository(objects.clone());
    let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
    let uploading = Arc::new(Line::new(Fault::Held, 0));
    let writer = repository(Arc::new(FaultyStore { objects: Arc::clone(&objects), line: Arc::clone(&uploading), .. }));
    let mut replacement = pin!(writer.save(scheduled(&orders, 1, changed.path())));
    assert_matches!(uploading.until_killed(&mut replacement).await, None, "the save reached the store");
    let line = Arc::new(Line::new(Fault::Held, 0));
    let deleting = Some((storage.key(&orders, archive.id).into(), Arc::clone(&line)));
    let remover = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), deleting, .. }));
    let mut removal = pin!(remover.remove(&orders, archive.id, None));
    assert_matches!(line.until_killed(&mut removal).await, None, "the key delete is pending");
    assert_matches!(storage.remove(&orders, archive.id, None).await?, None, "the retry removed the first copy");
    assert_matches!(storage.save(scheduled(&orders, 1, changed.path())).await, Err(RepositoryError::Storage(error)) if matches!(error.refusal(), Some(Refusal::State(_))), "the first request still owns the key");
    uploading.release();
    assert_matches!(replacement.await, Err(RepositoryError::Storage(error)) if matches!(error.refusal(), Some(Refusal::State(_))), "the raced save cannot report success");
    let raced = storage.find(&orders, archive.id).await?.ok_or_else(|| RepositoryError::Missing { subject: orders.clone(), id: archive.id })?;
    let request = Uuid::new_v4();
    assert_matches!(storage.reserve(&raced, request).await, Err(RepositoryError::Storage(error)) if matches!(error.refusal(), Some(Refusal::State(_))), "the raced copy cannot be reserved");
    storage.release(&orders, request).await?;
    line.release();
    assert_matches!(removal.await?, None, "the first deletion finished");
    let recovered = storage.save(scheduled(&orders, 1, changed.path())).await?;
    storage.reserve(&recovered, Uuid::new_v4()).await?;
    assert_eq!(storage.reviewed(&recovered).await?, recovered, "the reservation protects the replacement");
    Ok(())
}

#[tokio::test]
async fn absent_cleanup_cannot_clear_an_unanswered_key_delete() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let archive = storage.save(scheduled(&orders, 1, source.path())).await?;
    storage.rehearsed(&archive).await?;
    let uploading = Arc::new(Line::new(Fault::Held, 0));
    let writer = repository(Arc::new(FaultyStore { objects: Arc::clone(&objects), line: Arc::clone(&uploading), .. }));
    let mut replacement = pin!(writer.save(scheduled(&orders, 1, source.path())));
    assert_matches!(uploading.until_killed(&mut replacement).await, None, "the save reached the store");
    let line = Arc::new(Line::new(Fault::KilledAfter, 0));
    let deleting = Some((storage.key(&orders, archive.id).into(), Arc::clone(&line)));
    let interrupted = repository(Arc::new(FaultyStore { objects: Arc::clone(&objects), line: Arc::new(Line::intact()), deleting, .. }));
    assert_matches!(line.until_killed(interrupted.remove(&orders, archive.id, None)).await, None, "the delete lost its reply");
    assert_matches!(storage.finish_removal(&orders, archive.id, None).await?, None, "finish proof cleanup without another delete");
    assert!(!storage.unfinished_removal(&orders, archive.id, None).await?, "the proof no longer needs cleanup");
    assert!(!storage.reserved(&orders, archive.id, None).await?, "a pending deletion does not prevent a removal retry");
    assert_matches!(storage.save(scheduled(&orders, 1, source.path())).await, Err(RepositoryError::Storage(error)) if matches!(error.refusal(), Some(Refusal::State(_))), "a new capture needs another ID");
    assert_eq!(storage.find(&orders, archive.id).await?, None, "the key stays empty");
    uploading.release();
    assert_matches!(replacement.await, Err(RepositoryError::Storage(error)) if matches!(error.refusal(), Some(Refusal::State(_))), "the raced upload has no receipt");
    let raced = storage.reviewed(&archive).await?;
    assert_matches!(storage.reserve(&raced, Uuid::new_v4()).await, Err(RepositoryError::Storage(error)) if matches!(error.refusal(), Some(Refusal::State(_))), "the unanswered delete still blocks recovery");
    Ok(())
}

#[tokio::test]
async fn failed_proof_cleanup_cannot_displace_the_surviving_rehearsal() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = |slot| storage.save(scheduled(&orders, slot, source.path()));
    let fallback = save(1).await?;
    let original = save(2).await?;
    let latest = save(3).await?;
    storage.rehearsed(&fallback).await?;
    storage.rehearsed(&original).await?;
    let interrupted = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::new(Fault::Unsent, 5)), .. }));
    assert_matches!(interrupted.remove(&orders, original.id, None).await?, Some(_), "the store refused proof cleanup");
    assert_eq!(storage.find(&orders, original.id).await?, None, "the archive itself was removed");

    let replacement = save(2).await?;
    assert_matches!(storage.retain(&latest, Duration::ZERO, NonZero::<usize>::MIN).await?.0.as_slice(), [], "the replacement has no rehearsal");
    assert_eq!(storage.reviewed(&fallback).await?, fallback, "the last rehearsed copy survives");
    assert_matches!(storage.remove(&orders, replacement.id, None).await?, None, "retry finishes cleanup");
    storage.rehearsed(&save(2).await?).await
}

#[tokio::test]
async fn late_cleanup_preserves_proof_published_after_a_deletion_retry() -> Result<(), RepositoryError> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let storage = repository(objects.clone());
    let save = async || storage.save(capture(&orders, Uuid::nil(), source.path())).await;
    let original = save().await?;
    storage.rehearsed(&original).await?;

    let line = Arc::new(Line::new(Fault::Held, 5));
    let deleting = repository(Arc::new(FaultyStore { objects, line: Arc::clone(&line), .. }));
    let mut removal = pin!(deleting.remove(&orders, original.id, None));
    assert_matches!(line.until_killed(&mut removal).await, None);
    let replacement = save().await?;
    assert_matches!(storage.rehearsed(&replacement).await, Err(RepositoryError::Storage(error)) if matches!(error.refusal(), Some(Refusal::State(_))));
    assert_matches!(storage.remove(&orders, replacement.id, None).await?, None);
    let recovered = save().await?;
    storage.rehearsed(&recovered).await?;
    line.release();
    assert_matches!(removal.await?, None);
    let latest = storage.save(Capture { captured: Timestamp::UNIX_EPOCH + Duration::from_secs(1), ..capture(&orders, Uuid::new_v4(), source.path()) }).await?;
    assert_matches!(storage.retain(&latest, Duration::ZERO, NonZero::<usize>::MIN).await?.0.as_slice(), []);
    assert_eq!(storage.reviewed(&recovered).await?, recovered);
    Ok(())
}

#[property_test]
fn retention_removes_only_expired_scheduled_archives(
    #[strategy = vec((0..6_i64, any::<bool>()), 0..8)] earlier: Vec<(i64, bool)>,
    #[strategy = (0..6_i64, 0..4_i64)] newest: (i64, i64),
    #[strategy = 0..3_usize] unreadable: usize,
    #[strategy = 0..4_u32] keep: u32,
) {
    let (latest_second, ahead) = newest;
    let outcome = ran(async {
        let (objects, orders, source, one) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, NonZero::<usize>::MIN);
        let writer = repository(objects.clone());
        for id in (100..).take(unreadable) {
            objects.put(&writer.key(&orders, Uuid::from_u128(id)).into(), PutPayload::from_static(b"half")).await?;
        }
        let save = async |id, captured, is_scheduled| writer.save(Capture { captured, is_scheduled, ..capture(&orders, Uuid::from_u128(id), source.path()) }).await;
        for (id, &(second, is_scheduled)) in (1..).zip(&earlier) {
            save(id, Timestamp::from_second(second)?, is_scheduled).await?;
        }
        let latest = save(0, Timestamp::from_second(latest_second)?, true).await?;
        let modified = BTreeMap::from([(writer.key(&orders, latest.id).into(), Timestamp::from_second(latest_second - ahead)?.try_into()?)]);
        let reader = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), modified, .. }));
        let (removed, defects) = reader.retain(&latest, Duration::from_secs(keep.into()), one).await?;
        let (listed, unread) = reader.list(Some(&orders), one).await?;
        let kept = listed.into_iter().map(|archive| archive.id.as_u128()).collect::<BTreeSet<_>>();
        Ok((kept, removed.into_iter().map(|archive| archive.id.as_u128()).collect::<BTreeSet<_>>(), [defects, unread].map(|issues| issues.iter().map(defect).collect::<Vec<_>>())))
    })?;
    let expired = |(second, scheduled): &(i64, bool)| *scheduled && latest_second - ahead - second > i64::from(keep);
    let kept = iter::once(0).chain((1..).zip(&earlier).filter(|(_, archive)| !expired(archive)).map(|(id, _)| id)).collect::<BTreeSet<_>>();
    let removed = (1..).zip(&earlier).filter(|(_, archive)| expired(archive)).map(|(id, _)| id).collect::<BTreeSet<_>>();
    let unread = (100..).take(unreadable).map(|id| (Uuid::from_u128(id), Some("content-type"))).collect::<Vec<_>>();
    prop_assert_eq!(outcome, (kept, removed, [unread.clone(), unread]));
}

#[rstest]
#[case::deletion_denied(false)]
#[case::completion_denied(true)]
#[tokio::test]
async fn failed_retention_reports_what_was_deleted_and_what_was_unread(#[case] can_delete: bool) -> Result<(), Box<dyn Error>> {
    let (objects, orders, source, [older, newer, damaged]) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, [1, 2, 3].map(Uuid::from_u128));
    let writer = repository(objects.clone());
    writer.save(capture(&orders, older, source.path())).await?;
    let saved = writer.save(Capture { captured: Timestamp::from_second(1)?, ..capture(&orders, newer, source.path()) }).await?;
    objects.put(&writer.key(&orders, damaged).into(), PutPayload::from_static(b"half")).await?;
    let reader = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), can_delete, can_finish: !can_delete, .. }));
    assert_matches!(
        reader.retain(&saved, Duration::ZERO, NonZero::<usize>::MIN).await,
        Err(RepositoryError::Unremoved { removed, left, unsettled, unread })
            if removed.iter().map(|archive| archive.id).eq(can_delete.then_some(older))
                && left.iter().map(|(_, id, _)| *id).eq((!can_delete).then_some(older))
                && unsettled.iter().map(|(_, id, _)| *id).eq(can_delete.then_some(older))
                && matches!(unread.as_slice(), [archive] if archive.id == damaged),
        "expected the deletion outcome of {older} and unread archive {damaged}"
    );
    assert_eq!(writer.find(&orders, older).await?.is_none(), can_delete);
    Ok(())
}
