use core::fmt;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::error::Report;

use aws_sdk_s3::operation::create_bucket::CreateBucketError;
use aws_sdk_s3::types::{BucketLocationConstraint, BucketVersioningStatus, CreateBucketConfiguration, ObjectLockEnabled, ObjectOwnership, Tag, VersioningConfiguration};
use futures::future::OptionFuture;
use http::StatusCode;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use self::access::PublicAccessBlock;
use self::lifecycle::{expiration_change, expiration_days};
use crate::client::ObjectStorage;
use crate::errors::{StorageError, has_code, input_error, read_error, write_error};

// --- [MODULES] -------------------------------------------------------------------------

pub mod access;
pub mod lifecycle;

// --- [VALUES] --------------------------------------------------------------------------

const ALLOCATION: &str = "allocation";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BucketState {
    pub region: Option<String>,
    pub versioning: Option<String>,
    pub public_policy: Option<bool>,
    pub expiration_days: BTreeSet<u32>,
    pub object_lock: Option<ObjectLock>,
    pub public_access_block: Option<PublicAccessBlock>,
    pub encryption: BTreeSet<String>,
    pub unresolved: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectLock {
    pub enabled: bool,
    pub mode: Option<String>,
    pub days: Option<u32>,
    pub years: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketReceipt {
    pub bucket: String,
    pub attempt: Uuid,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BucketSettings {
    pub versioning: Option<bool>,
    pub expiration_days: Option<NonZero<u32>>,
}

impl fmt::Display for BucketState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("accessible")?;
        self.region.iter().try_for_each(|region| write!(f, " in {region}"))?;
        self.versioning.iter().try_for_each(|status| write!(f, ", versioning {status}"))?;
        self.public_policy.iter().try_for_each(|public| write!(f, ", public policy {public}"))?;
        (!self.expiration_days.is_empty()).then(|| write!(f, ", expires after [{}] days", self.expiration_days.iter().format(", "))).transpose()?;
        self.object_lock.iter().try_for_each(|lock| write!(f, ", object lock {}", lock.enabled))?;
        self.unresolved.iter().try_for_each(|reason| write!(f, "\n  unresolved: {reason}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CREATION]

impl ObjectStorage {
    pub async fn create_bucket(&self, bucket: &str, attempt: Uuid, object_lock: bool) -> Result<BucketReceipt, StorageError> {
        let region = self.creation_region(bucket)?;
        let receipt = BucketReceipt { bucket: bucket.to_owned(), attempt };
        match self.s3.head_bucket().bucket(bucket).send().await {
            Ok(head) => self.confirm_bucket(&receipt, region, head.bucket_region(), object_lock).await?,
            Err(error) if error.raw_response().is_some_and(|response| response.status().as_u16() == 404) => {
                let tag = Tag::builder().key(ALLOCATION).value(attempt.to_string()).build().map_err(input_error("CreateBucket", bucket))?;
                let location = (region != "us-east-1").then(|| BucketLocationConstraint::from(region));
                let created = self
                    .s3
                    .create_bucket()
                    .bucket(bucket)
                    .create_bucket_configuration(CreateBucketConfiguration::builder().set_location_constraint(location).tags(tag).build())
                    .object_ownership(ObjectOwnership::BucketOwnerEnforced)
                    .set_object_lock_enabled_for_bucket(object_lock.then_some(true))
                    .send()
                    .await;
                match created {
                    Ok(_) => (),
                    Err(conflict) if conflict.as_service_error().is_some_and(CreateBucketError::is_bucket_already_owned_by_you) => {
                        let head = self.s3.head_bucket().bucket(bucket).send().await.map_err(read_error("HeadBucket", bucket))?;
                        self.confirm_bucket(&receipt, region, head.bucket_region(), object_lock).await?;
                    }
                    Err(conflict) if conflict.as_service_error().is_some_and(CreateBucketError::is_bucket_already_exists) => return Err(read_error("CreateBucket", bucket)(conflict)),
                    Err(failure) => return Err(write_error("CreateBucket", bucket)(failure)),
                }
            }
            Err(error) => return Err(read_error("HeadBucket", bucket)(error)),
        }
        Ok(receipt)
    }

    pub async fn reconcile_bucket(&self, receipt: &BucketReceipt, settings: BucketSettings) -> Result<(), StorageError> {
        let bucket = receipt.bucket.as_str();
        self.creation_region(bucket)?;
        self.confirm_owner(receipt).await?;
        OptionFuture::from(settings.versioning.map(|enabled| self.set_versioning(bucket, enabled))).await.transpose()?;
        let current = self.lifecycle(bucket).await?;
        let change = expiration_change(current.as_ref(), bucket, &format!("expiration-{}", receipt.attempt), settings.expiration_days, false)?;
        OptionFuture::from(change.as_ref().map(|change| self.change_lifecycle(bucket, change))).await.transpose().map(drop)
    }

    pub async fn delete_bucket(&self, receipt: &BucketReceipt) -> Result<(), StorageError> {
        let bucket = receipt.bucket.as_str();
        self.creation_region(bucket)?;
        match self.confirm_owner(receipt).await {
            Ok(()) => match self.s3.delete_bucket().bucket(bucket).send().await {
                Ok(_) => Ok(()),
                Err(error) if has_code(&error, "NoSuchBucket") => Ok(()),
                Err(error) if has_code(&error, "BucketNotEmpty") => Err(read_error("DeleteBucket", bucket)(error)),
                Err(error) => Err(write_error("DeleteBucket", bucket)(error)),
            },
            Err(error) if error.status() == Some(StatusCode::NOT_FOUND) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn set_versioning(&self, bucket: &str, enabled: bool) -> Result<(), StorageError> {
        let desired = if enabled { BucketVersioningStatus::Enabled } else { BucketVersioningStatus::Suspended };
        let held = self.versioning(bucket).await?;
        if held.as_ref() == Some(&desired) || !enabled && held.is_none() {
            return Ok(());
        }
        let configuration = VersioningConfiguration::builder().status(desired).build();
        match self.s3.put_bucket_versioning().bucket(bucket).versioning_configuration(configuration).send().await {
            Ok(_) => Ok(()),
            Err(error) if has_code(&error, "InvalidBucketState") => Err(read_error("PutBucketVersioning", bucket)(error)),
            Err(error) => Err(write_error("PutBucketVersioning", bucket)(error)),
        }
    }

    async fn confirm_bucket(&self, receipt: &BucketReceipt, expected_region: &str, actual_region: Option<&str>, object_lock: bool) -> Result<(), StorageError> {
        let refuse = |reason| StorageError::Configuration { subject: receipt.bucket.clone(), reason };
        if actual_region.is_some_and(|actual| actual != expected_region) {
            return Err(refuse("the bucket is in another region"));
        }
        self.confirm_owner(receipt).await?;
        let locked = !object_lock || self.object_lock(&receipt.bucket).await?.is_some_and(|lock| lock.enabled);
        locked.then_some(()).ok_or_else(|| refuse("the existing bucket has object lock disabled"))
    }

    async fn confirm_owner(&self, receipt: &BucketReceipt) -> Result<(), StorageError> {
        let refused = || StorageError::Configuration { subject: receipt.bucket.clone(), reason: "the bucket belongs to another allocation" };
        let observed = match self.s3.get_bucket_tagging().bucket(&receipt.bucket).send().await {
            Err(error) if has_code(&error, "NoSuchTagSet") => return Err(refused()),
            result => result.map_err(read_error("GetBucketTagging", &receipt.bucket))?,
        };
        let expected = receipt.attempt.to_string();
        observed.tag_set().iter().any(|tag| tag.key() == ALLOCATION && tag.value() == expected).then_some(()).ok_or_else(refused)
    }

    fn creation_region(&self, bucket: &str) -> Result<&str, StorageError> {
        self.region
            .as_deref()
            .filter(|region| !region.is_empty() && self.capabilities().bucket_creation.is_supported())
            .ok_or_else(|| StorageError::Configuration { subject: bucket.to_owned(), reason: "bucket control-plane changes require a native S3 region" })
    }
}

// --- [OBSERVATION]

impl ObjectStorage {
    pub(crate) async fn object_lock(&self, bucket: &str) -> Result<Option<ObjectLock>, StorageError> {
        match self.s3.get_object_lock_configuration().bucket(bucket).send().await {
            Ok(answer) => Ok(answer.object_lock_configuration.map(|configuration| {
                let retention = configuration.rule().and_then(|rule| rule.default_retention());
                ObjectLock {
                    enabled: configuration.object_lock_enabled() == Some(&ObjectLockEnabled::Enabled),
                    mode: retention.and_then(|value| value.mode()).map(|mode| mode.as_str().to_owned()),
                    days: retention.and_then(|value| u32::try_from(value.days()?).ok()),
                    years: retention.and_then(|value| u32::try_from(value.years()?).ok()),
                }
            })),
            Err(error) if has_code(&error, "ObjectLockConfigurationNotFoundError") => Ok(Some(ObjectLock::default())),
            Err(error) => Err(read_error("GetObjectLockConfiguration", bucket)(error)),
        }
    }

    async fn public_access_block(&self, bucket: &str) -> Result<Option<PublicAccessBlock>, StorageError> {
        match self.s3.get_public_access_block().bucket(bucket).send().await {
            Ok(answer) => Ok(answer.public_access_block_configuration.map(|block| PublicAccessBlock {
                block_public_acls: block.block_public_acls(),
                ignore_public_acls: block.ignore_public_acls(),
                block_public_policy: block.block_public_policy(),
                restrict_public_buckets: block.restrict_public_buckets(),
            })),
            Err(error) if has_code(&error, "NoSuchPublicAccessBlockConfiguration") => Ok(Some(PublicAccessBlock::OPEN)),
            Err(error) => Err(read_error("GetPublicAccessBlock", bucket)(error)),
        }
    }

    async fn encryption(&self, bucket: &str) -> Result<BTreeSet<String>, StorageError> {
        match self.s3.get_bucket_encryption().bucket(bucket).send().await {
            Ok(answer) => Ok(answer
                .server_side_encryption_configuration
                .into_iter()
                .flat_map(|configuration| configuration.rules)
                .filter_map(|rule| rule.apply_server_side_encryption_by_default.map(|default| default.sse_algorithm().as_str().to_owned()))
                .collect()),
            Err(error) if has_code(&error, "ServerSideEncryptionConfigurationNotFoundError") => Ok(BTreeSet::new()),
            Err(error) => Err(read_error("GetBucketEncryption", bucket)(error)),
        }
    }

    async fn is_public(&self, bucket: &str) -> Result<Option<bool>, StorageError> {
        match self.s3.get_bucket_policy_status().bucket(bucket).send().await {
            Ok(answer) => Ok(answer.policy_status.and_then(|status| status.is_public)),
            Err(error) if has_code(&error, "NoSuchBucketPolicy") => Ok(Some(false)),
            Err(error) => Err(read_error("GetBucketPolicyStatus", bucket)(error)),
        }
    }

    async fn versioning(&self, bucket: &str) -> Result<Option<BucketVersioningStatus>, StorageError> {
        self.s3.get_bucket_versioning().bucket(bucket).send().await.map(|answer| answer.status).map_err(read_error("GetBucketVersioning", bucket))
    }

    pub async fn observe_bucket(&self, bucket: &str) -> Result<BucketState, StorageError> {
        let expected = self.region.as_deref();
        let head = self.s3.head_bucket().bucket(bucket).send().await.map_err(|error| {
            let elsewhere = error.raw_response().and_then(|answer| answer.headers().get("x-amz-bucket-region")).zip(expected).is_some_and(|(actual, wanted)| actual != wanted);
            let operation = if elsewhere { "HeadBucket outside its region" } else { "HeadBucket, which answers alike for a missing bucket and denied access," };
            read_error(operation, bucket)(error)
        })?;
        let supported = self.capabilities();
        let (lifecycle, versioning, public_policy, object_lock, public_access_block, encryption) = futures::join!(
            self.lifecycle(bucket),
            OptionFuture::from(supported.versioning.is_supported().then(|| self.versioning(bucket))),
            OptionFuture::from(supported.public_policy.is_supported().then(|| self.is_public(bucket))),
            OptionFuture::from(supported.object_lock.is_supported().then(|| self.object_lock(bucket))),
            OptionFuture::from(supported.public_policy.is_supported().then(|| self.public_access_block(bucket))),
            OptionFuture::from(supported.encryption.is_supported().then(|| self.encryption(bucket))),
        );
        let region = head.bucket_region;
        let mut unresolved =
            expected.zip(region.as_deref()).filter(|(wanted, actual)| wanted != actual).map(|(wanted, actual)| format!("Bucket region is {actual}, expected {wanted}")).into_iter().collect::<Vec<_>>();
        let object_lock = resolve(object_lock, &mut unresolved).flatten();
        let public_access_block = resolve(public_access_block, &mut unresolved).flatten();
        let encryption = resolve(encryption, &mut unresolved).unwrap_or_default();
        let versioning = resolve(versioning, &mut unresolved).map(|status| status.map_or_else(|| "Unversioned".to_owned(), |status| status.as_str().to_owned()));
        let public_policy = resolve(public_policy, &mut unresolved).flatten();
        let lifecycle = resolve(Some(lifecycle), &mut unresolved).flatten();
        let (expiration_days, unread) = lifecycle.as_ref().map_or_default(expiration_days);
        unresolved.extend(unread.into_iter().map(str::to_owned));
        Ok(BucketState { region, versioning, public_policy, expiration_days, object_lock, public_access_block, encryption, unresolved })
    }
}

fn resolve<T>(answer: Option<Result<T, StorageError>>, unresolved: &mut Vec<String>) -> Option<T> { answer?.inspect_err(|error| unresolved.push(Report::new(error).to_string())).ok() }
