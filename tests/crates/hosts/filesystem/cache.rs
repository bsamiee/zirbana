use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::io;

use jiff::{SignedDuration, Timestamp};
use tempfile::TempDir;
use zirbana_filesystem::Cache;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_key_is_produced_once_and_again_after_it_expires() -> io::Result<()> {
    let folder = TempDir::new()?;
    let cache = Cache::new(folder.path().join("answers"));
    let runs = AtomicUsize::new(0);
    let read = async |key| {
        let produce = async || {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok::<_, io::Error>(format!("answer {}", runs.fetch_add(1, Ordering::Relaxed)).into_bytes())
        };
        cache.get_or_insert(key, produce).await
    };
    let (first, second) = tokio::join!(read("closure"), read("closure"));
    assert_eq!((first?, second?), (b"answer 0".to_vec(), b"answer 0".to_vec()));
    assert_eq!(fs_err::read_dir(folder.path().join("answers.locks"))?.count(), 0, "a stored answer needs no lock");
    let now = Timestamp::now();
    assert_eq!(cache.prune(now - SignedDuration::from_mins(1)).await?, 0);
    assert_eq!(cache.prune(now + SignedDuration::from_mins(1)).await?, 1);
    assert_eq!(read("closure").await?, b"answer 1");
    let failed = cache.get_or_insert("broken", async || Err::<Vec<u8>, _>(io::Error::other("the producer failed"))).await;
    assert_eq!(failed.map_err(|failure| failure.to_string()), Err("the producer failed".to_owned()));
    assert_eq!(read("broken").await?, b"answer 2", "a failure is not kept");
    Ok(())
}
