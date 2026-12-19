use core::fmt;
use std::collections::BTreeSet;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use aws_sdk_s3::error::ProvideErrorMetadata;
use aws_sdk_s3::types::{ExpirationStatus, LifecycleRuleFilter};
use aws_smithy_http_client::tls::Provider::Rustls;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use futures::future::{self, OptionFuture};
use itertools::Itertools;
use serde::Serialize;
use zirbana_document::{Form, cloudflare, digitalocean};

use crate::{Accounts, Provider, VendorsError, causes, sdk};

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
    let compatible = |region: &str, endpoint: String, id: &str, secret: &str, session: Option<&str>| {
        let config = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(aws_smithy_http_client::Builder::new().tls_provider(Rustls(CryptoMode::AwsLc)).build_https())
            .endpoint_url(endpoint)
            .region(Region::new(region.to_owned()))
            .credentials_provider(Credentials::new(id, secret, session.map(str::to_owned), None, env!("CARGO_PKG_NAME")))
            .force_path_style(true)
            .build();
        Client::from_conf(config)
    };
    let (client, provider, region) = match form {
        Form::AwsObjectStorage(aws) => (Client::new(&accounts.aws(&aws.region, form).await?), Provider::Aws, Some(&aws.region)),
        Form::DigitaloceanSpaces(spaces) => {
            let keys = accounts.select(digitalocean::SPACES_CREDENTIAL, form)?;
            let [id, secret] = keys.as_slice() else { return Err(sdk(Provider::Digitalocean, "read Spaces credentials")("incomplete key pair")) };
            let endpoint = format!("https://{}.digitaloceanspaces.com", spaces.region);
            (compatible(&spaces.region, endpoint, id, secret, None), Provider::Digitalocean, Some(&spaces.region))
        }
        Form::CloudflareR2 => {
            let keys = accounts.select(cloudflare::R2_CREDENTIAL, form)?;
            let [id, secret, endpoint] = keys.as_slice() else { return Err(sdk(Provider::Cloudflare, "read R2 credentials")("incomplete S3 endpoint or key pair")) };
            let client = compatible(cloudflare::REGION, (*endpoint).to_owned(), id, secret, accounts.value(cloudflare::SESSION_TOKEN));
            (client, Provider::Cloudflare, None)
        }
        Form::AwsRds(_) | Form::AzurePostgres(_) | Form::GoogleCloudSql(_) | Form::DigitaloceanPostgres(_) | Form::DopplerProject => return Ok(None),
    };
    let head = client.head_bucket().bucket(bucket).send().await.map_err(|error| {
        let operation = "confirm bucket access. A missing bucket and denied access can return the same response";
        match error.raw_response().and_then(|answer| answer.headers().get("x-amz-bucket-region")).zip(region) {
            Some((actual, expected)) if actual != expected.as_str() => sdk(provider, operation)(format!("Requested region {expected}, bucket reports {actual}: {}", causes(&error))),
            _ => sdk(provider, operation)(error),
        }
    })?;
    let mut observed = Bucket { region: head.bucket_region, ..Bucket::default() };
    if let (Some(wanted), Some(actual)) = (region, &observed.region)
        && wanted != actual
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
    Ok(Some(observed))
}
