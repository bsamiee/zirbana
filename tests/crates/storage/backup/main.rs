#![feature(default_field_values, type_changing_struct_update)]

use core::{assert_matches, cmp::Reverse, error::Error, fmt, iter, num::NonZero, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::{sync::Arc, time::SystemTime};

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream::BoxStream};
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
use zirbana_accounts::Provider;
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
        let (objects, line, can_delete) = (Arc::clone(&self.objects), Arc::clone(&self.line), self.can_delete);
        paths
            .and_then(move |path| {
                let (objects, line) = (Arc::clone(&objects), Arc::clone(&line));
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

async fn latest_and_first(archives: &[(i64, i64)]) -> Result<(Option<Archive>, Option<Archive>), Box<dyn Error + Send + Sync>> {
    let (objects, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let (writer, mut modified) = (repository(objects.clone()), BTreeMap::new());
    for (id, &(captured, lag)) in (0..).map(Uuid::from_u128).zip(archives) {
        writer.save(Capture { captured: Timestamp::from_second(captured)?, ..capture(&orders, id, source.path()) }).await?;
        modified.insert(writer.key(&orders, id).into(), Timestamp::from_second(captured + lag)?.try_into()?);
    }
    let reader = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), modified, .. }));
    Ok((reader.latest(&orders).await?, reader.list(Some(&orders), NonZero::<usize>::MIN).await?.0.into_iter().next()))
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
fn latest_matches_the_first_listing_when_storage_follows_capture(#[strategy = vec((0..6_i64, 0..4_i64), 0..8)] archives: Vec<(i64, i64)>) {
    let (latest, first) = ran(latest_and_first(&archives))?;
    prop_assert_eq!(latest, first);
}

#[property_test]
fn clock_skew_keeps_latest_at_least_as_recent_as_the_last_upload(#[strategy = vec((0..6_i64, -3..4_i64), 1..8)] archives: Vec<(i64, i64)>) {
    let (latest, _) = ran(latest_and_first(&archives))?;
    let last = archives.iter().max_by_key(|(captured, lag)| (captured + lag, Reverse(*captured)));
    prop_assert!(latest.as_ref().map(|archive| archive.captured.as_second()) >= last.map(|(captured, _)| *captured), "{:?} is older than {:?}", latest, last);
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
async fn unread_archives_block_older_results_and_survive_retention(#[case] damaged: Option<Attribute>, #[case] field: Option<&'static str>) -> Result<(), Box<dyn Error>> {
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
    let modified = captures.map(|(id, offset)| (writer.key(&orders, id).into(), SystemTime::UNIX_EPOCH + offset + Duration::from_secs(5)));
    let reader = repository(Arc::new(FaultyStore { objects, line: Arc::new(Line::intact()), denied, modified: modified.into(), .. }));
    let listed = async || reader.list(Some(&orders), one).await.map(ids_and_defects);
    let named = (unread, field);
    assert_matches!(reader.latest(&orders).await, Err(RepositoryError::Unread(archive)) if defect(&archive) == named, "unread archive {unread} could be newest");
    assert_eq!(listed().await?, (vec![older], vec![named]), "listing before a newer capture");

    let fresh = save(newer, third).await?;
    assert_eq!(reader.latest(&orders).await?.as_ref(), Some(&fresh), "capture after the unread upload");
    assert_eq!(ids_and_defects(reader.retain(&fresh, Duration::ZERO, one).await?), (vec![older], vec![named]), "retention reports unread archives");
    assert_eq!(listed().await?, (vec![newer], vec![named]), "listing after retention");
    Ok(())
}

// --- [RETENTION]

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
