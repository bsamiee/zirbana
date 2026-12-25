use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::sync::Arc;

use jiff::Timestamp;
use object_store::memory::InMemory;
use tempfile::NamedTempFile;
use uuid::Uuid;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_backup::{ArchiveFormat, Objects, Repository, RepositoryError, Subject};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn any_object_store_keeps_reopens_and_expires_archives() -> Result<(), Box<dyn Error>> {
    let store = Objects { store: Arc::new(InMemory::new()), provider: Provider::Google };
    let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "source" };
    let repository = Repository::<String>::new(Arc::new(store), "production/".into(), format);
    let [orders, mail] = ["orders", "mail"].map(|name| Subject { service: "postgres".into(), name: name.into() });
    let contents = (1_u32..).flat_map(u32::to_le_bytes).take(200_001).collect::<Vec<_>>();
    let file = NamedTempFile::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    fs_err::write(file.path(), &contents)?;
    let ids = [1, 2, 3].map(Uuid::from_u128);
    let primary = "primary".to_owned();
    for id in ids {
        let saved = repository.save(&orders, id, &primary, file.path(), None).await?;
        assert_eq!((saved.id, saved.bytes), (id, contents.len() as u64));
        assert_eq!(repository.save(&orders, id, &primary, file.path(), None).await?, saved, "saving {id} again returns the same archive");
    }
    repository.save(&mail, ids[0], &primary, file.path(), None).await?;
    assert_matches!(repository.save(&orders, ids[0], &"replica".to_owned(), file.path(), None).await, Err(RepositoryError::Conflict { id, .. }) if id == ids[0]);
    let locked = repository.save(&orders, Uuid::from_u128(4), &primary, file.path(), Some(Timestamp::now())).await;
    assert_matches!(locked, Err(RepositoryError::Storage(ProviderError::Refused { refusal: Refusal::Unsupported(_), .. })));

    let copy = NamedTempFile::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    assert_eq!(repository.open(&orders, ids[1], copy.reopen()?).await?, primary);
    assert!(fs_err::read(copy.path())? == contents, "the opened archive differs from the saved one");
    assert_matches!(repository.open(&orders, Uuid::from_u128(5), copy.reopen()?).await, Err(RepositoryError::Missing { .. }));

    repository.retain(&orders, NonZero::new(2).ok_or("two archives")?, NonZero::<usize>::MIN).await?;
    assert_eq!(repository.list(Some(&orders)).await?.iter().map(|archive| archive.id).collect::<Vec<_>>(), [ids[2], ids[1]], "the newest two remain");
    assert_eq!(repository.list(None).await?.len(), 3, "another database keeps its archive");
    Ok(())
}
