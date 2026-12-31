use core::{assert_matches, error::Error, future::ready, ops::Deref, pin::pin, time::Duration};
use std::{io, path::Path};

use futures::{StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_backup::{Archive, ArchiveId, Capture, Expiry, Hold, Need, Policy, Problem, Pruned, Repository, RepositoryError, Store, Subject, Versions};
use zirbana_faults::Failpoint;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Archives {
    pub repository: Repository,
    pub subject: Subject,
    pub source: NamedTempFile,
}

impl Archives {
    pub fn new(store: Store) -> io::Result<Self> { Ok(Self { repository: Repository::new(store, "production"), subject: subject("orders"), source: file(b"archive")? }) }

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

// --- [FIXTURES] ------------------------------------------------------------------------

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

pub async fn read(repository: &Repository, archive: &Archive) -> Result<Vec<u8>, RepositoryError> { Ok(fs_err::read(repository.download(archive, NamedTempFile::new()?).await?.path())?) }

// --- [RETENTION]

pub async fn prune(repository: &Repository, subject: &Subject, keep: Duration) -> Result<Pruned, RepositoryError> {
    prune_by(repository, subject, Policy { keep, idle: Duration::MAX }, || true, |_| false).await
}

pub async fn prune_by(repository: &Repository, subject: &Subject, policy: Policy, admit: impl Fn() -> bool, has_ended: impl Fn(Uuid) -> bool) -> Result<Pruned, RepositoryError> {
    let (admit, has_ended) = (|| ready(admit()), |request| ready(has_ended(request)));
    let mut pruning = pin!(repository.prune([subject], policy, &admit, &has_ended));
    pruning.next().await.map_or_else(|| Err(io::Error::from(io::ErrorKind::UnexpectedEof).into()), |(_, pruned)| pruned)
}

// --- [STORE_CONTRACT]

pub async fn a_store_keeps_what_a_backup_reports(store: Store, large: &[u8]) -> Result<(), RepositoryError> {
    an_archive_keeps_its_first_contents("sequence/", store.clone()).await?;
    a_cut_backup_keeps_what_it_reports(&Failpoint::off(), "kept", store.clone(), store, large).await
}

pub async fn a_cut_backup_keeps_what_it_reports(point: &Failpoint, prefix: &str, store: Store, interrupted: Store, large: &[u8]) -> Result<(), RepositoryError> {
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
    let outcome = point.run(backup(&interrupted)).await;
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
        assert_matches!((current.archives.as_slice(), current.unread.as_slice()), ([newest, previous], []) if [newest.id, previous.id] == [third, second], "one day of archives after {outcome:?}");
        for (archive, original) in current.archives.iter().zip([large, small.as_slice()]) {
            assert!(read(&repository, archive).await? == *original, "archive {} differs from its file", archive.id);
        }
    }
    assert_eq!(repository.list(None, Versions::Current).await?.archives.len(), 3, "retention preserves the other database");
    Ok(())
}

async fn an_archive_keeps_its_first_contents(prefix: &str, store: Store) -> Result<(), RepositoryError> {
    let (repository, orders) = (Repository::new(store, prefix), subject("orders"));
    for length in [200_001, 1, 0] {
        let (id, original) = (Uuid::new_v4(), contents(length));
        let (source, longer) = (file(&original)?, file(&contents(length + 1))?);
        let changed = original.split_last().map(|(last, rest)| file(&[rest, &[last ^ 1]].concat())).transpose()?;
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
        let damaged = Archive { sha256: [0; 32], ..saved.clone() };
        let unread = read(&repository, &damaged).await;
        assert_matches!(unread, Err(RepositoryError::Archive { problem: Problem::Damaged { actual }, .. }) if actual == saved.sha256, "{length} bytes under another digest");
        assert!(read(&repository, &saved).await? == original, "restored file differs from {length} archived bytes");
    }
    Ok(())
}

pub async fn a_lock_starts_with_the_upload_and_never_gets_shorter(store: Store, contents: &[u8]) -> Result<(), Box<dyn Error>> {
    let (repository, orders, id, source) = (Repository::new(store, "locked"), subject("orders"), Uuid::new_v4(), file(contents)?);
    let [week, month, year] = [7, 30, 365].map(|days| Timestamp::now() + SignedDuration::from_hours(24 * days));
    let whole = |until: Timestamp| Timestamp::from_second(until.as_second() + i64::from(until.subsec_nanosecond() > 0)).map(Hold::Until);
    let save = async |retain_until| repository.save(Capture { retain_until: Some(retain_until), ..capture(&orders, id, source.path()) }).await;
    assert!(repository.has_object_lock().await?, "the bucket locks single objects");

    let locked = save(month).await?;
    let selected = ArchiveId::from(&locked);
    let hold = async || Ok::<_, RepositoryError>(repository.find(&orders, &selected).await?.and_then(|archive| archive.hold));
    assert_eq!((locked.hold, hold().await?), (Some(whole(month)?), Some(whole(month)?)), "the lock of a new archive");
    for (until, end) in [(week, month), (year, year), (month, year)] {
        let extended = repository.retain_until(&locked, until).await?;
        assert_eq!((extended.hold, hold().await?), (Some(whole(end)?), Some(whole(end)?)), "a lock until {until}");
    }
    assert_eq!((save(week).await?.hold, hold().await?), (Some(whole(year)?), Some(whole(year)?)), "a repeated save");
    let (removed, end) = (repository.remove(&orders, &selected).await, whole(year)?);
    assert_matches!(removed, Err(RepositoryError::Archive { problem: Problem::Needed(Need::Held(hold)), .. }) if hold == end, "a locked archive");
    let current = repository.list(Some(&orders), Versions::Current).await?.archives;
    assert!(current.iter().map(ArchiveId::from).any(|archive| archive == selected), "a refused removal hides the archive: {current:?}");
    assert!(read(&repository, &locked).await? == contents, "the locked archive differs from its file");
    Ok(())
}
