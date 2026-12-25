use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::Path;
use std::sync::Arc;

use jiff::Timestamp;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_backup::{Archive, ArchiveFormat, Capture, Repository, RepositoryError, Store, Subject};
use zirbana_faults::Line;

// --- [FIXTURES] ------------------------------------------------------------------------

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

// --- [CONTRACT]

pub async fn a_cut_backup_keeps_what_it_reports(line: &Line, prefix: &str, whole: Arc<dyn Store>, cut: Arc<dyn Store>) -> Result<(), RepositoryError> {
    let [whole, cut] = [whole, cut].map(|store| Repository::new(store, prefix.to_owned(), FORMAT));
    let ([orders, mail], [first, second, third]) = (["orders", "mail"].map(subject), [1, 2, 3].map(Uuid::from_u128));
    let (small, large) = (contents(9), contents(1 << 16).repeat(17 * 16 + 1));
    let [earlier, latest] = [file(&small)?, file(&large)?];
    let days = |count: u64| Timestamp::UNIX_EPOCH + Duration::from_hours(24 * count);
    for (subject, id, day) in [(&orders, first, 0), (&orders, second, 1), (&mail, first, 0)] {
        whole.save(Capture { captured: days(day), ..capture(subject, id, earlier.path()) }).await?;
    }
    let run = async |repository: &Repository| {
        repository.discard_unfinished(&orders, |upload, _| upload == third, NonZero::<usize>::MIN).await?;
        let saved = repository.save(Capture { captured: days(2), ..capture(&orders, third, latest.path()) }).await?;
        repository.retain(&saved, Duration::from_hours(24), NonZero::<usize>::MIN).await
    };
    let ended = line.until_killed(run(&cut)).await;
    let (listed, _) = whole.list(Some(&orders), NonZero::<usize>::MIN).await?;
    assert!(listed.len() >= 2, "{} archives are left after {ended:?}", listed.len());
    for archive in &listed {
        let bytes = opened(&whole, archive).await?;
        assert!(archive.description == "primary" && bytes.len() as u64 == archive.bytes && [&small, &large].contains(&&bytes), "archive {} is no copy of its file after {ended:?}", archive.id);
    }
    for _ in 0..2 {
        run(&whole).await?;
        let (kept, unread) = whole.list(Some(&orders), NonZero::<usize>::MIN).await?;
        assert_eq!(
            (kept.iter().map(|archive| archive.id).collect::<Vec<_>>(), unread.iter().map(|unread| unread.id).collect::<Vec<_>>()),
            (vec![third, second], Vec::new()),
            "what is no older than a day stays after {ended:?}"
        );
        for (archive, original) in kept.iter().zip([&large, &small]) {
            assert!(opened(&whole, archive).await? == *original, "archive {} differs from its file", archive.id);
        }
    }
    assert_eq!(whole.list(None, NonZero::<usize>::MIN).await?.0.len(), 3, "the archive of another database stays");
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
        assert_matches!(refused, Err(RepositoryError::Damaged { id: named, .. }) if named == id, "{length} bytes that differ from their digest");
        repository.open(&saved, copy.as_file().try_clone()?).await?;
        assert!(fs_err::read(copy.path())? == original, "{length} bytes changed, or the file holds more than the archive");
    }
    Ok(())
}
