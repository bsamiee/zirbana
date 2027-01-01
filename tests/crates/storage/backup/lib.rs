#![feature(default_field_values)]

use core::{assert_matches, error::Error, future::ready, ops::Deref, time::Duration};
use std::{io, path::Path};

use futures::future::{LocalBoxFuture, join_all};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_backup::{Archive, Capture, Expiry, Hold, Need, Policy, Problem, Pruned, Repository, RepositoryError, Store, Subject, Versions};

// --- [MODULES] -------------------------------------------------------------------------

mod server;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Archives {
    pub repository: Repository,
    pub subject: Subject,
    pub source: NamedTempFile,
}

impl Archives {
    pub fn new(store: Store) -> io::Result<Self> { Ok(Self { repository: Repository::new(store, "production"), subject: subject("orders"), source: file(b"archive")? }) }
    pub fn of(self, contents: &[u8]) -> io::Result<Self> { Ok(Self { source: file(contents)?, ..self }) }

    pub fn capture(&self, slot: u64) -> Capture<'_, str> {
        Capture { captured: Timestamp::UNIX_EPOCH + Duration::from_secs(slot), ..capture(&self.subject, Uuid::from_u128(slot.into()), self.source.path()) }
    }

    pub async fn saved<const COUNT: usize>(&self, slots: [u64; COUNT]) -> Result<[Archive; COUNT], RepositoryError> {
        let saved = stream::iter(slots).then(async |slot| self.save(self.capture(slot)).await).try_collect::<Vec<_>>().await?;
        saved.try_into().map_err(|_| io::Error::from(io::ErrorKind::UnexpectedEof).into())
    }

    pub async fn expire(&self) -> Result<Pruned, RepositoryError> { prune(self, &self.subject, Duration::ZERO).await }
}

impl Deref for Archives {
    type Target = Repository;

    fn deref(&self) -> &Repository { &self.repository }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CAPTURES]

pub fn subject(name: &str) -> Subject { Subject { service: "postgres".to_owned(), name: name.to_owned() } }
pub fn contents(length: usize) -> Vec<u8> { (1_u32..).flat_map(u32::to_le_bytes).take(length).collect() }

pub fn file(contents: &[u8]) -> io::Result<NamedTempFile> {
    let file = NamedTempFile::new()?;
    fs_err::write(file.path(), contents)?;
    Ok(file)
}

pub const fn capture<'archive>(subject: &'archive Subject, id: Uuid, file: &'archive Path) -> Capture<'archive, str> {
    Capture { subject, id, captured: Timestamp::UNIX_EPOCH, expiry: Expiry::Scheduled, description: "primary", file, content_type: "application/x-tar", retain_until: None }
}

pub async fn read(repository: &Repository, archive: &Archive) -> Result<Vec<u8>, RepositoryError> { Ok(fs_err::read(repository.download(archive, NamedTempFile::new()?).await?.file.path())?) }

// --- [RETENTION]

pub async fn prune(repository: &Repository, subject: &Subject, keep: Duration) -> Result<Pruned, RepositoryError> {
    prune_by(repository, subject, Policy { keep, idle: Duration::MAX }, || true, |_| false).await
}

pub async fn prune_by(repository: &Repository, subject: &Subject, policy: Policy, admit: impl Fn() -> bool, has_ended: impl Fn(Uuid) -> bool) -> Result<Pruned, RepositoryError> {
    repository.prune(subject, policy, || ready(admit()), |request| ready(has_ended(request))).await
}

// --- [CONTRACT]

