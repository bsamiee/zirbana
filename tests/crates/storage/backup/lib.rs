use core::{assert_matches, num::NonZero, time::Duration};
use std::{io, path::Path, sync::Arc};

use jiff::Timestamp;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_backup::{Archive, ArchiveFormat, Capture, Repository, RepositoryError, Store, Subject};
use zirbana_faults::Line;

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [CAPTURES]

pub const FORMAT: ArchiveFormat = ArchiveFormat { content_type: "application/x-tar", metadata_name: "source" };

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
    Capture { subject, id, captured: Timestamp::UNIX_EPOCH, is_scheduled: true, description: "primary", file, retain_until: None }
}

pub async fn opened(repository: &Repository, archive: &Archive) -> Result<Vec<u8>, RepositoryError> {
    let copy = NamedTempFile::new()?;
    repository.open(archive, copy.reopen()?).await?;
    Ok(fs_err::read(copy.path())?)
}

// --- [STORE_CONTRACT]

pub async fn a_cut_backup_keeps_what_it_reports(line: &Line, prefix: &str, store: Arc<dyn Store>, interrupted: Arc<dyn Store>) -> Result<(), RepositoryError> {
    let [repository, interrupted] = [store, interrupted].map(|backend| Repository::new(backend, prefix.to_owned(), FORMAT));
    let ([orders, mail], [first, second, third]) = (["orders", "mail"].map(subject), [1, 2, 3].map(Uuid::from_u128));
    let (small, large) = (contents(9), contents(1 << 16).repeat(17 * 16 + 1));
    let [earlier, latest] = [file(&small)?, file(&large)?];
    let (day, one) = (Duration::from_hours(24), NonZero::<usize>::MIN);
    for (subject, id, offset) in [(&orders, first, 0), (&orders, second, 1), (&mail, first, 0)] {
        repository.save(Capture { captured: Timestamp::UNIX_EPOCH + day * offset, ..capture(subject, id, earlier.path()) }).await?;
    }
    let backup = async |target: &Repository| {
        target.discard_unfinished(&orders, |upload, _| upload == third, one).await?;
        let saved = target.save(Capture { captured: Timestamp::UNIX_EPOCH + day * 2, ..capture(&orders, third, latest.path()) }).await?;
        target.retain(&saved, day, one).await
    };
    let outcome = line.until_killed(backup(&interrupted)).await;
    let (listed, _) = repository.list(Some(&orders), one).await?;
    assert!(listed.len() >= 2, "{} archives remain after {outcome:?}", listed.len());
    for archive in &listed {
        let bytes = opened(&repository, archive).await?;
        assert_eq!((archive.description.as_str(), archive.bytes), (Some("primary"), bytes.len() as u64), "metadata of {} after {outcome:?}", archive.id);
        assert!(bytes == small || bytes == large, "archive {} differs from its source after {outcome:?}", archive.id);
    }
    for _ in 0..2 {
        backup(&repository).await?;
        let (kept, unread) = repository.list(Some(&orders), one).await?;
        assert_matches!((kept.as_slice(), unread.as_slice()), ([newest, previous], []) if [newest.id, previous.id] == [third, second], "one day of archives after {outcome:?}");
        for (archive, original) in kept.iter().zip([&large, &small]) {
            assert!(opened(&repository, archive).await? == *original, "archive {} differs from its file", archive.id);
        }
    }
    assert_eq!(repository.list(None, one).await?.0.len(), 3, "retention preserves the other database");
    Ok(())
}

pub async fn an_archive_keeps_its_first_contents(prefix: &str, store: Arc<dyn Store>) -> Result<(), RepositoryError> {
    let (repository, orders, copy) = (Repository::new(store, prefix.to_owned(), FORMAT), subject("orders"), NamedTempFile::new()?);
    for length in [200_001, 1, 0] {
        let (id, original) = (Uuid::new_v4(), contents(length));
        let (source, longer) = (file(&original)?, file(&contents(length + 1))?);
        let changed = original.split_last().map(|(last, rest)| file(&[rest, &[last ^ 1]].concat())).transpose()?;
        let first = || Capture { description: "größe 𝄞 \u{7f}", ..capture(&orders, id, source.path()) };
        let saved = repository.save(first()).await?;
        assert_eq!(repository.save(first()).await?, saved, "{length} bytes saved again");
        assert_eq!(repository.find(&orders, id).await?.as_ref(), Some(&saved), "{length} bytes read back");
        let others =
            [Capture { file: longer.path(), ..first() }, Capture { description: "replica", ..first() }, Capture { captured: Timestamp::MAX, ..first() }, Capture { is_scheduled: false, ..first() }];
        for other in others.into_iter().chain(changed.as_ref().map(|changed| Capture { file: changed.path(), ..first() })) {
            let stated = format!("{other:?}");
            assert_matches!(repository.save(other).await, Err(RepositoryError::Conflict { id: refused, .. }) if refused == id, "{stated} over {length} bytes");
        }
        let damaged = Archive { sha256: String::new(), ..saved.clone() };
        let refused = repository.open(&damaged, copy.as_file().try_clone()?).await;
        assert_matches!(refused, Err(RepositoryError::Damaged { id: named, .. }) if named == id, "digest mismatch for {length} bytes");
        repository.open(&saved, copy.as_file().try_clone()?).await?;
        assert!(fs_err::read(copy.path())? == original, "restored file differs from {length} archived bytes");
    }
    Ok(())
}
