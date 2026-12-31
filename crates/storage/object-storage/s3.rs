use core::{error::Error, fmt};
use std::io;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{Builder, Region, RequestChecksumCalculation, ResponseChecksumValidation};
use aws_sdk_s3::error::{BoxError, ProvideErrorMetadata, SdkError};
use aws_smithy_http_client::proxy::ProxyConfig;
use aws_smithy_http_client::tls::{TlsContext, TrustStore};
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpClient, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::{orchestrator::HttpRequest, result::ConnectorError};
use aws_types::{SdkConfig, sdk_config};
use futures::{FutureExt, Stream};
use http::StatusCode;
use rustls_pki_types::{CertificateDer, pem::PemObject};
use url::Url;
use webpki::anchor_from_trusted_cert;
use zirbana_accounts::aws_sdk::{self, AccessKey, read_error, write_error};
use zirbana_accounts::{Location, Provider, ProviderError, Refusal, http::pages, present};

use crate::capabilities::Capabilities;
use crate::endpoint::{ChecksumMode, Endpoint, REGION};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const R2_DOMAIN: &str = ".r2.cloudflarestorage.com";

const DOMAINS: [(&str, Provider); 6] = [
    (".amazonaws.com", Provider::Aws),
    (".amazonaws.com.cn", Provider::Aws),
    (".amazonaws.eu", Provider::Aws),
    (".backblazeb2.com", Provider::Backblaze),
    (".digitaloceanspaces.com", Provider::Digitalocean),
    (R2_DOMAIN, Provider::Cloudflare),
];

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
        let region = s3.config().region().map(AsRef::as_ref).filter(|region| *region != Endpoint::AUTOMATIC_REGION).map(str::to_owned);
        Self {
            s3,
            provider: Provider::S3Compatible,
            capabilities: Capabilities { checksums, .. },
            location: Location { region, zone: None },
            account: None,
            #[cfg(feature = "transfers")]
            transfers: crate::transfers::Transfers::default(),
        }
    }
}

impl ObjectStorage {
    pub fn open(provider: Provider, config: &SdkConfig) -> Self {
        let region = config.region().cloned().unwrap_or(Region::from_static(REGION));
        let is_virtual_hosted = matches!(provider, Provider::Aws | Provider::Digitalocean);
        let storage = Self::from(Client::from_conf(Builder::from(config).region(region).force_path_style(!is_virtual_hosted).build()));
        match provider {
            Provider::S3Compatible => storage,
            provider => Self { provider, capabilities: Capabilities::of(provider), account: config.endpoint_url().and_then(r2_account).map(|(account, _)| account), ..storage },
        }
    }

    pub fn within(&self, location: Location) -> Self {
        let storage = self.at(location.region.as_deref());
        Self { location, ..storage }
    }

    // --- [CLIENT]

    pub const fn s3(&self) -> &Client { &self.s3 }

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

    // --- [REQUESTS]

    pub(crate) fn require<T>(&self, subject: impl fmt::Display, requirement: Result<T, Refusal>) -> Result<T, ProviderError> { requirement.map_err(|refusal| self.provider.refuse(subject, refusal)) }

    pub(crate) fn read<T, E>(&self, answer: impl Future<Output = Result<T, SdkError<E>>>) -> impl Future<Output = Result<Option<T>, ProviderError>>
    where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
        Box::pin(answer).map(|answered| present(answered.map_err(read_error(self.provider))))
    }

    pub(crate) fn write<T, E>(&self, answer: impl Future<Output = Result<T, SdkError<E>>>) -> impl Future<Output = Result<(), ProviderError>>
    where E: ProvideErrorMetadata + Error + Send + Sync + 'static {
        Box::pin(answer).map(|answered| answered.map(drop).map_err(write_error(self.provider)))
    }

    pub(crate) fn paginate<'storage, Item, E, Answer>(&'storage self, request: impl Fn([Option<String>; 2]) -> Answer + 'storage) -> impl Stream<Item = Result<Item, ProviderError>>
    where
        Item: 'storage,
        E: ProvideErrorMetadata + Error + Send + Sync + 'static,
        Answer: Future<Output = Result<(Vec<Item>, Option<bool>, [Option<String>; 2]), SdkError<E>>> + 'storage,
    {
        pages(self.provider, [None, None], move |markers| {
            let answer = request(markers);
            async move {
                let (items, is_truncated, next) = answer.await.map_err(read_error(self.provider))?;
                let next = match (is_truncated, next.map(|marker| marker.filter(|marker| !marker.is_empty()))) {
                    (Some(true), next @ [Some(_), _]) => Ok(Some(next)),
                    (Some(false), [None, None]) => Ok(None),
                    _ => Err(ProviderError::incomplete(self.provider, "a page of a listing")),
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
    pub fn provider(&self) -> Provider {
        let host = host(&self.url).unwrap_or_default();
        DOMAINS.iter().find(|(domain, _)| host.ends_with(domain)).map_or(Provider::S3Compatible, |(_, provider)| *provider)
    }

    pub fn open(&self, key: AccessKey<'_>) -> ObjectStorage {
        let storage = ObjectStorage::open(self.provider(), &self.config(key).build());
        if self.virtual_hosted { storage.configured(|config| config.force_path_style(false)) } else { storage }
    }

    pub(crate) fn config(&self, key: AccessKey<'_>) -> sdk_config::Builder {
        let config = key.config(&self.url, &self.region);
        let config = match self.checksums {
            ChecksumMode::WhenRequired => config,
            ChecksumMode::WhenSupported => config.request_checksum_calculation(RequestChecksumCalculation::WhenSupported).response_checksum_validation(ResponseChecksumValidation::WhenSupported),
        };
        if self.authority.is_some() { config.http_client(self.http_client(ProxyConfig::from_env())) } else { config }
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

pub(crate) fn is_unsupported(error: &ProviderError) -> bool {
    matches!(error.status(), Some(StatusCode::NOT_IMPLEMENTED | StatusCode::METHOD_NOT_ALLOWED)) || matches!(error.refusal(), Some(Refusal::Unsupported(_)))
}
