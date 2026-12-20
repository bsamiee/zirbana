use core::fmt;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::presigning::{PresignedRequest, PresigningConfig};
use aws_sdk_s3::types::{
    BucketLifecycleConfiguration, BucketLocationConstraint, BucketVersioningStatus, CreateBucketConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule, LifecycleRuleFilter,
    ObjectLockEnabled, ObjectOwnership, Tag, VersioningConfiguration,
};
use futures::future::OptionFuture;
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_document::provider::{Form, cloudflare, digitalocean};

use crate::account::{Accounts, Provider};
use crate::error::{VendorsError, aws_error, aws_mutation, causes, sdk};
use crate::http::{client, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bucket {
    pub region: Option<String>,
    pub versioning: Option<String>,
    pub public_policy: Option<bool>,
    pub expiration_days: BTreeSet<u32>,
    pub object_lock: Option<ObjectLock>,
    pub public_access_block: Option<PublicAccessBlock>,
    pub encryption: BTreeSet<String>,
    pub unresolved: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Support {
    Supported,
    Unsupported,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub conditional_put: Support,
    pub additional_checksums: Support,
    pub batch_delete: Support,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ObjectLock {
    pub enabled: bool,
    pub mode: Option<String>,
    pub days: Option<u32>,
    pub years: Option<u32>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PublicAccessBlock {
    pub block_public_acls: Option<bool>,
    pub ignore_public_acls: Option<bool>,
    pub block_public_policy: Option<bool>,
    pub restrict_public_buckets: Option<bool>,
}

impl fmt::Display for Bucket {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("accessible")?;
        self.region.iter().try_for_each(|region| write!(f, " in {region}"))?;
        self.versioning.iter().try_for_each(|status| write!(f, ", versioning {status}"))?;
        self.public_policy.iter().try_for_each(|public| write!(f, ", public policy {public}"))?;
        if !self.expiration_days.is_empty() {
            write!(f, ", expires after [{}] days", self.expiration_days.iter().format(", "))?;
        }
        self.object_lock.iter().try_for_each(|lock| write!(f, ", object lock {}", lock.enabled))?;
        self.unresolved.iter().try_for_each(|reason| write!(f, "\n  unresolved: {reason}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observe(form: &Form, bucket: &str, accounts: &Accounts) -> Result<Option<Bucket>, VendorsError> {
    match Store::from_form(form, accounts).await? {
        Some(store) => Box::pin(store.observe(bucket)).await.map(Some),
        None => Ok(None),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BucketReceipt {
    pub bucket: String,
    pub attempt: Uuid,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BucketSettings {
    pub versioning: Option<bool>,
    pub expiry_days: Option<NonZero<u32>>,
}

#[derive(Debug, Clone)]
pub struct Store {
    client: Client,
    provider: Provider,
    region: Option<String>,
    capabilities: Capabilities,
}

impl Store {
    pub async fn from_form(form: &Form, accounts: &Accounts) -> Result<Option<Self>, VendorsError> {
        let accounts = accounts.scope(form.credential_scope());
        let store = match form {
            Form::AwsObjectStorage(aws) => Self::aws(&accounts.aws(&aws.region, form).await?),
            Form::DigitaloceanSpaces(spaces) => {
                let [id, secret] = accounts.keys(digitalocean::SPACES_CREDENTIAL, form)?;
                Self::spaces(&spaces.region, id, secret)
            }
            Form::CloudflareR2 => r2(&accounts, form)?,
            _ => return Ok(None),
        };
        Ok(Some(store))
    }

    fn aws(config: &aws_types::SdkConfig) -> Self {
        let capabilities = match config.endpoint_url() {
            None => Capabilities { conditional_put: Support::Supported, additional_checksums: Support::Supported, batch_delete: Support::Supported },
            Some(_) => Capabilities { conditional_put: Support::Unknown, additional_checksums: Support::Unknown, batch_delete: Support::Unknown },
        };
        Self { client: Client::new(config), provider: Provider::Aws, region: config.region().map(|region| region.as_ref().to_owned()), capabilities }
    }

    fn spaces(region: &str, id: &str, secret: &str) -> Self { Self::with_endpoint(Provider::Digitalocean, region, format!("https://{region}.digitaloceanspaces.com"), id, secret, None) }

    fn r2(endpoint: String, id: &str, secret: &str, session: Option<&str>) -> Self { Self::with_endpoint(Provider::Cloudflare, cloudflare::REGION, endpoint, id, secret, session) }

    #[must_use]
    pub fn compatible(region: &str, endpoint: String, id: &str, secret: &str, session: Option<&str>, address: AddressingStyle) -> Self {
        Self::compatible_store(Provider::S3Compatible, region, endpoint, id, secret, session, address)
    }

    #[must_use]
    pub fn connect(&self) -> Client { self.client.clone() }

    #[must_use]
    pub const fn capabilities(&self) -> Capabilities { self.capabilities }

    fn with_endpoint(provider: Provider, region: &str, endpoint: String, id: &str, secret: &str, session: Option<&str>) -> Self {
        let addressing = match provider {
            Provider::Digitalocean => AddressingStyle::VirtualHosted,
            _ => AddressingStyle::Path,
        };
        Self::compatible_store(provider, region, endpoint, id, secret, session, addressing)
    }

    fn compatible_store(provider: Provider, region: &str, endpoint: String, id: &str, secret: &str, session: Option<&str>, addressing: AddressingStyle) -> Self {
        let capabilities = match provider {
            Provider::Cloudflare => Capabilities { conditional_put: Support::Supported, additional_checksums: Support::Unsupported, batch_delete: Support::Supported },
            Provider::Backblaze | Provider::Digitalocean => Capabilities { conditional_put: Support::Unknown, additional_checksums: Support::Unknown, batch_delete: Support::Supported },
            _ => Capabilities { conditional_put: Support::Unknown, additional_checksums: Support::Unknown, batch_delete: Support::Unknown },
        };
        let client = compatible(region, endpoint, id, secret, session, addressing);
        Self { client, provider, region: (provider != Provider::Cloudflare).then(|| region.to_owned()), capabilities }
    }

    pub async fn create_bucket(&self, bucket: &str, attempt: Uuid, object_lock: bool) -> Result<BucketReceipt, VendorsError> {
        let region = self.native_region(bucket)?;
        let receipt = BucketReceipt { bucket: bucket.to_owned(), attempt };
        match self.client.head_bucket().bucket(bucket).send().await {
            Ok(_) => self.bucket_owner(&receipt).await?,
            Err(error) if error.raw_response().is_some_and(|response| response.status().as_u16() == 404) => {
                let tag = Tag::builder().key("allocation").value(attempt.to_string()).build().map_err(sdk(self.provider, "encode bucket ownership"))?;
                let location = (region != "us-east-1").then(|| BucketLocationConstraint::from(region));
                let configuration = CreateBucketConfiguration::builder().set_location_constraint(location).tags(tag).build();
                self.client
                    .create_bucket()
                    .bucket(bucket)
                    .create_bucket_configuration(configuration)
                    .object_ownership(ObjectOwnership::BucketOwnerEnforced)
                    .set_object_lock_enabled_for_bucket(object_lock.then_some(true))
                    .send()
                    .await
                    .map_err(aws_mutation("create the S3 bucket"))?;
            }
            Err(error) => return Err(aws_error("read the bucket before creation")(error)),
        }
        Ok(receipt)
    }

    pub async fn reconcile_bucket(&self, receipt: &BucketReceipt, settings: BucketSettings) -> Result<(), VendorsError> {
        self.native_region(&receipt.bucket)?;
        self.bucket_owner(receipt).await?;
        let bucket = receipt.bucket.as_str();
        if let Some(enabled) = settings.versioning {
            let current = self.client.get_bucket_versioning().bucket(bucket).send().await.map_err(aws_error("read S3 bucket versioning"))?;
            let desired = if enabled { BucketVersioningStatus::Enabled } else { BucketVersioningStatus::Suspended };
            if current.status() != Some(&desired) && (enabled || current.status().is_some()) {
                self.client
                    .put_bucket_versioning()
                    .bucket(bucket)
                    .versioning_configuration(VersioningConfiguration::builder().status(desired).build())
                    .send()
                    .await
                    .map_err(aws_mutation("apply S3 bucket versioning"))?;
            }
        }
        self.expiration(bucket, receipt.attempt, settings.expiry_days).await
    }

    pub async fn retire_bucket(&self, receipt: &BucketReceipt) -> Result<(), VendorsError> {
        self.native_region(&receipt.bucket)?;
        match self.bucket_owner(receipt).await {
            Ok(()) => self.client.delete_bucket().bucket(&receipt.bucket).send().await.map(|_| ()).map_err(aws_mutation("retire the empty S3 bucket")),
            Err(error) if error.status() == Some(reqwest::StatusCode::NOT_FOUND) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub async fn presign_get(&self, bucket: &str, key: &str, expires: Duration) -> Result<PresignedRequest, VendorsError> {
        let config = PresigningConfig::expires_in(expires).map_err(sdk(self.provider, "configure a read URL"))?;
        self.client.get_object().bucket(bucket).key(key).presigned(config).await.map_err(sdk(self.provider, "sign a read URL"))
    }

    pub async fn presign_put(&self, bucket: &str, key: &str, expires: Duration) -> Result<PresignedRequest, VendorsError> {
        let config = PresigningConfig::expires_in(expires).map_err(sdk(self.provider, "configure an upload URL"))?;
        self.client.put_object().bucket(bucket).key(key).presigned(config).await.map_err(sdk(self.provider, "sign an upload URL"))
    }

    async fn expiration(&self, bucket: &str, attempt: Uuid, days: Option<NonZero<u32>>) -> Result<(), VendorsError> {
        let id = format!("expiration-{attempt}");
        let (mut current, transition) = match self.client.get_bucket_lifecycle_configuration().bucket(bucket).send().await {
            Ok(answer) => (answer.rules.unwrap_or_default(), answer.transition_default_minimum_object_size),
            Err(error) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("NoSuchLifecycleConfiguration") => (Vec::new(), None),
            Err(error) => return Err(aws_error("read S3 bucket lifecycle rules")(error)),
        };
        let desired = days
            .map(|days| {
                let days = i32::try_from(days.get()).map_err(sdk(self.provider, "represent bucket expiration in days"))?;
                LifecycleRule::builder()
                    .id(&id)
                    .status(ExpirationStatus::Enabled)
                    .filter(LifecycleRuleFilter::builder().prefix("").build())
                    .expiration(LifecycleExpiration::builder().days(days).build())
                    .build()
                    .map_err(sdk(self.provider, "encode bucket expiration"))
            })
            .transpose()?;
        let existing = current.iter().find(|rule| rule.id() == Some(id.as_str()));
        match (existing, desired) {
            (None, None) => Ok(()),
            (Some(existing), Some(desired)) if existing == &desired => Ok(()),
            (_, desired) => {
                current.retain(|rule| rule.id() != Some(id.as_str()));
                current.extend(desired);
                if current.is_empty() {
                    self.client.delete_bucket_lifecycle().bucket(bucket).send().await.map(|_| ()).map_err(aws_mutation("remove managed S3 bucket expiration"))
                } else {
                    let configuration = BucketLifecycleConfiguration::builder().set_rules(Some(current)).build().map_err(sdk(self.provider, "encode bucket lifecycle rules"))?;
                    self.client
                        .put_bucket_lifecycle_configuration()
                        .bucket(bucket)
                        .lifecycle_configuration(configuration)
                        .set_transition_default_minimum_object_size(transition)
                        .send()
                        .await
                        .map(|_| ())
                        .map_err(aws_mutation("apply S3 bucket expiration"))
                }
            }
        }
    }

    async fn bucket_owner(&self, receipt: &BucketReceipt) -> Result<(), VendorsError> {
        let refused = || self.refuse(&receipt.bucket, "the bucket belongs to another allocation");
        let observed = match self.client.get_bucket_tagging().bucket(&receipt.bucket).send().await {
            Err(error) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("NoSuchTagSet") => return Err(refused()),
            result => result.map_err(aws_error("read S3 bucket ownership"))?,
        };
        let expected = receipt.attempt.to_string();
        observed.tag_set().iter().any(|tag| tag.key() == "allocation" && tag.value() == expected).then_some(()).ok_or_else(refused)
    }

    fn native_region(&self, bucket: &str) -> Result<&str, VendorsError> {
        match (self.provider, self.capabilities.conditional_put, self.region.as_deref()) {
            (Provider::Aws, Support::Supported, Some(region)) => Ok(region),
            _ => Err(self.refuse(bucket, "bucket control-plane changes require a native S3 region")),
        }
    }

    fn refuse(&self, bucket: &str, reason: &'static str) -> VendorsError { VendorsError::Configuration { provider: self.provider, resource: bucket.to_owned(), reason } }

    pub async fn observe(&self, bucket: &str) -> Result<Bucket, VendorsError> {
        let Self { client, provider, region, .. } = self;
        let (provider, region) = (*provider, region.as_deref());
        let head = client.head_bucket().bucket(bucket).send().await.map_err(|error| {
            let operation = "confirm bucket access. A missing bucket and denied access can return the same response";
            match error.raw_response().and_then(|answer| answer.headers().get("x-amz-bucket-region")).zip(region) {
                Some((actual, expected)) if actual != expected => sdk(provider, operation)(format!("Requested region {expected}, bucket reports {actual}: {}", causes(&error))),
                _ => sdk(provider, operation)(error),
            }
        })?;
        let mut observed = Bucket { region: head.bucket_region, ..Bucket::default() };
        if let (Some(wanted), Some(actual)) = (region, &observed.region)
            && wanted != actual.as_str()
        {
            observed.unresolved.push(format!("Bucket region is {actual}, expected {wanted}"));
        }
        let lifecycle = client.get_bucket_lifecycle_configuration().bucket(bucket).send();
        let versioning = OptionFuture::from((provider != Provider::Cloudflare).then(|| client.get_bucket_versioning().bucket(bucket).send()));
        let policy = OptionFuture::from((provider == Provider::Aws).then(|| client.get_bucket_policy_status().bucket(bucket).send()));
        let object_lock = OptionFuture::from((provider == Provider::Aws || provider == Provider::Backblaze).then(|| client.get_object_lock_configuration().bucket(bucket).send()));
        let access_block = OptionFuture::from((provider == Provider::Aws).then(|| client.get_public_access_block().bucket(bucket).send()));
        let encryption = OptionFuture::from(matches!(provider, Provider::Aws | Provider::Cloudflare | Provider::Backblaze).then(|| client.get_bucket_encryption().bucket(bucket).send()));
        let (lifecycle, versioning, policy, object_lock, access_block, encryption) = futures::join!(lifecycle, versioning, policy, object_lock, access_block, encryption);
        match object_lock {
            Some(Ok(answer)) => {
                observed.object_lock = answer.object_lock_configuration.map(|configuration| {
                    let retention = configuration.rule().and_then(|rule| rule.default_retention());
                    ObjectLock {
                        enabled: configuration.object_lock_enabled() == Some(&ObjectLockEnabled::Enabled),
                        mode: retention.and_then(|value| value.mode()).map(|mode| mode.as_str().to_owned()),
                        days: retention.and_then(|value| u32::try_from(value.days()?).ok()),
                        years: retention.and_then(|value| u32::try_from(value.years()?).ok()),
                    }
                });
            }
            Some(Err(error)) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("ObjectLockConfigurationNotFoundError") => {
                observed.object_lock = Some(ObjectLock { enabled: false, mode: None, days: None, years: None });
            }
            Some(Err(error)) => observed.unresolved.push(sdk(provider, "read bucket object lock")(error).to_string()),
            None => {}
        }
        match access_block {
            Some(Ok(answer)) => {
                observed.public_access_block = answer.public_access_block_configuration.map(|block| PublicAccessBlock {
                    block_public_acls: block.block_public_acls(),
                    ignore_public_acls: block.ignore_public_acls(),
                    block_public_policy: block.block_public_policy(),
                    restrict_public_buckets: block.restrict_public_buckets(),
                });
            }
            Some(Err(error)) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("NoSuchPublicAccessBlockConfiguration") => {
                observed.public_access_block =
                    Some(PublicAccessBlock { block_public_acls: Some(false), ignore_public_acls: Some(false), block_public_policy: Some(false), restrict_public_buckets: Some(false) });
            }
            Some(Err(error)) => observed.unresolved.push(sdk(provider, "read bucket public access block")(error).to_string()),
            None => {}
        }
        match encryption {
            Some(Ok(answer)) => {
                observed.encryption = answer
                    .server_side_encryption_configuration
                    .into_iter()
                    .flat_map(|config| config.rules)
                    .filter_map(|rule| rule.apply_server_side_encryption_by_default.map(|configuration| configuration.sse_algorithm().as_str().to_owned()))
                    .collect();
            }
            Some(Err(error)) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("ServerSideEncryptionConfigurationNotFoundError") => {}
            Some(Err(error)) => observed.unresolved.push(sdk(provider, "read bucket encryption")(error).to_string()),
            None => {}
        }
        match versioning {
            Some(Ok(answer)) => observed.versioning = Some(answer.status.map_or_else(|| "Unversioned".to_owned(), |status| status.as_str().to_owned())),
            Some(Err(error)) => observed.unresolved.push(sdk(provider, "read bucket versioning")(error).to_string()),
            None => {}
        }
        match policy {
            Some(Ok(answer)) => observed.public_policy = answer.policy_status.and_then(|status| status.is_public),
            Some(Err(error)) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("NoSuchBucketPolicy") => observed.public_policy = Some(false),
            Some(Err(error)) => observed.unresolved.push(sdk(provider, "read bucket policy status")(error).to_string()),
            None => {}
        }
        match lifecycle {
            Ok(answer) => {
                let enabled = answer.rules().iter().filter_map(|rule| {
                    let expiry = rule.expiration()?;
                    (rule.status() == &ExpirationStatus::Enabled && (expiry.days().is_some() || expiry.date().is_some())).then_some((rule, expiry))
                });
                let whole = |filter: &LifecycleRuleFilter| {
                    filter.prefix().is_none_or(str::is_empty)
                        && filter.tag().is_none()
                        && filter.and().is_none()
                        && filter.object_size_less_than().is_none()
                        && filter.object_size_greater_than().is_none()
                };
                let expires = enabled.map(|(rule, expiry)| {
                    #[expect(deprecated, reason = "S3 still returns Prefix for lifecycle rules created before Filter was introduced")]
                    let prefix = rule.prefix();
                    match (rule.filter(), prefix) {
                        (Some(filter), _) if !whole(filter) => Err("A scoped expiration rule also applies to this bucket"),
                        (None, Some(prefix)) if !prefix.is_empty() => Err("A scoped expiration rule also applies to this bucket"),
                        (None, None) => Err("An expiration rule does not report its object scope"),
                        _ => expiry.days().and_then(|days| u32::try_from(days).ok()).filter(|days| *days > 0).ok_or("A bucket-wide expiration rule does not specify a positive day count"),
                    }
                });
                let (days, unresolved): (BTreeSet<_>, BTreeSet<_>) = expires.partition_result();
                observed.expiration_days = days;
                observed.unresolved.extend(unresolved.into_iter().map(str::to_owned));
            }
            Err(error) if error.as_service_error().and_then(ProvideErrorMetadata::code) == Some("NoSuchLifecycleConfiguration") => {}
            Err(error) => observed.unresolved.push(sdk(provider, "read bucket lifecycle")(error).to_string()),
        }
        Ok(observed)
    }
}

pub async fn store(bucket: &zirbana_document::storage::Bucket, accounts: &Accounts) -> Result<Store, VendorsError> {
    let accounts = accounts.scope(bucket.credential_scope());
    let name = bucket.name();
    let keys = bucket.credential();
    let store = match bucket {
        zirbana_document::storage::Bucket::Aws(bucket) => Store::aws(&accounts.aws_in(bucket.region.as_deref(), name).await?),
        zirbana_document::storage::Bucket::Cloudflare(_) => r2(&accounts, name)?,
        zirbana_document::storage::Bucket::Compatible(store) => {
            let [id, secret] = accounts.keys(keys, name)?;
            Store::compatible(&store.region, store.endpoint.to_string(), id, secret, bucket.session_token().and_then(|setting| accounts.value(setting)), AddressingStyle::Path)
        }
        zirbana_document::storage::Bucket::Backblaze(_) => {
            let [id, secret] = accounts.keys(keys, name)?;
            {
                let (region, endpoint) = accounts.backblaze(id, secret).await?;
                Store::with_endpoint(Provider::Backblaze, region, endpoint.to_string(), id, secret, None)
            }
        }
    };
    Ok(store)
}

fn r2(accounts: &Accounts, target: impl fmt::Display) -> Result<Store, VendorsError> {
    let [id, secret, endpoint] = accounts.keys(cloudflare::R2_CREDENTIAL, target)?;
    Ok(Store::r2(endpoint.to_owned(), id, secret, accounts.value(cloudflare::SESSION_TOKEN)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressingStyle {
    Path,
    VirtualHosted,
}

fn compatible(region: &str, endpoint: String, id: &str, secret: &str, session: Option<&str>, addressing: AddressingStyle) -> Client {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(crate::http::aws_client())
        .endpoint_url(endpoint)
        .region(Region::new(region.to_owned()))
        .credentials_provider(Credentials::new(id, secret, session.map(str::to_owned), None, "configured"))
        .force_path_style(addressing == AddressingStyle::Path)
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    Client::from_conf(config)
}

pub(crate) async fn backblaze_endpoint(id: &str, secret: &str) -> Result<(String, reqwest::Url), VendorsError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Authorization {
        api_info: ApiInfo,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct ApiInfo {
        storage_api: StorageApi,
    }
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct StorageApi {
        s3_api_url: reqwest::Url,
    }
    let provider = Provider::Backblaze;
    let authorization: Authorization = requested(provider, client()?.get("https://api.backblazeb2.com/b2api/v4/b2_authorize_account").basic_auth(id, Some(secret))).await?;
    let endpoint = authorization.api_info.storage_api.s3_api_url;
    let region = endpoint
        .host_str()
        .and_then(|host| host.strip_prefix("s3."))
        .and_then(|host| host.strip_suffix(".backblazeb2.com"))
        .filter(|region| endpoint.scheme() == "https" && !region.contains('.') && !region.is_empty())
        .ok_or_else(|| sdk(provider, "read the account's S3 endpoint")("invalid Backblaze S3 endpoint"))?;
    Ok((region.to_owned(), endpoint))
}
