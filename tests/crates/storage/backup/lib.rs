use core::{assert_matches, num::NonZero, time::Duration};
use std::{io, path::Path};

use jiff::Timestamp;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_backup::{Archive, Capture, Expiry, Repository, RepositoryError, Store, Subject, Versions};
use zirbana_faults::Line;

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [CAPTURES]

#[must_use]
pub fn subject(name: &str) -> Subject { Subject { service: "postgres".to_owned(), name: name.to_owned() } }

#[must_use]
pub fn contents(length: usize) -> Vec<u8> { (1_u32..).flat_map(u32::to_le_bytes).take(length).collect() }

pub fn file(contents: &[u8]) -> io::Result<NamedTempFile> {
    let file = NamedTempFile::new()?;
    fs_err::write(file.path(), contents)?;
    Ok(file)
}

#[must_use]
pub const fn capture<'archive>(subject: &'archive Subject, id: Uuid, file: &'archive Path) -> Capture<'archive, str> {
    Capture { subject, id, captured: Timestamp::UNIX_EPOCH, expiry: Expiry::Scheduled, description: "primary", file, content_type: "application/x-tar", retain_until: None }
}

pub async fn read(repository: &Repository, archive: &Archive) -> Result<Vec<u8>, RepositoryError> { Ok(fs_err::read(repository.download(archive, NamedTempFile::new()?).await?.path())?) }

// --- [STORE_CONTRACT]

pub async fn a_cut_backup_keeps_what_it_reports(line: &Line, prefix: &str, store: Store, interrupted: Store, large: &[u8]) -> Result<(), RepositoryError> {
    let [repository, interrupted] = [store, interrupted].map(|store| Repository::new(store, prefix.to_owned()));
    let ([orders, mail], [first, second, third]) = (["orders", "mail"].map(subject), [1, 2, 3].map(Uuid::from_u128));
    let small = contents(9);
    let [earlier, latest] = [file(&small)?, file(large)?];
    let (day, one) = (Duration::from_hours(24), NonZero::<usize>::MIN);
    for (subject, id, offset) in [(&orders, first, 0), (&orders, second, 1), (&mail, first, 0)] {
        repository.save(Capture { captured: Timestamp::UNIX_EPOCH + day * offset, ..capture(subject, id, earlier.path()) }).await?;
    }
    let backup = async |target: &Repository| {
        target.discard_unfinished(&orders, |upload, _| upload == third, one).await?;
        target.save(Capture { captured: Timestamp::UNIX_EPOCH + day * 2, ..capture(&orders, third, latest.path()) }).await?;
        target.prune(&orders, day, one).await
    };
    let outcome = line.until_killed(backup(&interrupted)).await;
    let listing = repository.list(Some(&orders), Versions::Current, one).await?;
    assert!(listing.archives.len() >= 2, "{} archives remain after {outcome:?}", listing.archives.len());
    for archive in &listing.archives {
        let bytes = read(&repository, archive).await?;
        assert_eq!((archive.description.as_str(), archive.bytes), (Some("primary"), bytes.len() as u64), "metadata of {} after {outcome:?}", archive.id);
        assert!(bytes == small || bytes == large, "archive {} differs from its source after {outcome:?}", archive.id);
    }
    for _ in 0..2 {
        assert_matches!(backup(&repository).await?.failures.as_slice(), [], "retention finishes after {outcome:?}");
        let current = repository.list(Some(&orders), Versions::Current, one).await?;
        assert_matches!((current.archives.as_slice(), current.unread.as_slice()), ([newest, previous], []) if [newest.id, previous.id] == [third, second], "one day of archives after {outcome:?}");
        for (archive, original) in current.archives.iter().zip([large, small.as_slice()]) {
            assert!(read(&repository, archive).await? == *original, "archive {} differs from its file", archive.id);
        }
    }
    assert_eq!(repository.list(None, Versions::Current, one).await?.archives.len(), 3, "retention preserves the other database");
    Ok(())
}

pub async fn an_archive_keeps_its_first_contents(prefix: &str, store: Store) -> Result<(), RepositoryError> {
    let (repository, orders) = (Repository::new(store, prefix.to_owned()), subject("orders"));
    for length in [200_001, 1, 0] {
        let (id, original) = (Uuid::new_v4(), contents(length));
        let (source, longer) = (file(&original)?, file(&contents(length + 1))?);
        let changed = original.split_last().map(|(last, rest)| file(&[rest, &[last ^ 1]].concat())).transpose()?;
        let first = || Capture { description: "größe 𝄞 \u{7f}", ..capture(&orders, id, source.path()) };
        let saved = repository.save(first()).await?;
        assert_eq!(repository.save(first()).await?, saved, "{length} bytes saved again");
        assert_eq!(repository.find(&orders, id, None).await?.as_ref(), Some(&saved), "{length} bytes read back");
        let others =
            [Capture { file: longer.path(), ..first() }, Capture { description: "replica", ..first() }, Capture { captured: Timestamp::MAX, ..first() }, Capture { expiry: Expiry::Never, ..first() }];
        for other in others.into_iter().chain(changed.as_ref().map(|changed| Capture { file: changed.path(), ..first() })) {
            let attempt = format!("{other:?}");
            assert_matches!(repository.save(other).await, Err(RepositoryError::Conflict { id: refused, .. }) if refused == id, "{attempt} over {length} bytes");
        }
        let damaged = Archive { sha256: [0; 32], ..saved.clone() };
        assert_matches!(read(&repository, &damaged).await, Err(RepositoryError::Damaged { id: refused, .. }) if refused == id, "digest mismatch for {length} bytes");
        assert!(read(&repository, &saved).await? == original, "restored file differs from {length} archived bytes");
    }
    Ok(())
}
