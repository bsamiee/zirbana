use core::assert_matches;
use core::num::NonZero;
use std::io;
use std::sync::Arc;

use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_backup::{ArchiveFormat, Repository, RepositoryError, Store, Subject};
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

pub async fn opened(repository: &Repository<String>, subject: &Subject, id: Uuid) -> Result<(String, Vec<u8>), RepositoryError> {
    let copy = NamedTempFile::new()?;
    let metadata = repository.open(subject, id, copy.reopen()?).await?;
    Ok((metadata, fs_err::read(copy.path())?))
}

// --- [CONTRACT] ------------------------------------------------------------------------

pub async fn a_cut_backup_keeps_what_it_reports(line: &Line, prefix: &str, whole: Arc<dyn Store>, cut: Arc<dyn Store>) -> Result<(), RepositoryError> {
    let [whole, cut] = [whole, cut].map(|store| Repository::<String>::new(store, prefix.to_owned(), FORMAT));
    let ([orders, mail], [first, second, third]) = (["orders", "mail"].map(subject), [1, 2, 3].map(Uuid::from_u128));
    let (small, large, primary) = (contents(9), contents(1 << 16).repeat(17 * 16 + 1), "primary".to_owned());
    let [earlier, latest] = [file(&small)?, file(&large)?];
    for (subject, id) in [(&orders, first), (&orders, second), (&mail, first)] {
        whole.save(subject, id, &primary, earlier.path(), None).await?;
    }
    let run = async |repository: &Repository<String>| {
        repository.discard_unfinished(&orders, |upload, _| upload == third).await?;
        repository.save(&orders, third, &primary, latest.path(), None).await?;
        repository.retain(&orders, const { NonZero::new(2).unwrap() }, NonZero::<usize>::MIN).await
    };
    let ended = line.until_killed(run(&cut)).await;
    let listed = whole.list(Some(&orders)).await?;
    assert!(listed.len() >= 2, "{} archives are left after {ended:?}", listed.len());
    for archive in &listed {
        let (metadata, bytes) = opened(&whole, &orders, archive.id).await?;
        assert!((&metadata, bytes.len() as u64) == (&primary, archive.bytes) && [&small, &large].contains(&&bytes), "archive {} is no copy of its file after {ended:?}", archive.id);
    }
    for _ in 0..2 {
        run(&whole).await?;
        let kept = whole.list(Some(&orders)).await?.into_iter().map(|archive| archive.id).collect::<Vec<_>>();
        assert_eq!(kept, [third, second], "the newest two stay after {ended:?}");
    }
    assert!(opened(&whole, &orders, third).await? == (primary, large), "the archive differs from its file");
    assert_eq!(whole.list(None).await?.len(), 3, "the archive of another database stays");
    Ok(())
}

pub async fn an_archive_keeps_its_first_contents(prefix: &str, store: Arc<dyn Store>) -> Result<(), RepositoryError> {
    let repository = Repository::<String>::new(store, prefix.to_owned(), FORMAT);
    let (orders, primary) = (subject("orders"), "primary".to_owned());
    for length in [0, 1, 200_001] {
        let (id, original) = (Uuid::new_v4(), contents(length));
        let saved = repository.save(&orders, id, &primary, file(&original)?.path(), None).await?;
        assert_eq!(repository.save(&orders, id, &primary, file(&original)?.path(), None).await?, saved, "{length} bytes saved again");
        let mut changed = original.clone();
        changed.last_mut().into_iter().for_each(|byte| *byte ^= 1);
        let longer = contents(length + 1);
        for (bytes, source) in [(&changed, "primary"), (&longer, "primary"), (&original, "replica")].into_iter().filter(|(bytes, source)| **bytes != original || *source != "primary") {
            let other = repository.save(&orders, id, &source.to_owned(), file(bytes)?.path(), None).await;
            assert_matches!(other, Err(RepositoryError::Conflict { id: refused, .. }) if refused == id, "{} bytes from {source} over {length}", bytes.len());
        }
        assert!(opened(&repository, &orders, id).await? == (primary.clone(), original), "{length} bytes changed");
    }
    Ok(())
}
