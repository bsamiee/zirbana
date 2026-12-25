#![feature(default_field_values)]

use core::cmp::Reverse;
use core::error::Error;
use core::num::NonZero;
use core::{assert_matches, fmt};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use futures::stream::BoxStream;
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    Attribute, CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart,
};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::Provider;
use zirbana_backup::{Archive, Capture, Objects, Repository, RepositoryError, Store, Subject, Unread};
use zirbana_backup_tests::{FORMAT, a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, capture, file, subject};
use zirbana_faults::{Broken, Fault, Line, ran, sweep};

// --- [FIXTURES] ------------------------------------------------------------------------

type Failure = Box<dyn Error + Send + Sync>;

#[derive(Debug, Clone)]
struct Cut {
    held: Arc<InMemory>,
    line: Arc<Line>,
    may_read: bool = true,
    may_remove: bool = true,
    saved: BTreeMap<Path, SystemTime> = BTreeMap::new(),
}

impl fmt::Display for Cut {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { self.line.fmt(out) }
}

fn lost() -> object_store::Error { object_store::Error::Generic { store: "cut", source: "the connection was reset".into() } }

#[async_trait]
impl ObjectStore for Cut {
    async fn put_opts(&self, at: &Path, payload: PutPayload, options: PutOptions) -> Result<PutResult> { self.line.call(self.held.put_opts(at, payload, options), lost).await }

    async fn put_multipart_opts(&self, at: &Path, options: PutMultipartOptions) -> Result<Box<dyn MultipartUpload>> {
        let upload = self.line.call(self.held.put_multipart_opts(at, options), lost).await?;
        Ok(Box::new(CutUpload { upload, line: Arc::clone(&self.line) }))
    }

    async fn get_opts(&self, at: &Path, options: GetOptions) -> Result<GetResult> {
        self.may_read.ok_or_else(|| object_store::Error::PermissionDenied { path: at.to_string(), source: "the login may only create".into() })?;
        self.line.call(self.held.get_opts(at, options), lost).await
    }

    fn delete_stream(&self, paths: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        let cut = self.clone();
        paths
            .and_then(move |path| {
                let cut = cut.clone();
                async move {
                    cut.may_remove.ok_or_else(|| object_store::Error::PermissionDenied { path: path.to_string(), source: "the login may not remove".into() })?;
                    cut.line.call(cut.held.delete(&path), lost).await.map(|()| path)
                }
            })
            .boxed()
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let saved = self.saved.clone();
        self.held.list(prefix).map_ok(move |meta| ObjectMeta { last_modified: saved.get(&meta.location).map_or(meta.last_modified, |at| (*at).into()), ..meta }).boxed()
    }

    async fn list_with_delimiter(&self, prefix: Option<&Path>) -> Result<ListResult> { self.held.list_with_delimiter(prefix).await }

    async fn copy_opts(&self, from: &Path, to: &Path, options: CopyOptions) -> Result<()> { self.held.copy_opts(from, to, options).await }
}

#[derive(Debug)]
struct CutUpload {
    upload: Box<dyn MultipartUpload>,
    line: Arc<Line>,
}

#[async_trait]
impl MultipartUpload for CutUpload {
    fn put_part(&mut self, data: PutPayload) -> UploadPart {
        let (part, line) = (self.upload.put_part(data), Arc::clone(&self.line));
        Box::pin(async move { line.call(part, lost).await })
    }

    async fn complete(&mut self) -> Result<PutResult> { self.line.call(self.upload.complete(), lost).await }

    async fn abort(&mut self) -> Result<()> { self.upload.abort().await }
}

fn over(store: Arc<dyn ObjectStore>) -> Arc<dyn Store> { Arc::new(Objects { store, provider: Provider::Google }) }

fn repository(store: Arc<dyn ObjectStore>) -> Repository { Repository::new(over(store), "production/".to_owned(), FORMAT) }

