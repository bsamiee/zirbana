use core::{assert_matches, error::Error, time::Duration};

use aws_sdk_s3::config::retry::RetryConfig;
use aws_sdk_s3::{primitives::ByteStream, types::Object};
use jiff::Timestamp;
use rstest::rstest;
use uuid::Uuid;
use zirbana_backup::{Capture, Extent, Need, Problem, RepositoryError, Store, Unread, Versions};
use zirbana_backup_tests::{ArchiveStore, Archives, StoreCall, a_cut_backup_keeps_what_it_reports, contents, keeps_the_contract, read};
use zirbana_faults::{Fault, sweep};
use zirbana_object_storage::servers::Engine;

use crate::remaining;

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
async fn a_run_ends_the_open_deletion_of_a_former_version_and_leaves_the_newer_archive_alone() -> Result<(), Box<dyn Error>> {
    let store = ArchiveStore::with_object_lock(Engine::Seaweedfs).await?;
    let (orders, proxy) = (Archives::new(store.archives())?, store.proxy().await?);
    let (interrupted, point, request) = (Archives::new(proxy.store.archives())?, Fault::CrashAfter.at(0), Uuid::new_v4());
    let [former] = orders.saved([1]).await?;
    let _interception = proxy.intercept(&point, StoreCall::is_deletion).await?;
    assert_matches!(point.run(interrupted.remove(&orders.subject, &former.id)).await, None, "the deletion lost its reply");
    let [saved] = orders.saved([1]).await?;
    assert_ne!(saved.id.version, former.id.version, "a new version under the same ID");
    orders.reserve(&saved, request, Extent::Archive).await?;
    orders.release(&orders.subject, request).await?;
    let pruned = orders.expire().await?;
    assert_matches!((pruned.expired.as_slice(), pruned.findings.as_slice()), ([], []));
    assert_eq!(pruned.remaining, [remaining(&saved, Need::Recent)]);
    let current = store.storage().s3().list_objects_v2().bucket(ArchiveStore::BUCKET).send().await?;
    assert_eq!(current.contents().iter().filter_map(Object::key).collect::<Vec<_>>(), [orders.key(&orders.subject, saved.id.uuid)], "no entry of the former deletion is left");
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
    assert_ne!(replacement.version_id(), locked.id.version.as_deref());
    assert!(read(&orders, &locked).await? == original, "restored the version under a replacement");
    let removed = storage.s3().delete_object().bucket(ArchiveStore::BUCKET).key(&key).send().await?;
    assert_eq!(removed.delete_marker(), Some(true));
    let versions = orders.list(Some(&orders.subject), Versions::All).await?;
    assert_matches!(versions.unread.as_slice(), [Unread { id, bytes: Some(_), .. }] if id.version.as_deref() == replacement.version_id(), "the replacement");
    assert_eq!(versions.archives, core::slice::from_ref(&locked), "one recoverable version");
    assert!(read(&orders, &locked).await? == original, "restored the version under a delete marker");
    Ok(())
}

#[tokio::test]
async fn one_of_two_concurrent_saves_stores_its_capture() -> Result<(), Box<dyn Error>> {
    let store = ArchiveStore::with_object_lock(Engine::Seaweedfs).await?;
    for (slot, length) in [(1, 9), (2, 17 << 20)] {
        let (short, long) = (contents(length), contents(length + 1));
        let [left, right] = [&short, &long].try_map(|contents| Archives::new(store.archives())?.of(contents))?;
        let (saved, sent) = match tokio::join!(left.saved([slot]), right.saved([slot])) {
            (Ok(saved), Err(RepositoryError::Archive { problem: Problem::Conflict, .. })) => Ok((saved, short)),
            (Err(RepositoryError::Archive { problem: Problem::Conflict, .. }), Ok(saved)) => Ok((saved, long)),
            outcome => Err(format!("concurrent saves of {length} bytes returned {outcome:?}")),
        }?;
        let [reported] = saved;
        assert!(read(&left, &reported).await? == sent, "stored bytes differ from the successful save of {length} bytes");
    }
    Ok(())
}
