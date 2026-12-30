use core::{error::Error, fmt};
use std::io;
use std::sync::LazyLock;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::endpoint::{DefaultResolver, Params, ResolveEndpoint};
use aws_sdk_s3::config::{BehaviorVersion, Builder, Region, RequestChecksumCalculation, ResponseChecksumValidation, SharedCredentialsProvider};
use aws_sdk_s3::error::{BoxError, ErrorMetadata, ProvideErrorMetadata, SdkError};
use aws_sdk_s3::primitives::DateTime;
use aws_smithy_http_client::proxy::ProxyConfig;
use aws_smithy_http_client::tls::{TlsContext, TrustStore};
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::{orchestrator::HttpRequest, result::ConnectorError};
use aws_types::SdkConfig;
use futures::{FutureExt, Stream};
use http::StatusCode;
use rustls_pki_types::{CertificateDer, pem::PemObject};
use url::Url;
use webpki::anchor_from_trusted_cert;
use zirbana_accounts::aws_sdk::{self, AccessKey};
use zirbana_accounts::{Location, Provider, ProviderError, Refusal, http::pages, present};

use crate::capabilities::{Capabilities, Enforcement, ObjectProperty, Versioning};
use crate::endpoint::{AddressingStyle, ChecksumMode, Endpoint, REGION};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const R2_DOMAIN: &str = ".r2.cloudflarestorage.com";

const DOMAINS: [(&str, Provider); 5] =
    [(".amazonaws.com", Provider::Aws), (".amazonaws.com.cn", Provider::Aws), (".amazonaws.eu", Provider::Aws), (".digitaloceanspaces.com", Provider::Digitalocean), (R2_DOMAIN, Provider::Cloudflare)];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ObjectStorage {
    pub(crate) s3: Client,
    pub(crate) provider: Provider,
    pub(crate) capabilities: Capabilities,
    pub(crate) location: Location,
    pub(crate) account: Option<String>,
    #[cfg(feature = "transfers")]
    pub(crate) transfers: crate::transfers::Transfers,
}

impl From<Client> for ObjectStorage {
    fn from(s3: Client) -> Self {
        let checksums = s3.config().request_checksum_calculation() != Some(&RequestChecksumCalculation::WhenRequired);
        Self::new(s3, Provider::S3Compatible, Capabilities { checksums, .. })
    }
}

impl ObjectStorage {
    const AWS: Capabilities = Capabilities { conditional_writes: Enforcement::Supported, conditional_deletes: Enforcement::Supported, batched_deletes: true, checksums: true, .. };

    const SPACES: Capabilities = Capabilities { longest_retention_days: None, missing_properties: &[ObjectProperty::EventHold], .. };

    pub(crate) const R2: Capabilities = Capabilities {
        versioning: Versioning::Never,
        longest_retention_days: None,
        conditional_writes: Enforcement::Supported,
        conditional_deletes: Enforcement::Unsupported,
        batched_deletes: true,
        checksums: true,
        missing_properties: &[ObjectProperty::Tags, ObjectProperty::WebsiteRedirect, ObjectProperty::EventHold],
    };

    fn new(s3: Client, provider: Provider, capabilities: Capabilities) -> Self {
        let region = s3.config().region().map(AsRef::as_ref).filter(|region| *region != Endpoint::AUTOMATIC_REGION).map(str::to_owned);
        Self {
            s3,
            provider,
            capabilities,
            location: Location { region, zone: None },
            account: None,
            #[cfg(feature = "transfers")]
            transfers: crate::transfers::Transfers::default(),
        }
    }

    // --- [STORES]

    #[must_use]
    pub fn aws(config: &SdkConfig, location: Location) -> Self {
        let region = location.region.clone().map(Region::new).or_else(|| config.region().cloned()).unwrap_or(Region::from_static(REGION));
        let storage = Self::new(Client::from_conf(Builder::from(config).region(region).build()), Provider::Aws, Self::AWS);
        Self { location, ..storage }
    }

