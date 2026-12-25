use core::cmp::Reverse;
use core::error::Error;
use core::num::NonZero;
use core::{assert_matches, fmt};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::{self, BoxStream};
use futures::{StreamExt, TryStreamExt};
use jiff::Timestamp;
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart,
};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use proptest::sample::select;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_backup::stores::{Contents, Object};
use zirbana_backup::{Archive, Capture, Hold, Objects, Repository, RepositoryError, Store, Subject};
use zirbana_backup_tests::{FORMAT, a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, capture, contents, file, subject};
use zirbana_faults::{Broken, Fault, Line, ran, sweep};
use zirbana_object_storage::transfers::Uploaded;

// --- [FIXTURES] ------------------------------------------------------------------------

type Failure = Box<dyn Error + Send + Sync>;

#[derive(Debug, Clone)]
struct Cut {
    held: Arc<InMemory>,
    line: Arc<Line>,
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

    async fn get_opts(&self, at: &Path, options: GetOptions) -> Result<GetResult> { self.line.call(self.held.get_opts(at, options), lost).await }

    fn delete_stream(&self, paths: BoxStream<'static, Result<Path>>) -> BoxStream<'static, Result<Path>> {
        let cut = self.clone();
        paths
            .and_then(move |path| {
                let cut = cut.clone();
                async move { cut.line.call(cut.held.delete(&path), lost).await.map(|()| path) }
            })
            .boxed()
    }

    fn list(&self, prefix: Option<&Path>) -> BoxStream<'static, Result<ObjectMeta>> {
        let (cut, listed) = (self.clone(), self.held.list(prefix).collect::<Vec<_>>());
        stream::once(async move { cut.line.call(async { Ok(listed.await) }, lost).await }).map_ok(stream::iter).try_flatten().boxed()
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

fn repository(store: Arc<dyn Store>) -> Repository { Repository::new(store, "production/".to_owned(), FORMAT) }

#[derive(Debug)]
struct Guarded {
    store: Arc<dyn Store>,
    holds: BTreeMap<String, Hold>,
    saved: BTreeMap<String, Timestamp>,
    may_read: bool,
}

impl Guarded {
    fn refused<T>(key: &str) -> Result<T, ProviderError> { Err(Provider::Google.refuse(key, Refusal::State("the store keeps it from this login"))) }
}

#[async_trait]
impl Store for Guarded {
    async fn list(&self, prefix: &str) -> Result<Vec<(String, Timestamp)>, ProviderError> {
        let listed = self.store.list(prefix).await?.into_iter();
        Ok(listed.map(|(key, saved)| (self.saved.get(&key).copied().unwrap_or(saved), key)).map(|(saved, key)| (key, saved)).collect())
    }

    async fn find(&self, key: &str) -> Result<Option<Object>, ProviderError> {
        if self.may_read { Ok(self.store.find(key).await?.map(|object| Object { hold: self.holds.get(key).copied().filter(|hold| *hold != Hold::Indefinite), ..object })) } else { Self::refused(key) }
    }

    async fn create(&self, key: &str, contents: Contents<'_>) -> Result<Uploaded, ProviderError> { self.store.create(key, contents).await }

    async fn retain_until(&self, key: &str, version: Option<&str>, until: Timestamp) -> Result<(), ProviderError> { self.store.retain_until(key, version, until).await }

    async fn download(&self, key: &str, bytes: u64, file: File) -> Result<bool, ProviderError> { self.store.download(key, bytes, file).await }

    async fn discard_unfinished(
        &self,
        prefix: &str,
        select: &(dyn for<'key> Fn(&'key str, Timestamp) -> bool + Sync),
        concurrency: NonZero<usize>,
    ) -> Result<Vec<(String, ProviderError)>, ProviderError> {
        self.store.discard_unfinished(prefix, select, concurrency).await
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<(), ProviderError> {
        if self.holds.get(key) > Some(&Hold::Until(Timestamp::now())) { Self::refused(key) } else { self.store.remove(key, version).await }
    }
}

async fn latest_and_listed(archives: &[(i64, i64)]) -> Result<(Option<(i64, u128)>, Vec<(i64, u128)>), Failure> {
    let (plain, orders, source) = (over(Arc::new(InMemory::new())), subject("orders"), file(b"archive")?);
    let (writer, mut saved) = (repository(Arc::clone(&plain)), BTreeMap::new());
    for (id, (captured, lag)) in (0..).map(Uuid::from_u128).zip(archives) {
        writer.save(Capture { captured: Timestamp::from_second(*captured)?, ..capture(&orders, id, source.path()) }).await?;
        saved.insert(writer.key(&orders, id), Timestamp::from_second(captured + lag)?);
    }
    let reader = repository(Arc::new(Guarded { store: plain, holds: BTreeMap::new(), saved, may_read: true }));
    let named = |archive: Archive| (archive.captured.as_second(), archive.id.as_u128());
    Ok((reader.latest(&orders).await?.map(named), reader.list(Some(&orders), NonZero::<usize>::MIN).await?.into_iter().map(named).collect()))
}

#[derive(Debug, Clone, Copy)]
enum Stored {
    Half,
    Whole(Option<Hold>),
}

fn stored() -> impl Strategy<Value = Stored> {
    let holds = [Hold::Until(Timestamp::UNIX_EPOCH), Hold::Until(Timestamp::MAX), Hold::Indefinite];
    select([Stored::Half, Stored::Whole(None)].into_iter().chain(holds.map(|hold| Stored::Whole(Some(hold)))).collect::<Vec<_>>())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test(start_paused = true)]
async fn a_backup_cut_at_any_step_keeps_what_it_reports(#[values(Fault::Unsent, Fault::Unanswered, Fault::KilledBefore, Fault::KilledAfter)] fault: Fault) -> Result<(), Broken<RepositoryError>> {
    sweep(fault, 1, async |line| {
        let held = Arc::new(InMemory::new());
        let cut = over(Arc::new(Cut { held: Arc::clone(&held), line: Arc::clone(line) }));
        a_cut_backup_keeps_what_it_reports(line, "production/", over(held), cut).await
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn an_id_stands_for_its_first_contents() -> Result<(), RepositoryError> { an_archive_keeps_its_first_contents("production/", over(Arc::new(InMemory::new()))).await }

#[property_test]
fn retention_leaves_the_newest_captures_the_held_ones_and_everything_it_cannot_judge(#[strategy = vec((0..4_i64, stored()), 0..8)] archives: Vec<(i64, Stored)>, #[strategy = 1..5_usize] keep: usize) {
    let stated = (0_u128..).zip(archives);
    let (half, whole): (Vec<_>, Vec<_>) = stated.map(|(id, (captured, stored))| (captured, id, stored)).partition(|(.., stored)| matches!(stored, Stored::Half));
    let mut complete = whole.into_iter().filter_map(|(captured, id, stored)| if let Stored::Whole(hold) = stored { Some((captured, id, hold)) } else { None }).collect::<Vec<_>>();
    complete.sort_unstable_by_key(|(captured, id, _)| Reverse((*captured, *id)));
    let outcome = ran(async {
        let (store, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let plain = over(Arc::clone(&store) as Arc<dyn ObjectStore>);
        let writer = repository(Arc::clone(&plain));
        let key = |id| writer.key(&orders, Uuid::from_u128(id));
        for (_, id, _) in &half {
            store.put(&key(*id).into(), PutPayload::from_static(b"half")).await?;
        }
        for (captured, id, _) in &complete {
            let (id, captured) = (Uuid::from_u128(*id), Timestamp::from_second(*captured)?);
            let Capture { subject, file, retain_until, .. } = capture(&orders, id, source.path());
            writer.save(Capture { subject, id, captured, description: &BTreeMap::from([("server", captured)]), file, retain_until }).await?;
        }
        let holds = complete.iter().filter_map(|(_, id, hold)| Some((key(*id), (*hold)?))).collect();
        let guarded = repository(Arc::new(Guarded { store: plain, holds, saved: BTreeMap::new(), may_read: true }));
        let one = NonZero::<usize>::MIN;
        let removed = guarded.retain(&orders, NonZero::new(keep).ok_or("an archive to keep")?, one).await?.len();
        let listed = guarded.list(Some(&orders), one).await?.into_iter().map(|archive| archive.id.as_u128()).collect::<Vec<_>>();
        Ok((removed, listed, store.list(None).try_collect::<Vec<_>>().await?.len()))
    })?;
    let kept = complete.iter().enumerate().filter(|(at, (.., hold))| *at < keep || *hold > Some(Hold::Until(Timestamp::UNIX_EPOCH)));
    let expected = kept.map(|(_, (_, id, _))| *id).collect::<Vec<_>>();
    let left = (complete.len() - expected.len(), expected.clone(), expected.len() + half.len());
    prop_assert_eq!(outcome, left);
}

#[property_test]
fn the_latest_archive_is_the_first_of_the_list_when_each_was_saved_after_its_capture(#[strategy = vec((0..6_i64, 0..4_i64), 0..8)] archives: Vec<(i64, i64)>) {
    let (latest, listed) = ran(latest_and_listed(&archives))?;
    prop_assert_eq!(latest, listed.first().copied());
}

#[property_test]
fn the_latest_archive_is_no_older_than_the_one_saved_last_when_a_clock_ran_ahead(#[strategy = vec((0..6_i64, -3..4_i64), 1..8)] archives: Vec<(i64, i64)>) {
    let (latest, _) = ran(latest_and_listed(&archives))?;
    let last = archives.iter().max_by_key(|(captured, lag)| (captured + lag, Reverse(*captured)));
    prop_assert!(latest >= last.map(|(captured, _)| *captured).map(|captured| (captured, 0)));
}

#[property_test]
fn a_subject_sees_and_removes_its_own_archives_alone(
    #[strategy = "[a-z0-9 ./=%é-]{1,6}"] service: String,
    #[strategy = "\\PC{1,6}"] name: String,
    #[strategy = "[a-z0-9 ./=%é-]{1,3}"] suffix: String,
) {
    let own = Subject { service: service.clone(), name: name.clone() };
    let subjects = [own.clone(), Subject { service: format!("{service}{suffix}"), name: name.clone() }, Subject { service, name: format!("{name}{suffix}") }];
    let outcome = ran(async {
        let (repository, source, one) = (repository(over(Arc::new(InMemory::new()))), file(b"archive")?, NonZero::<usize>::MIN);
        for subject in &subjects {
            repository.save(capture(subject, Uuid::nil(), source.path())).await?;
        }
        let listed = repository.list(Some(&own), one).await?;
        repository.remove(&listed, one).await?;
        Ok((listed, repository.list(None, one).await?))
    })?;
    let (listed, left) = outcome;
    prop_assert_eq!(listed.iter().map(|archive| &archive.subject).collect::<Vec<_>>(), [&own]);
    prop_assert_eq!(left.iter().map(|archive| &archive.subject).collect::<BTreeSet<_>>(), subjects[1..].iter().collect::<BTreeSet<_>>());
}

#[property_test]
fn a_description_is_stored_in_printable_ascii_and_read_back_unchanged(description: String) {
    let outcome = ran(async {
        let (store, orders, source) = (Arc::new(InMemory::new()), subject("orders"), file(b"archive")?);
        let repository = repository(over(Arc::clone(&store) as Arc<dyn ObjectStore>));
        repository.save(Capture { description: &*description, ..capture(&orders, Uuid::nil(), source.path()) }).await?;
        let sent = store.get(&repository.key(&orders, Uuid::nil()).into()).await?.attributes.iter().map(|(_, value)| value.to_string()).collect::<String>();
        let found = repository.find(&orders, Uuid::nil()).await?.ok_or("an archive")?;
        Ok((sent, found.read_description::<String>()?))
    })?;
    let (sent, read) = outcome;
    prop_assert!(sent.bytes().all(|byte| matches!(byte, b' '..=b'~')), "{sent}");
    prop_assert_eq!(read, description);
}

#[tokio::test]
async fn a_description_of_another_program_names_its_archive_and_field() -> Result<(), RepositoryError> {
    let (repository, orders, archived) = (repository(over(Arc::new(InMemory::new()))), subject("orders"), file(b"archive")?);
    let stated = Capture { subject: &orders, id: Uuid::nil(), captured: Timestamp::UNIX_EPOCH, description: &BTreeMap::from([("system", "seven")]), file: archived.path(), retain_until: None };
    let read = repository.save(stated).await?.read_description::<BTreeMap<String, u64>>();
    assert_matches!(read, Err(RepositoryError::Description { subject, id, source }) if subject == orders && id.is_nil() && source.path().to_string() == "system");
    Ok(())
}

#[tokio::test]
async fn damaged_contents_are_refused_and_the_next_archive_opens_into_the_same_file() -> Result<(), Failure> {
    let store = Arc::new(InMemory::new());
    let (repository, orders) = (repository(over(Arc::clone(&store) as Arc<dyn ObjectStore>)), subject("orders"));
    let [long, short] = [contents(200_001), contents(9)];
    let [damaged, whole] = [(1, file(&long)?), (2, file(&short)?)].map(|(id, source)| (Uuid::from_u128(id), source));
    let archive = repository.save(capture(&orders, damaged.0, damaged.1.path())).await?;
    let next = repository.save(capture(&orders, whole.0, whole.1.path())).await?;
    let key = Path::from(repository.key(&orders, damaged.0));
    let attributes = store.get(&key).await?.attributes;
    let mut rotten = long;
    rotten.iter_mut().skip(100_000).take(1).for_each(|byte| *byte ^= 1);
    store.put_opts(&key, rotten.into(), PutOptions { attributes, ..PutOptions::default() }).await?;

    let copy = tempfile::NamedTempFile::new()?;
    let refused = repository.open(&archive, copy.as_file().try_clone()?).await;
    assert_matches!(refused, Err(RepositoryError::Damaged { id, .. }) if id == damaged.0);
    repository.open(&next, copy.as_file().try_clone()?).await?;
    assert!(fs_err::read(copy.path())? == short, "the file holds more than the archive");
    Ok(())
}

#[tokio::test]
async fn a_login_that_may_only_create_archives_makes_backups() -> Result<(), RepositoryError> {
    let (orders, source) = (subject("orders"), file(b"archive")?);
    let writer = repository(Arc::new(Guarded { store: over(Arc::new(InMemory::new())), holds: BTreeMap::new(), saved: BTreeMap::new(), may_read: false }));
    let save = async || writer.save(capture(&orders, Uuid::nil(), source.path())).await;
    assert_eq!(save().await?.bytes, 7, "the archive comes from what was sent");
    assert_matches!(save().await, Err(RepositoryError::Storage(_)), "nobody can say whose archive holds the key");
    Ok(())
}
