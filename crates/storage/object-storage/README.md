# [OBJECT_STORAGE]

`zirbana-object-storage` lists and transfers objects and reads bucket settings on Amazon S3, Cloudflare R2, DigitalOcean Spaces, Backblaze B2 and other S3-compatible stores.

```rust
use std::time::Duration;

use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage, StorageError};

async fn newest_report(id: &str, secret: &str) -> Result<Option<String>, StorageError> {
    let key = AccessKey { id, secret, session_token: None };
    let storage = ObjectStorage::compatible("https://objects.example.com", "eu-1", key, AddressingStyle::Path);
    let reports = storage.list_objects("reports", "2026/").await?;
    let Some(newest) = reports.into_iter().max_by_key(|object| object.last_modified).and_then(|object| object.key) else { return Ok(None) };
    let link = storage.presign_download("reports", &newest, Duration::from_secs(600)).await?;
    Ok(Some(link.uri().to_owned()))
}
```

- Bucket creation, reconciliation and deletion use a request tag. The store must support tags on creation and `GetBucketTagging`
- `delete_objects` deletes in batches, and one by one on a store that answers batches as not implemented
- `observe_bucket` reads region, versions, expiry, object lock, public access and encryption, and lists each fact it could not read
- Facts a store does not implement stay empty
- `buckets::lifecycle` and `buckets::access` compute one owned rule or statement and keep those of others
- Feature `transfers` uploads and downloads large files using the client's checksum settings. `abort_uploads` clears selected multipart uploads
- Feature `seaweedfs` declares buckets with a user and access key each on a SeaweedFS server
- `append_only` removes delete access and locks all versions until expiry or 36,500 days, whichever comes first
- `object-lock-retained-days` records a finished sweep in the bucket tags. Changing the default clears it
- Object Lock protects versions. The deployment gateway also requires `If-None-Match: *` on app writes to protect visible keys
- Feature `backblaze` finds an account's endpoint from its application key