    #[must_use]
    pub fn cloudflare(endpoint: &str, key: AccessKey<'_>) -> Self {
        let account = r2_account(endpoint).map(|(account, _)| account);
        Self { account, ..Self::open(Provider::Cloudflare, Self::R2, &Endpoint::cloudflare(endpoint), key) }
    }

    #[must_use]
    pub fn digitalocean(region: &str, key: AccessKey<'_>) -> Self { Self::open(Provider::Digitalocean, Self::SPACES, &Endpoint::digitalocean(region), key) }

    #[must_use]
    pub fn compatible(endpoint: &Endpoint, key: AccessKey<'_>) -> Self {
        Self::open(Provider::S3Compatible, Capabilities { checksums: endpoint.checksums == ChecksumMode::WhenSupported, .. }, endpoint, key)
    }

    #[must_use]
    pub fn from_url(url: &str, region: &str, key: AccessKey<'_>) -> Self {
        let host = host(url).unwrap_or_default();
        let provider = DOMAINS.iter().find(|(domain, _)| host.ends_with(domain)).map(|(_, provider)| *provider);
        let endpoint = Endpoint::compatible(url, region);
        let hosted = |checksums: ChecksumMode| Endpoint { addressing: AddressingStyle::VirtualHosted, checksums, ..endpoint.clone() };
        match provider {
            Some(Provider::Aws) => Self::open(Provider::Aws, Self::AWS, &hosted(ChecksumMode::WhenSupported), key),
            Some(Provider::Cloudflare) => Self::cloudflare(url, key),
            Some(Provider::Digitalocean) => Self::open(Provider::Digitalocean, Self::SPACES, &hosted(ChecksumMode::WhenRequired), key),
            _ => Self::compatible(&endpoint, key),
        }
    }

    pub(crate) fn open(provider: Provider, capabilities: Capabilities, endpoint: &Endpoint, key: AccessKey<'_>) -> Self {
        let config = Builder::from(&endpoint.config(key).build()).force_path_style(endpoint.addressing == AddressingStyle::Path);
        Self::new(Client::from_conf(config.build()), provider, capabilities)
    }

    // --- [CLIENT]

    #[must_use]
    pub const fn s3(&self) -> &Client { &self.s3 }

    #[must_use]
    pub fn configured(&self, change: impl FnOnce(Builder) -> Builder) -> Self {
        Self {
            s3: Client::from_conf(change(self.s3.config().to_builder()).build()),
            #[cfg(feature = "transfers")]
            transfers: self.transfers.with_new_client(),
            ..self.clone()
        }
    }

    pub(crate) fn at(&self, region: Option<&str>) -> Self {
        match region {
            Some(region) if self.s3.config().region().is_none_or(|current| current.as_ref() != region) => Self {
                location: Location { region: (region != Endpoint::AUTOMATIC_REGION).then(|| region.to_owned()), zone: None },
                ..self.configured(|builder| builder.region(Region::new(region.to_owned())))
            },
            _ => self.clone(),
        }
    }

    pub(crate) fn now(&self) -> Option<DateTime> { self.s3.config().time_source().map(|clock| clock.now().into()) }

    // --- [REQUESTS]

    pub(crate) fn require<T>(&self, subject: impl fmt::Display, requirement: Result<T, Refusal>) -> Result<T, ProviderError> { requirement.map_err(|refusal| self.provider.refuse(subject, refusal)) }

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
}

#[derive(Debug)]
struct UnreadableAuthority(String);

impl HttpConnector for UnreadableAuthority {
    fn call(&self, _: HttpRequest) -> HttpConnectorFuture {
        let unsent = ProviderError::NotSent(io::Error::new(io::ErrorKind::InvalidInput, format!("the certificate authority of the store is unreadable: {}", self.0)));
        HttpConnectorFuture::ready(Err(ConnectorError::user(unsent.into())))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ENDPOINTS]

impl Endpoint {
    pub fn aws(region: &str) -> Result<Self, ProviderError> {
        const RESOLVE: &str = "address Amazon S3 in the region";
        static RESOLVER: LazyLock<DefaultResolver> = LazyLock::new(DefaultResolver::new);
        let params = Params::builder().region(region).build().map_err(ProviderError::sdk(Provider::Aws, RESOLVE))?;
        let resolved = ResolveEndpoint::resolve_endpoint(&*RESOLVER, &params).now_or_never().ok_or_else(|| ProviderError::incomplete(Provider::Aws, region))?;
        let address = resolved.map_err(ProviderError::sdk(Provider::Aws, RESOLVE))?;
        Ok(Self { addressing: AddressingStyle::VirtualHosted, checksums: ChecksumMode::WhenSupported, ..Self::compatible(address.url(), region) })
    }

