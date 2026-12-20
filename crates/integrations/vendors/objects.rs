use core::fmt;
use std::collections::BTreeSet;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::types::{ExpirationStatus, LifecycleRuleFilter};
use aws_smithy_http_client::tls::Provider::Rustls;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use futures::future::{self, OptionFuture};
use itertools::Itertools;
use serde::{Deserialize, Serialize};
use zirbana_document::provider::{Form, cloudflare, digitalocean};

use crate::account::{Accounts, Provider};
use crate::error::{VendorsError, causes, sdk};
use crate::http::{client, requested};

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bucket {
    pub region: Option<String>,
    pub versioning: Option<String>,
    pub public_policy: Option<bool>,
    pub expiration_days: BTreeSet<u32>,
    pub unresolved: Vec<String>,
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
        self.unresolved.iter().try_for_each(|reason| write!(f, "\n  unresolved: {reason}"))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub async fn observe(form: &Form, bucket: &str, accounts: &Accounts<'_>) -> Result<Option<Bucket>, VendorsError> {
    let accounts = accounts.scope(form.credential_scope());
    let store = match form {
        Form::AwsObjectStorage(aws) => Store::aws(&accounts.aws(&aws.region, form).await?),
        Form::DigitaloceanSpaces(spaces) => {
            let [id, secret] = accounts.keys(digitalocean::SPACES_CREDENTIAL, form)?;
            Store::spaces(&spaces.region, id, secret)
        }
        Form::CloudflareR2 => r2(&accounts, form)?,
        Form::AwsRds(_) | Form::AzurePostgres(_) | Form::GoogleCloudSql(_) | Form::DigitaloceanPostgres(_) | Form::DopplerProject => return Ok(None),
    };
    store.observe(bucket).await.map(Some)
}

#[derive(Debug, Clone)]
pub struct Store {
    client: Client,
    provider: Provider,
    region: Option<String>,
}

impl Store {
    pub fn aws(config: &aws_types::SdkConfig) -> Self {
        Self { client: Client::new(config), provider: Provider::Aws, region: config.region().map(|region| region.as_ref().to_owned()) }
    }

    pub fn spaces(region: &str, id: &str, secret: &str) -> Self {
        Self::with_endpoint(Provider::Digitalocean, region, format!("https://{region}.digitaloceanspaces.com"), id, secret, None)
    }

    pub fn r2(endpoint: String, id: &str, secret: &str, session: Option<&str>) -> Self {
        Self::with_endpoint(Provider::Cloudflare, cloudflare::REGION, endpoint, id, secret, session)
    }

    pub fn compatible(region: &str, endpoint: String, id: &str, secret: &str, session: Option<&str>) -> Self {
        Self::with_endpoint(Provider::S3Compatible, region, endpoint, id, secret, session)
    }

    pub async fn backblaze(id: &str, secret: &str) -> Result<Self, VendorsError> {
        let (region, endpoint) = backblaze_endpoint(id, secret).await?;
        Ok(Self::with_endpoint(Provider::Backblaze, &region, endpoint.to_string(), id, secret, None))
    }

    pub fn connect(self) -> Client { self.client }

    fn with_endpoint(provider: Provider, region: &str, endpoint: String, id: &str, secret: &str, session: Option<&str>) -> Self {
        Self { client: compatible(region, endpoint, id, secret, session), provider, region: (provider != Provider::Cloudflare).then(|| region.to_owned()) }
    }

    pub async fn observe(&self, bucket: &str) -> Result<Bucket, VendorsError> {
        let Self { client, provider, region } = self;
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
        let (lifecycle, versioning, policy) = future::join3(lifecycle, versioning, policy).await;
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
                    filter.prefix().is_none_or(str::is_empty) && filter.tag().is_none() && filter.and().is_none() && filter.object_size_less_than().is_none() && filter.object_size_greater_than().is_none()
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

pub async fn connected(bucket: &zirbana_document::storage::Bucket, accounts: &Accounts<'_>) -> Result<Client, VendorsError> {
    let accounts = accounts.scope(bucket.credential_scope());
    let name = bucket.name();
    let keys = bucket.credential();
    let store = match bucket {
        zirbana_document::storage::Bucket::Aws(bucket) => Store::aws(&accounts.aws_in(bucket.region.as_deref(), name).await?),
        zirbana_document::storage::Bucket::Cloudflare(_) => r2(&accounts, name)?,
        zirbana_document::storage::Bucket::Compatible(store) => {
            let [id, secret] = accounts.keys(keys, name)?;
            Store::compatible(&store.region, store.endpoint.clone(), id, secret, bucket.session_token().and_then(|name| accounts.value(name)))
        }
        zirbana_document::storage::Bucket::Backblaze(_) => {
            let [id, secret] = accounts.keys(keys, name)?;
            Store::backblaze(id, secret).await?
        }
    };
    Ok(store.connect())
}

fn r2(accounts: &Accounts<'_>, target: impl fmt::Display) -> Result<Store, VendorsError> {
    let [id, secret, endpoint] = accounts.keys(cloudflare::R2_CREDENTIAL, target)?;
    Ok(Store::r2(endpoint.to_owned(), id, secret, accounts.value(cloudflare::SESSION_TOKEN)))
}

fn compatible(region: &str, endpoint: String, id: &str, secret: &str, session: Option<&str>) -> Client {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(aws_smithy_http_client::Builder::new().tls_provider(Rustls(CryptoMode::AwsLc)).build_https())
        .endpoint_url(endpoint)
        .region(Region::new(region.to_owned()))
        .credentials_provider(Credentials::new(id, secret, session.map(str::to_owned), None, env!("CARGO_PKG_NAME")))
        .force_path_style(true)
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
        .build();
    Client::from_conf(config)
}

async fn backblaze_endpoint(id: &str, secret: &str) -> Result<(String, reqwest::Url), VendorsError> {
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
