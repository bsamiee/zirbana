use core::{mem::discriminant, num::NonZero, ops::RangeInclusive};
use std::{collections::BTreeMap, sync::LazyLock};

use serde::{Deserialize, Serialize};
use zirbana::app::source::ImageDigest;
use zirbana::hosting::{ResourceKind, SelfHostedService, ServiceKind};
use zirbana::{names::Name, quantities::Size};
use zirbana_postgres::installation::{ADMINISTRATOR, Installation, PORT};

use crate::postgres::max_login_length;

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML inventory pins one OCI image per engine, and PostgreSQL's spatial one")]
static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("a pinned OCI image inventory"));

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
pub enum ServiceEngine {
    Postgres,
    Traefik,
    Zitadel,
    #[serde(untagged)]
    KeyValue(zirbana_valkey::Engine),
    #[serde(untagged)]
    ObjectStorage(zirbana_object_storage::Engine),
}

impl ServiceEngine {
    #[expect(clippy::expect_used, reason = "The bundled TOML inventory pins one OCI image per engine")]
    pub fn image(self) -> &'static ImageDigest { IMAGES.engines.get(&self).expect("a pinned OCI image") }

    #[expect(clippy::expect_used, reason = "Each release image is pinned to a tag beginning with a nonzero release major")]
    pub fn major(self) -> NonZero<u16> {
        let tag = self.image().reference.tag().and_then(|tag| tag.trim_start_matches('v').split(|letter: char| !letter.is_ascii_digit()).next());
        tag.and_then(|major| major.parse().ok()).expect("a published release major")
    }

    pub fn serves(self, category: ServiceKind) -> bool { interface(category).engine.is_some_and(|usual| discriminant(&usual) == discriminant(&self)) }

    pub fn memory(self, category: ServiceKind) -> Option<Size> {
        let mebibytes: u64 = match (self, category) {
            (Self::Postgres, ServiceKind::Resource(ResourceKind::Postgres)) | (Self::KeyValue(_), ServiceKind::Resource(ResourceKind::Cache)) => 512,
            (Self::KeyValue(_), ServiceKind::Resource(ResourceKind::Kv)) => 1024,
            (Self::ObjectStorage(_), ServiceKind::Resource(ResourceKind::Bucket)) => 256,
            (Self::Traefik, ServiceKind::ReverseProxy) => 64,
            _ => return None,
        };
        NonZero::new(mebibytes << 20).map(Size)
    }

    pub fn fixed_memory(self, category: ServiceKind) -> Option<Size> { self.memory(category).filter(|_| matches!(self, Self::KeyValue(_))) }

    pub const fn administrator(self) -> Option<&'static str> {
        match self {
            Self::Postgres => Some(ADMINISTRATOR),
            Self::KeyValue(_) => Some(zirbana_valkey::ADMINISTRATOR),
            Self::ObjectStorage(_) | Self::Traefik | Self::Zitadel => None,
        }
    }

    pub const fn port(self) -> Option<NonZero<u16>> {
        match self {
            Self::Postgres => Some(PORT),
            Self::KeyValue(_) => Some(zirbana_valkey::PORT),
            Self::ObjectStorage(_) => Some(zirbana_object_storage::PORT),
            Self::Traefik | Self::Zitadel => None,
        }
    }

    pub const fn tls_port(self) -> Option<NonZero<u16>> { if let Self::KeyValue(_) = self { Some(zirbana_valkey::TLS_PORT) } else { None } }
    pub const fn serves_tls(self) -> bool { self.tls_port().is_some() || matches!(self, Self::Postgres | Self::Traefik) }
    pub const fn is_runnable(self) -> bool { !matches!(self, Self::Zitadel) }
}

impl From<SelfHostedService> for ServiceEngine {
    fn from(service: SelfHostedService) -> Self {
        match service {
            SelfHostedService::Redis => Self::KeyValue(zirbana_valkey::Engine::Redis),
            SelfHostedService::Rustfs => Self::ObjectStorage(zirbana_object_storage::Engine::Rustfs),
        }
    }
}

#[derive(Debug)]
pub struct Interface {
    pub engine: Option<ServiceEngine> = None,
    pub lengths: RangeInclusive<usize> = 1..=usize::MAX,
    pub separator: char = '_',
    pub is_proxied: bool = false,
    pub keeps_data: bool = true,
}

#[derive(Deserialize)]
struct Images {
    cloudflared: ImageDigest,
    file_tools: ImageDigest,
    postgres_spatial: ImageDigest,
    #[serde(flatten)]
    engines: BTreeMap<ServiceEngine, ImageDigest>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

zirbana::Rewrite! { ServiceEngine }

pub fn interface(category: ServiceKind) -> Interface {
    match category {
        ServiceKind::Resource(ResourceKind::Postgres | ResourceKind::Stream) | ServiceKind::Queue => Interface { engine: Some(ServiceEngine::Postgres), lengths: 1..=max_login_length(), .. },
        ServiceKind::Resource(ResourceKind::Bucket) =>
            Interface { engine: Some(ServiceEngine::ObjectStorage(zirbana_object_storage::Engine::Seaweedfs)), lengths: 3..=63, separator: '-', is_proxied: true, .. },
        ServiceKind::Resource(ResourceKind::Cache) => Interface { engine: Some(ServiceEngine::KeyValue(zirbana_valkey::Engine::Valkey)), keeps_data: false, .. },
        ServiceKind::Resource(ResourceKind::Kv) => Interface { engine: Some(ServiceEngine::KeyValue(zirbana_valkey::Engine::Valkey)), .. },
        ServiceKind::Resource(ResourceKind::Identity) => Interface { engine: Some(ServiceEngine::Zitadel), .. },
        ServiceKind::ReverseProxy => Interface { engine: Some(ServiceEngine::Traefik), keeps_data: false, .. },
        ServiceKind::Process => Interface { keeps_data: false, .. },
    }
}

pub fn cloudflared() -> &'static ImageDigest { &IMAGES.cloudflared }
pub fn file_tools() -> &'static ImageDigest { &IMAGES.file_tools }
pub fn postgres_image(installation: &Installation) -> &'static ImageDigest { if installation.is_spatial() { &IMAGES.postgres_spatial } else { ServiceEngine::Postgres.image() } }

pub fn database_images() -> impl Iterator<Item = &'static ImageDigest> {
    let engines = IMAGES.engines.iter().filter(|(engine, _)| matches!(engine, ServiceEngine::Postgres | ServiceEngine::KeyValue(_)));
    engines.map(|(_, image)| image).chain([&IMAGES.postgres_spatial])
}

#[expect(clippy::expect_used, reason = "`main` and each category's kebab-case word are lowercase words joined by one `-`, all `Name` admits")]
pub fn instance(category: ServiceKind) -> Name {
    let word = if category == ServiceKind::Resource(ResourceKind::Postgres) { "main".to_owned() } else { category.to_string() };
    word.parse().expect("a category's word")
}
