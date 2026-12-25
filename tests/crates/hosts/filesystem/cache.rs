use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::io;

use tempfile::TempDir;
use zirbana_filesystem::Cache;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn one_key_is_produced_once_and_again_after_nothing_needs_it() -> io::Result<()> {
    let folder = TempDir::new()?;
    let answers = folder.path().join("answers");
    let owners = ["first", "second"].map(|name| folder.path().join(name));
    owners.iter().try_for_each(fs_err::create_dir)?;
    let caches = owners.each_ref().map(|owner| Cache::new(answers.clone(), owner.clone()));
    let [cache, other] = &caches;
    let runs = AtomicUsize::new(0);
    let read = async |held: &Cache, key| {
        let produce = async || {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok::<_, io::Error>(format!("answer {}", runs.fetch_add(1, Ordering::Relaxed)).into_bytes())
        };
        held.get_or_insert(key, "purpose", produce).await
    };
    let (first, second) = tokio::join!(read(cache, "closure"), read(other, "closure"));
    assert_eq!((first?, second?), (b"answer 0".to_vec(), b"answer 0".to_vec()));
    assert_eq!(fs_err::read_dir(folder.path().join("answers.locks"))?.count(), 0, "a stored answer needs no lock");
    assert_eq!(Cache::prune(answers.clone()).await?, 0);
    assert_eq!(read(cache, "newer").await?, b"answer 1");
    assert_eq!(Cache::prune(answers.clone()).await?, 0, "the other folder still needs the first answer");
    fs_err::remove_dir(&owners[1])?;
    assert_eq!(Cache::prune(answers.clone()).await?, 1, "one purpose needs its latest answer alone, and a folder that is gone needs nothing");
    assert_eq!((read(cache, "newer").await?, read(cache, "closure").await?), (b"answer 1".to_vec(), b"answer 2".to_vec()));
    let failed = cache.get_or_insert("broken", "purpose", async || Err::<Vec<u8>, _>(io::Error::other("the producer failed"))).await;
    assert_eq!(failed.map_err(|failure| failure.to_string()), Err("the producer failed".to_owned()));
    assert_eq!(read(cache, "broken").await?, b"answer 3", "a failure is not kept");
    Ok(())
}