pub async fn keeps_the_contract(store: Store, large: &[u8]) -> Result<(), Box<dyn Error>> {
    let repository = Repository::new(store.clone(), "sequence/");
    for length in [200_001, 1, 0] {
        keeps_its_first_contents(&repository, length).await?;
    }
    a_cut_backup_keeps_what_it_reports(store.clone(), store.clone(), "kept", large, async |backup| Some(backup.await)).await?;

    let repository = Repository::new(store, "locked");
    if repository.has_object_lock().await? {
        return holds_its_archives(&repository, &[b"archive", large]).await;
    }
    let (orders, source) = (subject("orders"), file(b"archive")?);
    let refused = repository.save(Capture { retain_until: Some(Timestamp::now()), ..capture(&orders, Uuid::nil(), source.path()) }).await;
    assert_matches!(refused, Err(RepositoryError::Storage(ProviderError::Refused { refusal: Refusal::Unsupported(_), .. })), "a lock the store cannot keep");
    assert_eq!(repository.find(&orders, &Uuid::nil().into()).await?, None, "refused before the upload");
    Ok(())
}

pub async fn a_cut_backup_keeps_what_it_reports(
    store: Store,
    interrupted: Store,
    prefix: &str,
    large: &[u8],
    cut: impl AsyncFnOnce(LocalBoxFuture<'_, Result<Pruned, RepositoryError>>) -> Option<Result<Pruned, RepositoryError>>,
) -> Result<(), RepositoryError> {
    let [repository, interrupted] = [store, interrupted].map(|store| Repository::new(store, prefix));
    let ([orders, mail], [first, second, third]) = (["orders", "mail"].map(subject), [1, 2, 3].map(Uuid::from_u128));
    let small = contents(9);
    let [earlier, latest] = [file(&small)?, file(large)?];
    let day = Duration::from_hours(24);
    for (subject, id, offset) in [(&orders, first, 0), (&orders, second, 1), (&mail, first, 0)] {
        repository.save(Capture { captured: Timestamp::UNIX_EPOCH + day * offset, ..capture(subject, id, earlier.path()) }).await?;
    }
    let backup = async |target: &Repository| {
        target.save(Capture { captured: Timestamp::UNIX_EPOCH + day * 2, ..capture(&orders, third, latest.path()) }).await?;
        prune(target, &orders, day).await
    };
    let outcome = cut(backup(&interrupted).boxed_local()).await;
    let listing = repository.list(Some(&orders), Versions::Current).await?;
    assert!(listing.archives.len() >= 2, "{} archives remain after {outcome:?}", listing.archives.len());
    for archive in &listing.archives {
        let bytes = read(&repository, archive).await?;
        assert_eq!((archive.description.as_str(), archive.bytes), (Some("primary"), bytes.len() as u64), "metadata of {} after {outcome:?}", archive.id);
        assert!(bytes == small || bytes == large, "archive {} differs from its source after {outcome:?}", archive.id);
    }
    for _ in 0..2 {
        assert_matches!(backup(&repository).await?.findings.as_slice(), [], "retention finishes after {outcome:?}");
        let current = repository.list(Some(&orders), Versions::Current).await?;
        assert_matches!(
            (current.archives.as_slice(), current.unread.as_slice()),
            ([newest, previous], []) if [newest.id.uuid, previous.id.uuid] == [third, second],
            "one day of archives after {outcome:?}",
        );
        for (archive, original) in current.archives.iter().zip([large, small.as_slice()]) {
            assert!(read(&repository, archive).await? == *original, "archive {} differs from its file", archive.id);
        }
        if current.archives.iter().any(|archive| archive.id.version.is_some()) {
            assert_eq!(repository.list(Some(&orders), Versions::All).await?.archives, current.archives, "former versions are left after {outcome:?}");
        }
    }
    assert_eq!(repository.list(None, Versions::Current).await?.archives.len(), 3, "retention preserves the other database");
    Ok(())
}

async fn holds_its_archives(repository: &Repository, sizes: &[&[u8]]) -> Result<(), Box<dyn Error>> {
    let orders = subject("orders");
    let [week, month, year] = [7, 30, 365].map(|days| Timestamp::now() + SignedDuration::from_hours(24 * days));
    let whole = |until: Timestamp| Timestamp::from_second(until.as_second() + i64::from(until.subsec_nanosecond() > 0)).map(Hold::Until);
    for contents in sizes {
        let (id, source) = (Uuid::new_v4(), file(contents)?);
        let save = async |retain_until| repository.save(Capture { retain_until: Some(retain_until), ..capture(&orders, id, source.path()) }).await;
        let locked = save(month).await?;
        let selected = locked.id.clone().into();
        let hold = async || Ok::<_, RepositoryError>(repository.find(&orders, &selected).await?.and_then(|archive| archive.hold));
        assert_eq!((locked.hold, hold().await?), (Some(whole(month)?), Some(whole(month)?)), "the lock of a new archive");
        for (until, end) in [(week, month), (year, year), (month, year)] {
            let extended = repository.retain_until(&locked, until).await?;
            assert_eq!((extended.hold, hold().await?), (Some(whole(end)?), Some(whole(end)?)), "a lock until {until}");
        }
        assert_eq!((save(week).await?.hold, hold().await?), (Some(whole(year)?), Some(whole(year)?)), "a repeated save");
        let (removed, end) = (repository.remove(&orders, &locked.id).await, whole(year)?);
        assert_matches!(removed, Err(RepositoryError::Archive { problem: Problem::Needed(Need::Held(hold)), .. }) if hold == end, "a locked archive");
        let current = repository.list(Some(&orders), Versions::Current).await?.archives;
        assert!(current.iter().any(|archive| archive.id == locked.id), "a refused removal hides the archive: {current:?}");
        assert!(read(repository, &locked).await? == *contents, "the locked archive differs from its file");
    }
    Ok(())
}

async fn keeps_its_first_contents(repository: &Repository, length: usize) -> Result<(), RepositoryError> {
    let (orders, [id, contested], original) = (subject("orders"), [(); 2].map(|()| Uuid::new_v4()), contents(length));
    let (source, longer) = (file(&original)?, file(&contents(length + 1))?);
    let changed = original.split_last().map(|(last, rest)| file(&[rest, &[last ^ 1]].concat())).transpose()?;
    let rivals = join_all([&source, &longer].map(|file| repository.save(capture(&orders, contested, file.path())))).await;
    let stored = repository.find(&orders, &contested.into()).await?;
    assert_eq!(rivals.iter().flatten().map(Some).collect::<Vec<_>>(), [stored.as_ref()], "two programs save {length} bytes and one more under one ID: {rivals:?}");
    let first = || Capture { description: "größe 𝄞 \u{7f}", ..capture(&orders, id, source.path()) };
    let saved = repository.save(first()).await?;
    assert_eq!(repository.save(first()).await?, saved, "{length} bytes saved again");
    assert_eq!(repository.find(&orders, &id.into()).await?.as_ref(), Some(&saved), "{length} bytes read back");
    let others =
        [Capture { file: longer.path(), ..first() }, Capture { description: "replica", ..first() }, Capture { captured: Timestamp::MAX, ..first() }, Capture { expiry: Expiry::Never, ..first() }];
    for other in others.into_iter().chain(changed.as_ref().map(|changed| Capture { file: changed.path(), ..first() })) {
        let attempt = format!("{other:?}");
        assert_matches!(repository.save(other).await, Err(RepositoryError::Archive { id: refused, problem: Problem::Conflict, .. }) if refused == id, "{attempt} over {length} bytes");
    }
    let damaged = read(repository, &Archive { sha256: [0; 32], ..saved.clone() }).await;
    assert_matches!(damaged, Err(RepositoryError::Archive { problem: Problem::Damaged { actual }, .. }) if actual == saved.sha256, "{length} bytes under another digest");
    assert!(read(repository, &saved).await? == original, "restored file differs from {length} archived bytes");
    Ok(())
}

// --- [EXPORTS] -------------------------------------------------------------------------

pub use server::{ArchiveStore, Interception, StoreCall, StoreProxy};
