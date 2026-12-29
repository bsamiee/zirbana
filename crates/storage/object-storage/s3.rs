use core::{error::Error, fmt};
#[cfg(feature = "transfers")]
use std::sync::Arc;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Builder, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::error::{ErrorMetadata, ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::DateTime;
use aws_types::SdkConfig;
use futures::{FutureExt, Stream};
use http::StatusCode;
use url::Url;
use zirbana_accounts::aws_sdk::{self, AccessKey};
use zirbana_accounts::{Location, Provider, ProviderError, Refusal, http::pages, present};

use crate::buckets::{Capabilities, Enforcement, cloudflare};
use crate::endpoint::{AUTOMATIC, AddressingStyle, ChecksumMode, Endpoint};
use crate::objects::ObjectProperty;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ObjectStorage {
    pub(crate) s3: Client,
    pub(crate) provider: Provider,
    pub(crate) capabilities: Capabilities,
    pub(crate) location: Location,
    pub(crate) account: Option<String>,
    #[cfg(feature = "transfers")]
    pub(crate) transfers: Arc<tokio::sync::OnceCell<aws_s3_transfer::Client>>,
}

impl From<Client> for ObjectStorage {
    fn from(s3: Client) -> Self { Self::new(s3, Provider::S3Compatible, Capabilities { .. }) }
}

impl ObjectStorage {
    const AWS: Capabilities = Capabilities { conditional_writes: Enforcement::Supported, conditional_deletes: Enforcement::Supported, .. };
    const SPACES: Capabilities = Capabilities { object_lock: false, missing_properties: &[ObjectProperty::EventHold], .. };

    fn new(s3: Client, provider: Provider, capabilities: Capabilities) -> Self {
        let region = s3.config().region().map(AsRef::as_ref).filter(|region| *region != AUTOMATIC).map(str::to_owned);
        Self {
            s3,
            provider,
            capabilities,
            location: Location { region, zone: None },
            account: None,
            #[cfg(feature = "transfers")]
            transfers: Arc::default(),
        }
    }

    #[must_use]
    pub fn aws(config: &SdkConfig, location: Location) -> Self {
        let region = location.region.clone().map(Region::new).or_else(|| config.region().cloned()).unwrap_or(Region::from_static("us-east-1"));
        let storage = Self::new(Client::from_conf(Builder::from(config).region(region).build()), Provider::Aws, Self::AWS);
        Self { location, ..storage }
    }

    #[must_use]
    pub fn cloudflare(endpoint: &str, key: AccessKey<'_>) -> Self {
        let account = host(endpoint).and_then(|host| Some(host.strip_suffix(cloudflare::HOST)?.split('.').next()?.to_owned()));
        let capabilities = Capabilities { object_lock: false, ..cloudflare::Buckets::CAPABILITIES };
        Self { account, ..Self::from_endpoint(Provider::Cloudflare, capabilities, &Endpoint::cloudflare(endpoint), key) }
    }

    #[must_use]
    pub fn digitalocean(region: &str, key: AccessKey<'_>) -> Self { Self::from_endpoint(Provider::Digitalocean, Self::SPACES, &Endpoint::digitalocean(region), key) }

    #[must_use]
    pub fn compatible(endpoint: &Endpoint, key: AccessKey<'_>) -> Self { Self::from_endpoint(Provider::S3Compatible, Capabilities { .. }, endpoint, key) }

    #[must_use]
    pub fn from_url(url: &str, region: &str, key: AccessKey<'_>) -> Self {
        let endpoint = |supplier: Endpoint| Endpoint { url: url.to_owned(), ..supplier };
        match host(url) {
            Some(host) if host.ends_with(cloudflare::HOST) => Self::cloudflare(url, key),
            Some(host) if host.ends_with(".digitaloceanspaces.com") => Self::from_endpoint(Provider::Digitalocean, Self::SPACES, &endpoint(Endpoint::digitalocean(region)), key),
            Some(host) if [".amazonaws.com", ".amazonaws.com.cn", ".amazonaws.eu"].iter().any(|domain| host.ends_with(domain)) =>
                Self::from_endpoint(Provider::Aws, Self::AWS, &endpoint(Endpoint::aws(region)), key),
            _ => Self::compatible(&Endpoint::compatible(url, region), key),
        }
    }

    pub(crate) fn from_endpoint(provider: Provider, capabilities: Capabilities, endpoint: &Endpoint, key: AccessKey<'_>) -> Self {
        let config = Builder::from(&endpoint.config(key).build()).force_path_style(endpoint.addressing == AddressingStyle::Path);
        Self::new(Client::from_conf(config.build()), provider, capabilities)
    }

    #[must_use]
    pub const fn s3(&self) -> &Client { &self.s3 }

    #[must_use]
    pub fn configured(&self, change: impl FnOnce(Builder) -> Builder) -> Self {
        Self {
            s3: Client::from_conf(change(self.s3.config().to_builder()).build()),
            provider: self.provider,
            capabilities: self.capabilities,
            location: self.location.clone(),
            account: self.account.clone(),
            #[cfg(feature = "transfers")]
            transfers: Arc::default(),
        }
    }

    pub(crate) fn at(&self, region: Option<&str>) -> Self {
        match region {
            Some(region) if self.s3.config().region().is_none_or(|held| held.as_ref() != region) =>
                Self { location: Location { region: (region != AUTOMATIC).then(|| region.to_owned()), zone: None }, ..self.configured(|builder| builder.region(Region::new(region.to_owned()))) },
            _ => self.clone(),
        }
    }

    pub(crate) fn now(&self) -> Option<DateTime> { self.s3.config().time_source().map(|clock| clock.now().into()) }

    pub(crate) fn read_error<E>(&self, operation: &'static str) -> impl Fn(SdkError<E>) -> ProviderError + use<E>
    where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
        aws_sdk::read_error(self.provider, operation)
    }

    pub(crate) fn write_error<E>(&self, operation: &'static str) -> impl Fn(SdkError<E>) -> ProviderError + use<E>
    where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
        aws_sdk::write_error(self.provider, operation)
    }

    pub(crate) fn read<T, E>(&self, operation: &'static str, answer: impl Future<Output = Result<T, SdkError<E>>>) -> impl Future<Output = Result<Option<T>, ProviderError>>
    where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
        let failed = self.read_error(operation);
        Box::pin(answer).map(move |answered| present(answered.map_err(failed)))
    }

    pub(crate) fn write<T, E>(&self, operation: &'static str, answer: impl Future<Output = Result<T, SdkError<E>>>) -> impl Future<Output = Result<(), ProviderError>>
    where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
        let failed = self.write_error(operation);
        Box::pin(answer).map(move |answered| answered.map(drop).map_err(failed))
    }

    pub(crate) fn paginate<'storage, Item, E, Answer>(
        &'storage self,
        operation: &'static str,
        request: impl Fn([Option<String>; 2]) -> Answer + 'storage,
    ) -> impl Stream<Item = Result<Item, ProviderError>>
    where
        Item: 'storage,
        E: ProvideErrorMetadata + Error + Send + Sync + 'static,
        Answer: Future<Output = Result<(Vec<Item>, Option<bool>, [Option<String>; 2]), SdkError<E>>> + 'storage,
    {
        pages(self.provider, [None, None], move |markers| {
            let answer = request(markers);
            async move {
                let (items, is_truncated, next) = answer.await.map_err(self.read_error(operation))?;
                let next = match (is_truncated, next.map(|marker| marker.filter(|marker| !marker.is_empty()))) {
                    (Some(true), [None, _]) => Err(ProviderError::sdk(self.provider, operation)("a truncated page names no next page")),
                    (Some(true), next) => Ok(Some(next)),
                    (Some(false), [None, None]) => Ok(None),
                    (Some(false) | None, _) => Err(ProviderError::incomplete(self.provider, operation)),
                };
                Ok((items, next))
            }
        })
    }

    pub(crate) async fn reconcile<T: PartialEq, Reading, Writing>(
        &self,
        bucket: &str,
        read: impl Fn() -> Reading,
        merged: impl Fn(&T) -> Result<Option<T>, Refusal>,
        write: impl Fn(T) -> Writing,
    ) -> Result<bool, ProviderError>
    where
        Reading: Future<Output = Result<T, ProviderError>>,
        Writing: Future<Output = Result<(), ProviderError>>,
    {
        let merged = |held: &T| merged(held).map_err(|refusal| self.provider.refuse(bucket, refusal));
        let first = read().await?;
        let Some(stated) = merged(&first)? else { return Ok(false) };
        let written = write(stated).await;
        let settled = match read().await.and_then(|held| Ok((merged(&held)?, held))) {
            Ok((None, _)) => Ok(()),
            Ok((Some(_), held)) if held == first => written,
            Ok((Some(again), _)) => write(again).await,
            Err(unread) => written.and(Err(unread.unconfirmed())),
        };
        settled.map(|()| true)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Endpoint {
    pub(crate) fn config(&self, key: AccessKey<'_>) -> aws_types::sdk_config::Builder {
        let (calculation, validation) = match self.checksums {
            ChecksumMode::WhenSupported => (RequestChecksumCalculation::WhenSupported, ResponseChecksumValidation::WhenSupported),
            ChecksumMode::WhenRequired => (RequestChecksumCalculation::WhenRequired, ResponseChecksumValidation::WhenRequired),
        };
        SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(aws_sdk::http_client())
            .endpoint_url(&self.url)
            .region(Region::new(self.region.clone()))
            .credentials_provider(SharedCredentialsProvider::new(key.credentials()))
            .request_checksum_calculation(calculation)
            .response_checksum_validation(validation)
    }
}

fn host(url: &str) -> Option<String> { Url::parse(url).ok()?.host_str().map(str::to_owned) }

pub(crate) fn with_subject<E: ProvideErrorMetadata>(subject: impl fmt::Display, error: SdkError<E>) -> SdkError<ErrorMetadata> {
    error.map_service_error(|error| {
        let reason = format!("{subject}: {}", error.message().or(error.code()).unwrap_or("the store gave no reason"));
        error.meta().clone().into_builder().message(reason).build()
    })
}

pub(crate) fn is_unsupported(error: &ProviderError) -> bool {
    matches!(error.status(), Some(StatusCode::NOT_IMPLEMENTED | StatusCode::METHOD_NOT_ALLOWED)) || matches!(error.refusal(), Some(Refusal::Unsupported(_)))
}