async fn latest_and_listed(archives: &[(i64, i64)]) -> Result<(Option<i64>, Option<i64>, bool), Failure> {
    let (held, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
    let (writer, mut saved) = (repository(held.clone()), BTreeMap::new());
    for (id, (captured, lag)) in (0..).map(Uuid::from_u128).zip(archives) {
        writer.save(Capture { captured: Timestamp::from_second(*captured)?, ..capture(&orders, id, source.path()) }).await?;
        saved.insert(writer.key(&orders, id).into(), Timestamp::from_second(captured + lag)?.try_into()?);
    }
    let reader = repository(Arc::new(Cut { held, line: Arc::new(Line::intact()), saved, .. }));
    let (latest, listed) = (reader.latest(&orders).await?, reader.list(Some(&orders), NonZero::<usize>::MIN).await?.0);
    let second = |archive: &Archive| archive.captured.as_second();
    Ok((latest.as_ref().map(second), listed.first().map(second), latest.as_ref() == listed.first()))
}

async fn retained(repository: &Repository, subject: &Subject, keep: usize) -> Result<(Vec<Uuid>, Vec<Unread>), Failure> {
    let (removed, unread) = repository.retain(subject, NonZero::new(keep).ok_or("an archive to keep")?, NonZero::<usize>::MIN).await?;
    Ok((removed.into_iter().map(|archive| archive.id).collect(), unread))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_backup_cut_at_any_step_keeps_what_it_reports(#[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault) -> Result<(), Broken<RepositoryError>> {
    sweep(fault, 1, async |line| {
        let held = Arc::new(InMemory::new());
        let cut = over(Arc::new(Cut { held: Arc::clone(&held), line: Arc::clone(line), .. }));
        a_cut_backup_keeps_what_it_reports(line, "production/", over(held), cut).await
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn an_id_stands_for_its_first_contents() -> Result<(), RepositoryError> { an_archive_keeps_its_first_contents("production/", over(Arc::new(InMemory::new()))).await }

#[property_test]
fn retention_leaves_the_newest_captures_and_everything_it_cannot_read(
    #[strategy = vec(0..4_i64, 0..8)] captures: Vec<i64>,
    #[strategy = 0..3_usize] unreadable: usize,
    #[strategy = 1..5_usize] keep: usize,
) {
    let mut newest = captures.into_iter().zip(0_u128..).collect::<Vec<_>>();
    newest.sort_unstable_by_key(|capture| Reverse(*capture));
    let outcome = ran(async {
        let (store, orders, source, one) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, NonZero::<usize>::MIN);
        let repository = repository(store.clone());
        for id in (100..).take(unreadable) {
            store.put(&repository.key(&orders, Uuid::from_u128(id)).into(), PutPayload::from_static(b"half")).await?;
        }
        for (captured, id) in &newest {
            repository.save(Capture { captured: Timestamp::from_second(*captured)?, ..capture(&orders, Uuid::from_u128(*id), source.path()) }).await?;
        }
        let (removed, named) = retained(&repository, &orders, keep).await?;
        let (listed, unread) = repository.list(Some(&orders), one).await?;
        let ids = |left: Vec<Unread>| left.into_iter().map(|archive| archive.id.as_u128()).collect::<Vec<_>>();
        Ok((listed.into_iter().map(|archive| archive.id.as_u128()).collect::<Vec<_>>(), removed.len(), ids(named), ids(unread), store.list(None).try_collect::<Vec<_>>().await?.len()))
    })?;
    let kept = newest.iter().take(keep).map(|(_, id)| *id).collect::<Vec<_>>();
    let unread = (100..).take(unreadable).collect::<Vec<_>>();
    let counts = (newest.len() - kept.len(), kept.len() + unreadable);
    prop_assert_eq!(outcome, (kept, counts.0, unread.clone(), unread, counts.1));
}

#[property_test]
fn the_latest_archive_is_the_first_of_the_list_when_each_was_saved_after_its_capture(#[strategy = vec((0..6_i64, 0..4_i64), 0..8)] archives: Vec<(i64, i64)>) {
    let (latest, first, is_same) = ran(latest_and_listed(&archives))?;
    prop_assert!(is_same, "{:?} is not {:?}", latest, first);
}

#[property_test]
fn the_latest_archive_is_no_older_than_the_one_saved_last_when_a_clock_ran_ahead(#[strategy = vec((0..6_i64, -3..4_i64), 1..8)] archives: Vec<(i64, i64)>) {
    let (latest, ..) = ran(latest_and_listed(&archives))?;
    let last = archives.iter().max_by_key(|(captured, lag)| (captured + lag, Reverse(*captured)));
    prop_assert!(latest >= last.map(|(captured, _)| *captured), "{:?} is older than {:?}", latest, last);
}

#[rstest]
#[case::of_another_content_type(Attribute::ContentType, "content-type")]
#[case::without_a_capture_time(Attribute::Metadata("captured".into()), "captured")]
#[case::with_a_damaged_description(Attribute::Metadata(FORMAT.metadata_name.into()), FORMAT.metadata_name)]
#[tokio::test]
async fn an_archive_nobody_can_read_is_named_and_no_older_one_passes_for_the_latest(#[case] damaged: Attribute, #[case] field: &'static str) -> Result<(), Failure> {
    let (held, orders, source, ids) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, [1, 2, 3].map(Uuid::from_u128));
    let [older, unread, newer] = ids;
    let writer = repository(held.clone());
    let at = |id: Uuid, second: i64| Timestamp::from_second(i64::try_from(id.as_u128())? * 10 + second).map_err(Failure::from);
    let saved = ids.iter().map(|id| Ok((writer.key(&orders, *id).into(), at(*id, 5)?.try_into()?))).collect::<Result<_, Failure>>()?;
    let reader = repository(Arc::new(Cut { held: held.clone(), line: Arc::new(Line::intact()), saved, .. }));
    let save = async |id| Ok::<_, Failure>(writer.save(Capture { captured: at(id, 0)?, ..capture(&orders, id, source.path()) }).await?);
    let latest = async || match reader.latest(&orders).await {
        Err(RepositoryError::Unread(named)) => Ok::<_, Failure>(Err(*named)),
        found => Ok(Ok(found?.map(|archive| archive.id))),
    };
    let listed = async || reader.list(Some(&orders), NonZero::<usize>::MIN).await.map(|(archives, others)| (archives.into_iter().map(|archive| archive.id).collect::<Vec<_>>(), others));

    save(older).await?;
    save(unread).await?;
    let key = Path::from(writer.key(&orders, unread));
    let mut attributes = held.get(&key).await?.attributes;
    attributes.insert(damaged, "half".into());
    held.put_opts(&key, PutPayload::from_static(b"archive"), attributes.into()).await?;

    let named = Unread { subject: orders.clone(), id: unread, version: None, bytes: 7, hold: None, field };
    assert_eq!(latest().await?, Err(named.clone()), "an older archive is no answer while a later one stands unread");
    assert_eq!(listed().await?, (vec![older], vec![named.clone()]), "beside the archives");
    assert_eq!(retained(&reader, &orders, 1).await?, (Vec::new(), vec![named.clone()]), "it takes the place of no other archive");

    save(newer).await?;
    assert_eq!(latest().await?, Ok(Some(newer)), "what was saved before the capture cannot be newer");
    assert_eq!(retained(&reader, &orders, 1).await?, (vec![older], vec![named.clone()]), "named again");
    assert_eq!(listed().await?, (vec![newer], vec![named]), "and never removed");
    Ok(())
}

#[tokio::test]
async fn a_login_that_may_not_remove_leaves_what_expired_and_still_names_what_nobody_can_read() -> Result<(), Failure> {
    let (held, orders, source, [older, newer, half]) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?, [1, 2, 3].map(Uuid::from_u128));
    let writer = repository(held.clone());
    for id in [older, newer] {
        writer.save(Capture { captured: Timestamp::from_second(i64::try_from(id.as_u128())?)?, ..capture(&orders, id, source.path()) }).await?;
    }
    held.put(&writer.key(&orders, half).into(), PutPayload::from_static(b"half")).await?;
    let reader = repository(Arc::new(Cut { held, line: Arc::new(Line::intact()), may_remove: false, .. }));
    let named = match reader.retain(&orders, NonZero::<usize>::MIN, NonZero::<usize>::MIN).await {
        Err(RepositoryError::Unremoved { removed, left, unread }) =>
            (removed.len(), left.into_iter().map(|(_, id, _)| id).collect::<Vec<_>>(), unread.into_iter().map(|archive| archive.id).collect::<Vec<_>>()),
        outcome => return Err(format!("{outcome:?} by a login that may not remove").into()),
    };
    assert_eq!(named, (0, vec![older], vec![half]));
    Ok(())
}

#[property_test]
fn a_subject_sees_and_removes_its_own_archives_alone(
    #[strategy = "[a-z0-9 ./=%é-]{1,6}"] service: String,
    #[strategy = "\\PC{1,6}"] name: String,
    #[strategy = "[a-z0-9 ./=%é-]{1,3}"] suffix: String,
) {
    let own = Subject { service: service.clone(), name: name.clone() };
    let subjects = [own.clone(), Subject { service: format!("{service}{suffix}"), name: name.clone() }, Subject { service, name: format!("{name}{suffix}") }];
    let (listed, left) = ran(async {
        let (repository, source, one) = (repository(Arc::new(InMemory::new())), file(b"archive")?, NonZero::<usize>::MIN);
        for subject in &subjects {
            repository.save(capture(subject, Uuid::nil(), source.path())).await?;
        }
        let (listed, _) = repository.list(Some(&own), one).await?;
        repository.remove(&own, Uuid::nil(), None).await?;
        Ok((listed, repository.list(None, one).await?.0))
    })?;
    prop_assert_eq!(listed.iter().map(|archive| &archive.subject).collect::<Vec<_>>(), [&own]);
    prop_assert_eq!(left.iter().map(|archive| &archive.subject).collect::<BTreeSet<_>>(), subjects[1..].iter().collect::<BTreeSet<_>>());
}

#[property_test]
fn a_description_is_stored_in_printable_ascii_and_read_back_as_its_own_type_alone(description: String) {
    let stated = BTreeMap::from([("system".to_owned(), description)]);
    let (sent, found) = ran(async {
        let (store, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let repository = repository(store.clone());
        repository.save(Capture { subject: &orders, id: Uuid::nil(), captured: Timestamp::UNIX_EPOCH, description: &stated, file: source.path(), retain_until: None }).await?;
        let sent = store.get(&repository.key(&orders, Uuid::nil()).into()).await?.attributes.iter().map(|(_, value)| value.to_string()).collect::<String>();
        Ok((sent, repository.find(&orders, Uuid::nil()).await?.ok_or("an archive")?))
    })?;
    prop_assert!(sent.bytes().all(|byte| matches!(byte, b' '..=b'~')), "{sent}");
    prop_assert_eq!(found.read_description().ok(), Some(stated));
    let misread = found.read_description::<BTreeMap<String, u64>>();
    let is_named = matches!(&misread, Err(RepositoryError::Description { subject, id, source }) if (subject, id) == (&found.subject, &found.id) && source.path().to_string() == "system");
    prop_assert!(is_named, "{:?} names no archive and field", misread);
}

#[tokio::test]
async fn a_login_that_may_only_create_archives_makes_backups() -> Result<(), RepositoryError> {
    let (orders, source) = (subject("orders"), file(b"archive")?);
    let writer = repository(Arc::new(Cut { held: Arc::default(), line: Arc::new(Line::intact()), may_read: false, .. }));
    let save = async || writer.save(capture(&orders, Uuid::nil(), source.path())).await;
    assert_eq!(save().await?.bytes, 7, "the archive comes from what was sent");
    assert_matches!(save().await, Err(RepositoryError::Storage(_)), "nobody can say whose archive holds the key");
    Ok(())
}
