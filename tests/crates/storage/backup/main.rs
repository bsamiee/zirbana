use core::error::Error;
use core::num::NonZero;
use core::{assert_matches, fmt};
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::{self, BoxStream};
use futures::{StreamExt, TryStreamExt};
use object_store::memory::InMemory;
use object_store::path::Path;
use object_store::{
    CopyOptions, GetOptions, GetResult, ListResult, MultipartUpload, ObjectMeta, ObjectStore, ObjectStoreExt, PutMultipartOptions, PutOptions, PutPayload, PutResult, Result, UploadPart,
};
use proptest::collection::vec;
use proptest::prelude::*;
use proptest::property_test;
use rstest::rstest;
use uuid::Uuid;
use zirbana_accounts::Provider;
use zirbana_backup::{Objects, Repository, RepositoryError, Store, Subject};
use zirbana_backup_tests::{FORMAT, a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, contents, file, opened, subject};
use zirbana_faults::{Broken, Fault, Line, ran, sweep};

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

fn repository(store: Arc<InMemory>) -> Repository<String> { Repository::new(over(store), "production/".to_owned(), FORMAT) }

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
fn retention_leaves_the_newest_complete_archives_and_everything_it_cannot_judge(#[strategy = vec(any::<bool>(), 0..8)] archives: Vec<bool>, #[strategy = 1..5_usize] keep: usize) {
    let kept = ran(async {
        let store = Arc::new(InMemory::new());
        let (repository, orders, source) = (repository(Arc::clone(&store)), subject("orders"), file(b"archive")?);
        for (id, is_complete) in (0..).map(Uuid::from_u128).zip(&archives) {
            if *is_complete {
                repository.save(&orders, id, &"primary".to_owned(), source.path(), None).await?;
            } else {
                store.put(&repository.key(&orders, id).into(), PutPayload::from_static(b"half")).await?;
            }
        }
        repository.retain(&orders, NonZero::new(keep).ok_or("an archive to keep")?, NonZero::<usize>::MIN).await?;
        Ok(repository.list(Some(&orders)).await?.into_iter().map(|archive| archive.id.as_u128()).collect::<BTreeSet<_>>())
    })?;
    let (complete, incomplete): (Vec<_>, Vec<_>) = (0_u128..).zip(&archives).partition(|(_, is_complete)| **is_complete);
    let expected = complete.into_iter().rev().take(keep).chain(incomplete).map(|(id, _)| id).collect::<BTreeSet<_>>();
    prop_assert_eq!(kept, expected);
}

#[property_test]
fn every_saved_archive_is_listed_under_its_own_name(#[strategy = "[a-z0-9 ./=%é-]{1,6}"] service: String, #[strategy = "\\PC{1,6}"] name: String) {
    let saved = Subject { service, name };
    let (own, all) = ran(async {
        let repository = repository(Arc::new(InMemory::new()));
        repository.save(&saved, Uuid::nil(), &"primary".to_owned(), file(b"archive")?.path(), None).await?;
        Ok((repository.list(Some(&saved)).await?, repository.list(None).await?))
    })?;
    prop_assert_eq!(own.iter().map(|archive| &archive.subject).collect::<Vec<_>>(), [&saved]);
    prop_assert_eq!(own, all);
}

#[tokio::test]
async fn an_archive_whose_bytes_changed_in_the_store_is_not_opened() -> Result<(), Failure> {
    let store = Arc::new(InMemory::new());
    let (repository, orders, id) = (repository(Arc::clone(&store)), subject("orders"), Uuid::nil());
    let mut bytes = contents(200_001);
    repository.save(&orders, id, &"primary".to_owned(), file(&bytes)?.path(), None).await?;
    let key = Path::from(repository.key(&orders, id));
    let attributes = store.get(&key).await?.attributes;
    bytes.iter_mut().skip(100_000).take(1).for_each(|byte| *byte ^= 1);
    store.put_opts(&key, bytes.into(), PutOptions { attributes, ..PutOptions::default() }).await?;
    assert_matches!(opened(&repository, &orders, id).await, Err(RepositoryError::Conflict { .. }));
    Ok(())
}
