use core::{assert_matches, error::Error, time::Duration};

use aws_sdk_s3::{config::retry::RetryConfig, primitives::ByteStream};
use jiff::Timestamp;
use rstest::rstest;
use uuid::Uuid;
use zirbana_backup::{Capture, Store, Unread, Versions};
use zirbana_backup_tests::{ArchiveStore, Archives, StoreCall, a_cut_backup_keeps_what_it_reports, contents, keeps_the_contract, read};
use zirbana_faults::{Fault, sweep};
use zirbana_object_storage::Engine;

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[tokio::test]
async fn a_server_keeps_the_contract(#[values(Engine::Seaweedfs, Engine::Rustfs)] engine: Engine) -> Result<(), Box<dyn Error>> {
    keeps_the_contract(ArchiveStore::with_object_lock(engine).await?.archives(), &contents(17 << 20)).await
}

#[tokio::test]
async fn backups_that_lose_an_answer_preserve_listed_archives() -> Result<(), Box<dyn Error>> {
    let store = ArchiveStore::with_object_lock(Engine::Seaweedfs).await?;
    let large = contents(17 << 20);
    for fault in [Fault::LostReply, Fault::CrashAfter] {
        sweep(fault, 4, async |point| {
            let proxy = store.proxy().await?;
            let _interception = proxy.intercept(point, StoreCall::is_write).await?;
            let once = proxy.store.storage().configured(|config| config.retry_config(RetryConfig::disabled()));
            let interrupted = Store::s3(once, ArchiveStore::BUCKET.to_owned());
            a_cut_backup_keeps_what_it_reports(store.archives(), interrupted, &Uuid::new_v4().to_string(), &large, async |backup| point.run(backup).await).await
        })
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn restore_reopens_the_locked_version_after_replacement_and_a_delete_marker() -> Result<(), Box<dyn Error>> {
    let store = ArchiveStore::with_object_lock(Engine::Seaweedfs).await?;
    let (storage, original) = (store.storage(), contents(17 << 20));
    let orders = Archives::new(store.archives())?.of(&original)?;
    let locked = orders.save(Capture { retain_until: Some(Timestamp::now() + Duration::from_hours(24)), ..orders.capture(1) }).await?;
    let key = orders.key(&orders.subject, locked.id.uuid);
    let replacement = storage.s3().put_object().bucket(ArchiveStore::BUCKET).key(&key).body(ByteStream::from_static(b"replacement")).send().await?;
    let removed = storage.s3().delete_object().bucket(ArchiveStore::BUCKET).key(&key).send().await?;
    assert_eq!(removed.delete_marker(), Some(true));
    let versions = orders.list(Some(&orders.subject), Versions::All).await?;
    assert_matches!(versions.unread.as_slice(), [Unread { id, bytes: Some(_), .. }] if id.version.as_deref() == replacement.version_id(), "the replacement");
    assert_eq!(versions.archives, core::slice::from_ref(&locked), "one recoverable version");
    assert!(read(&orders, &locked).await? == original, "restored the version under both");
    Ok(())
}
