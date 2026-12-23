# Object storage

`zirbana-object-storage` manages buckets and moves files on Amazon S3, Cloudflare R2, DigitalOcean Spaces, Backblaze B2 and any S3-compatible store. The store's own answers say what it supports, and no list of suppliers is kept.

```rust
use std::num::NonZero;
use std::time::Duration;

use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage, StorageError};

async fn newest_report(id: &str, secret: &str) -> Result<Option<String>, StorageError> {
    let key = AccessKey { id, secret, session_token: None };
    let storage = ObjectStorage::compatible("https://objects.example.com", "eu-1", key, AddressingStyle::Path);
    let reports = storage.list_objects("reports", "2026/").await?;
    let Some(newest) = reports.into_iter().max_by_key(|object| object.last_modified).and_then(|object| object.key) else { return Ok(None) };
    let link = storage.presign_download("reports", &newest, Duration::from_secs(600)).await?;
    storage.delete_objects("scratch", &[], NonZero::<usize>::MIN).await;
    Ok(Some(link.uri().to_owned()))
}
```

- `create_bucket` tags a bucket with your request identity and reads the tag back. Later calls refuse a bucket holding another tag
- `delete_objects` deletes in batches, and one by one on a store that answers batches as not implemented
- `observe_bucket` reads region, versions, expiry, object lock, public access and encryption, and lists each fact it could not read
- Facts a store does not implement stay empty
- `buckets::lifecycle` and `buckets::access` compute one owned rule or statement and keep those of others
- The `transfers` feature uploads and downloads large files with checksums and clears unfinished uploads
- The `seaweedfs` feature declares buckets with a user and access key each on a SeaweedFS server
- `append_only` buckets keep every version under Object Lock, and the key cannot delete
- The `backblaze` feature finds an account's endpoint from its application key
