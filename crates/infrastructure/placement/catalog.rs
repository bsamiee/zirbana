use core::{num::NonZero, ops::RangeInclusive};
use std::{collections::BTreeMap, sync::LazyLock};

use serde::{Deserialize, Serialize};
use zirbana::app::source::ImageDigest;
use zirbana::hosting::{ResourceKind, SelfHostedService, ServiceKind};
use zirbana::{names::Name, quantities::Size};
use zirbana_postgres::installation::{Installation, POOLER_PORT, PORT};

use crate::postgres::max_login_length;

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML inventory pins one OCI image per engine, and PostgreSQL's spatial one")]
static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("a pinned OCI image inventory"));

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENGINES]

#[derive(Deserialize)]
struct Images {
    file_tools: ImageDigest,
    postgres_spatial: ImageDigest,
    #[serde(flatten)]
    engines: BTreeMap<ServiceEngine, ImageDigest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, strum::EnumString, strum::IntoStaticStr, schemars::JsonSchema, zirbana::Rewrite)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum ServiceEngine {
    Postgres,
    Valkey,
    Redis,
    Seaweedfs,
    Rustfs,
    Traefik,
    Zitadel,
    Cloudflared,
}

impl ServiceEngine {
    const fn server(self) -> Server {
        match self {
            Self::Postgres => Server {
                serves: const { &[(ServiceKind::Resource(ResourceKind::Postgres), Some(Size(NonZero::new(512 << 20).unwrap())))] },
                ports: &[PORT, POOLER_PORT],
                secrets: Some(&[Generated::Password]),
                ..
            },
            Self::Valkey | Self::Redis => Server {
                serves: const {
                    &[
                        (ServiceKind::Resource(ResourceKind::Cache), Some(Size(NonZero::new(512 << 20).unwrap()))),
                        (ServiceKind::Resource(ResourceKind::Kv), Some(Size(NonZero::new(1024 << 20).unwrap()))),
                    ]
                },
                ports: &[zirbana_valkey::PORT],
                tls_port: Some(zirbana_valkey::TLS_PORT),
                secrets: Some(&[Generated::Password]),
            },
            Self::Seaweedfs | Self::Rustfs => Server {
                serves: const { &[(ServiceKind::Resource(ResourceKind::Bucket), Some(Size(NonZero::new(256 << 20).unwrap())))] },
                ports: &[zirbana_object_storage::PORT],
                secrets: Some(&[Generated::KeyEncryptionKey]),
                ..
            },
            Self::Traefik => Server { serves: const { &[(ServiceKind::ReverseProxy, Some(Size(NonZero::new(64 << 20).unwrap())))] }, secrets: Some(&[]), .. },
            Self::Zitadel => Server { serves: &[(ServiceKind::Resource(ResourceKind::Identity), None)], .. },
            Self::Cloudflared => Server { serves: &[], .. },
        }
    }

    // --- [RELEASE]

    #[expect(clippy::expect_used, reason = "The bundled TOML inventory pins one OCI image per engine")]
    pub fn image(self) -> &'static ImageDigest { IMAGES.engines.get(&self).expect("a pinned OCI image") }

    #[expect(clippy::expect_used, reason = "Each release image is pinned to a tag beginning with a nonzero release major")]
    pub fn major(self) -> NonZero<u16> {
        let tag = self.image().reference.tag().and_then(|tag| tag.trim_start_matches('v').split(|letter: char| !letter.is_ascii_digit()).next());
        tag.and_then(|major| major.parse().ok()).expect("a published release major")
    }

    // --- [SERVICE]

    pub fn serves(self, category: ServiceKind) -> bool { self.server().serves.iter().any(|(served, _)| *served == category) }

    pub fn memory(self, category: ServiceKind) -> Option<Size> { self.server().serves.iter().find(|(served, _)| *served == category).and_then(|(_, memory)| *memory) }

    pub fn fixed_memory(self, category: ServiceKind) -> Option<Size> { self.memory(category).filter(|_| matches!(self, Self::Valkey | Self::Redis)) }

    pub const fn ports(self) -> &'static [NonZero<u16>] { self.server().ports }

    pub const fn tls_port(self) -> Option<NonZero<u16>> { self.server().tls_port }

    pub const fn serves_tls(self) -> bool { self.tls_port().is_some() || matches!(self, Self::Postgres | Self::Traefik) }

    pub const fn secrets(self) -> Option<&'static [Generated]> { self.server().secrets }

    pub const fn is_runnable(self) -> bool { self.secrets().is_some() }
}

impl From<SelfHostedService> for ServiceEngine {
    fn from(service: SelfHostedService) -> Self {
        match service {
            SelfHostedService::Redis => Self::Redis,
            SelfHostedService::Rustfs => Self::Rustfs,
        }
    }
}

struct Server {
    serves: &'static [(ServiceKind, Option<Size>)],
    ports: &'static [NonZero<u16>] = &[],
    tls_port: Option<NonZero<u16>> = None,
    secrets: Option<&'static [Generated]> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display, zirbana::Rewrite)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Generated {
    Password,
    AccessKeyId,
    SecretAccessKey,
    KeyEncryptionKey,
}

// --- [CATEGORIES]

#[derive(Debug)]
pub struct Interface {
    pub engine: Option<ServiceEngine> = None,
    pub lengths: RangeInclusive<usize> = 1..=usize::MAX,
    pub separator: char = '_',
    pub is_proxied: bool = false,
    pub keeps_data: bool = true,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn interface(category: ServiceKind) -> Interface {
    match category {
        ServiceKind::Resource(ResourceKind::Postgres | ResourceKind::Stream) | ServiceKind::Queue => Interface { engine: Some(ServiceEngine::Postgres), lengths: 1..=max_login_length(), .. },
        ServiceKind::Resource(ResourceKind::Bucket) => Interface { engine: Some(ServiceEngine::Seaweedfs), lengths: 3..=63, separator: '-', is_proxied: true, .. },
        ServiceKind::Resource(ResourceKind::Cache) => Interface { engine: Some(ServiceEngine::Valkey), keeps_data: false, .. },
        ServiceKind::Resource(ResourceKind::Kv) => Interface { engine: Some(ServiceEngine::Valkey), .. },
        ServiceKind::Resource(ResourceKind::Identity) => Interface { engine: Some(ServiceEngine::Zitadel), .. },
        ServiceKind::ReverseProxy => Interface { engine: Some(ServiceEngine::Traefik), keeps_data: false, .. },
        ServiceKind::Process => Interface { keeps_data: false, .. },
    }
}

pub fn file_tools() -> &'static ImageDigest { &IMAGES.file_tools }

pub fn database_images() -> [&'static ImageDigest; 4] { [&IMAGES.postgres_spatial, ServiceEngine::Postgres.image(), ServiceEngine::Valkey.image(), ServiceEngine::Redis.image()] }

pub fn postgres_image(installation: &Installation) -> &'static ImageDigest { if installation.is_spatial() { &IMAGES.postgres_spatial } else { ServiceEngine::Postgres.image() } }

#[expect(clippy::expect_used, reason = "`main` and each category's kebab-case word are lowercase words joined by one `-`, all `Name` admits")]
pub fn instance(category: ServiceKind) -> Name {
    let word = if category == ServiceKind::Resource(ResourceKind::Postgres) { "main".to_owned() } else { category.to_string() };
    Name::try_new(word).expect("a category's word")
}
