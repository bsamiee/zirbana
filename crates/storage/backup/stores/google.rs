use core::num::NonZero;
use std::fs::File;

use async_trait::async_trait;
use futures::{TryStreamExt, stream};
use google_cloud_gax::retry_policy::RetryPolicyExt;
use google_cloud_storage::builder::storage::{ReadObject, WriteObject};
use google_cloud_storage::client::{Storage, StorageControl};
use google_cloud_storage::model::{self, object::Retention, object::retention::Mode};
use google_cloud_storage::retry_policy::RetryableErrors;
use google_cloud_wkt::FieldMask;
use jiff::Timestamp;
use tokio_util::task::TaskTracker;
use zirbana_accounts::google::{items, optional, write_error};
use zirbana_accounts::{Provider, ProviderError, Refusal, present};

use super::{Backend, Creation, DELETE, DOWNLOAD, Hold, LIST, Object, ObjectLock, ObjectVersion, READ, Removal, Store, UPLOAD, Upload, Versions, write_to};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;
const LOCKED_IN_JSON: &str = "Locked";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
struct Google {
    storage: Storage,
    control: StorageControl,
    bucket: String,
}

impl Store {
    #[must_use]
    pub fn google(bucket: &str, storage: Storage, control: StorageControl) -> Self { Self::new(Google { storage, control, bucket: format!("projects/_/buckets/{bucket}") }) }
}

impl Google {
    async fn object(&self, key: &str, version: Option<&str>) -> Result<Option<model::Object>, ProviderError> {
        let request = self.control.get_object().set_bucket(&self.bucket).set_object(key);
        optional(request.set_generation(version.map(generation).transpose()?.unwrap_or_default()).send().await, READ)
    }
}

#[async_trait]
impl Backend for Google {
    fn provider(&self) -> Provider { PROVIDER }

    fn object_lock(&self) -> Option<&dyn ObjectLock> { Some(self) }

    async fn list(&self, prefix: &str, versions: Versions) -> Result<Vec<ObjectVersion>, ProviderError> {
        let objects = self.control.list_objects().set_parent(&self.bucket).set_prefix(prefix).set_versions(versions == Versions::All);
        items(objects.by_item())
            .map_err(ProviderError::sdk(PROVIDER, LIST))
            .and_then(async |object| {
                let received = object.create_time.and_then(|date| timestamp(date).ok()).ok_or_else(|| ProviderError::incomplete(PROVIDER, prefix))?;
                Ok(ObjectVersion { key: object.name, version: Some(object.generation.to_string()), received })
            })
            .try_collect()
            .await
    }

    async fn find(&self, key: &str, version: Option<&str>) -> Result<Option<Object>, ProviderError> {
        self.object(key, version)
            .await?
            .map(|object| {
                let retention = object.retention.and_then(|retention| retention.retain_until_time);
                let until = object.retention_expire_time.into_iter().chain(retention).map(|date| timestamp(date).map_or(Hold::Indefinite, Hold::Until));
                let is_held = object.temporary_hold || object.event_based_hold == Some(true);
                Ok(Object {
                    version: Some(object.generation.to_string()),
                    bytes: u64::try_from(object.size).map_err(ProviderError::sdk(PROVIDER, READ))?,
                    metadata: object.metadata,
                    hold: is_held.then_some(Hold::Indefinite).or_else(|| until.max()),
                })
            })
            .transpose()
    }

    async fn create(&self, key: &str, Upload { file, content_type, metadata, retain_until }: Upload<'_>, _: &TaskTracker) -> Result<Creation, ProviderError> {
        const ATTEMPTS: u32 = 10;
        let file = fs_err::tokio::File::open(file).await.map_err(ProviderError::sdk(PROVIDER, UPLOAD))?;
        let upload = self.storage.write_object(&self.bucket, key, file.into_parts().0).with_retry_policy(RetryableErrors.with_attempt_limit(ATTEMPTS));
        let upload = upload.set_if_generation_match(0).set_content_type(content_type).set_metadata(metadata);
        let upload = retain_until.map(|until| retention(LOCKED_IN_JSON.into(), until)).into_iter().fold(upload, WriteObject::set_retention);
        let stored = Box::pin(upload.send_unbuffered()).await.map_err(write_error(UPLOAD))?;
        Ok(Creation::Stored { version: Some(stored.generation.to_string()) })
    }

    async fn download(&self, key: &str, version: Option<&str>, file: File) -> Result<bool, ProviderError> {
        let request = self.storage.read_object(&self.bucket, key);
        let request = version.map(generation).transpose()?.into_iter().fold(request, ReadObject::set_generation);
        let Some(response) = optional(request.send().await, DOWNLOAD)? else { return Ok(false) };
        let contents = stream::unfold(response, async |mut response| response.next().await.map(|chunk| (chunk, response)));
        write_to(file, contents.map_err(ProviderError::sdk(PROVIDER, DOWNLOAD)), PROVIDER).await.map(|()| true)
    }

    async fn remove(&self, key: &str, version: Option<&str>) -> Result<Removal, ProviderError> {
        let request = self.control.delete_object().set_bucket(&self.bucket).set_object(key);
        let answer = request.set_generation(version.map(generation).transpose()?.unwrap_or_default()).send().await;
        present(answer.map_err(write_error(DELETE))).map(|_| Removal::Deleted)
    }
}

#[async_trait]
impl ObjectLock for Google {
    async fn is_enabled(&self) -> Result<bool, ProviderError> {
        let answer = self.control.get_bucket().set_name(&self.bucket).send().await;
        let bucket = answer.map_err(ProviderError::sdk(PROVIDER, "read whether the archive bucket locks single objects"))?;
        Ok(bucket.object_retention.is_some_and(|retention| retention.enabled))
    }

    async fn retain_until(&self, key: &str, version: Option<&str>, until: Timestamp) -> Result<(), ProviderError> {
        let object = self.object(key, version).await?.ok_or_else(|| PROVIDER.refuse(key, Refusal::Absent))?;
        let current = object.retention.and_then(|retention| Some((retention.mode, timestamp(retention.retain_until_time?).ok()?)));
        let (is_unlocked, until) = match current {
            Some((Mode::Locked, end)) if end >= until => return Ok(()),
            Some((Mode::Locked, _)) | None => (false, until),
            Some((_, end)) => (true, end.max(until)),
        };
        let object = model::Object::new().set_bucket(object.bucket).set_name(object.name).set_generation(object.generation).set_retention(retention(Mode::Locked, until));
        let request = self.control.update_object().set_object(object).set_update_mask(FieldMask::default().set_paths(["retention"]));
        request.set_override_unlocked_retention(is_unlocked).send().await.map(drop).map_err(write_error("lock the archive"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn generation(version: &str) -> Result<i64, ProviderError> { version.parse::<NonZero<i64>>().map(NonZero::get).map_err(ProviderError::sdk(PROVIDER, "address the archive generation")) }

fn timestamp(date: google_cloud_wkt::Timestamp) -> Result<Timestamp, jiff::Error> { Timestamp::new(date.seconds(), date.nanos()) }

fn retention(mode: Mode, until: Timestamp) -> Retention { Retention::new().set_mode(mode).set_retain_until_time(google_cloud_wkt::Timestamp::clamp(until.as_second(), until.subsec_nanosecond())) }