    pub(crate) fn config(&self, key: AccessKey<'_>) -> aws_types::sdk_config::Builder {
        let (calculation, validation) = match self.checksums {
            ChecksumMode::WhenSupported => (RequestChecksumCalculation::WhenSupported, ResponseChecksumValidation::WhenSupported),
            ChecksumMode::WhenRequired => (RequestChecksumCalculation::WhenRequired, ResponseChecksumValidation::WhenRequired),
        };
        let client = match self.authority {
            None => aws_sdk::http_client(),
            Some(_) => self.http_client(ProxyConfig::from_env()),
        };
        SdkConfig::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(client)
            .endpoint_url(&self.url)
            .region(Region::new(self.region.clone()))
            .credentials_provider(SharedCredentialsProvider::new(key.credentials()))
            .request_checksum_calculation(calculation)
            .response_checksum_validation(validation)
    }

    pub(crate) fn http_client(&self, proxy: ProxyConfig) -> SharedHttpClient {
        match self.authority.as_deref().map(trust).transpose() {
            Ok(context) => aws_sdk::http_client_with(proxy, context.unwrap_or_default()),
            Err(defect) => {
                let defect = defect.to_string();
                http_client_fn(move |_, _| SharedHttpConnector::new(UnreadableAuthority(defect.clone())))
            }
        }
    }
}

fn trust(bundle: &str) -> Result<TlsContext, BoxError> {
    let certificates = CertificateDer::pem_slice_iter(bundle.as_bytes()).collect::<Result<Vec<_>, _>>()?;
    (!certificates.is_empty()).ok_or("it holds no certificate")?;
    certificates.iter().try_for_each(|certificate| anchor_from_trusted_cert(certificate).map(drop))?;
    Ok(TlsContext::builder().with_trust_store(TrustStore::empty().with_pem_certificate(bundle)).build()?)
}

fn host(url: &str) -> Option<String> { Url::parse(url).ok()?.host_str().map(str::to_owned) }

pub(crate) fn r2_account(url: &str) -> Option<(String, Option<String>)> {
    let host = host(url)?;
    let name = host.strip_suffix(R2_DOMAIN)?;
    Some(name.split_once('.').map_or_else(|| (name.to_owned(), None), |(account, jurisdiction)| (account.to_owned(), Some(jurisdiction.to_owned()))))
}

// --- [ERRORS]

pub(crate) fn with_subject<E: ProvideErrorMetadata>(subject: impl fmt::Display, error: SdkError<E>) -> SdkError<ErrorMetadata> {
    error.map_service_error(|error| {
        let reason = format!("{subject}: {}", error.message().or(error.code()).unwrap_or("the store gave no reason"));
        error.meta().clone().into_builder().message(reason).build()
    })
}

pub(crate) fn is_unsupported(error: &ProviderError) -> bool {
    matches!(error.status(), Some(StatusCode::NOT_IMPLEMENTED | StatusCode::METHOD_NOT_ALLOWED)) || matches!(error.refusal(), Some(Refusal::Unsupported(_)))
}
