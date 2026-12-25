use core::num::NonZero;
use core::ops::RangeInclusive;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zirbana::app::source::ImageDigest;
use zirbana::hosting::{ResourceKind, SelfHostedService, ServiceKind};
use zirbana::names::Name;
use zirbana::quantities::Size;
use zirbana_postgres::installation::PORT;
use zirbana_postgres::pgbouncer;

use crate::postgres::longest_name;

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML inventory pins one OCI image per engine, and PostgreSQL's spatial one")]
pub(crate) static IMAGES: LazyLock<Images> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("a pinned OCI image inventory"));

pub const REGION: &str = "us-east-1";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub(crate) struct Images {
    pub(crate) postgres_spatial: ImageDigest,
    #[serde(flatten)]
    engines: BTreeMap<ServiceEngine, ImageDigest>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, strum::IntoStaticStr)]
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
    #[must_use]
    #[expect(clippy::expect_used, reason = "The bundled TOML inventory pins one OCI image per engine")]
    pub fn image(self) -> &'static ImageDigest { IMAGES.engines.get(&self).expect("a pinned OCI image") }

    #[must_use]
    pub const fn is_runnable(self) -> bool { self.offering().requirements.is_some() }

    const fn offering(self) -> Offering {
        match self {
            Self::Postgres => Offering {
                serves: const { &[(ServiceKind::Resource(ResourceKind::Postgres), Some(Size(NonZero::new(512 << 20).unwrap())))] },
                ports: &[PORT, pgbouncer::PORT],
                requirements: Some(Requirements { secrets: &[Generated::Password] }),
            },
            Self::Valkey | Self::Redis => Offering {
                serves: const {
                    &[
                        (ServiceKind::Resource(ResourceKind::Cache), Some(Size(NonZero::new(512 << 20).unwrap()))),
                        (ServiceKind::Resource(ResourceKind::Kv), Some(Size(NonZero::new(1024 << 20).unwrap()))),
                    ]
                },
                ports: &[zirbana_valkey::PORT],
                requirements: Some(Requirements { secrets: &[Generated::Password] }),
            },
            Self::Seaweedfs => Offering {
                serves: const { &[(ServiceKind::Resource(ResourceKind::Bucket), Some(Size(NonZero::new(256 << 20).unwrap())))] },
                ports: const { &[NonZero::new(8333).unwrap()] },
                requirements: Some(Requirements { secrets: &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey] }),
            },
            Self::Traefik => Offering { serves: const { &[(ServiceKind::ReverseProxy, Some(Size(NonZero::new(64 << 20).unwrap())))] }, requirements: Some(Requirements { .. }), .. },
            Self::Rustfs => Offering { serves: &[(ServiceKind::Resource(ResourceKind::Bucket), None)], .. },
            Self::Zitadel => Offering { serves: &[(ServiceKind::Resource(ResourceKind::Identity), None)], .. },
            Self::Cloudflared => Offering { serves: &[], .. },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, derive_more::Display)]
#[serde(rename_all = "kebab-case")]
#[display(rename_all = "kebab-case")]
pub enum Generated {
    Password,
    AccessKeyId,
    SecretAccessKey,
    KeyEncryptionKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Routing {
    Direct,
    Proxied,
}

#[derive(Debug)]
pub struct Interface {
    pub engine: Option<ServiceEngine> = None,
    pub lengths: RangeInclusive<usize> = 1..=usize::MAX,
    pub separator: char = '_',
    pub routing: Routing = Routing::Direct,
    pub keeps_data: bool = true,
}

#[derive(Debug, Clone, Copy)]
pub struct Requirements {
    pub secrets: &'static [Generated] = &[],
}

struct Offering {
    serves: &'static [(ServiceKind, Option<Size>)],
    ports: &'static [NonZero<u16>] = &[],
    requirements: Option<Requirements> = None,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn engines(selected: SelfHostedService) -> impl Iterator<Item = (ServiceKind, ServiceEngine)> {
    let engine = match selected {
        SelfHostedService::Redis => ServiceEngine::Redis,
        SelfHostedService::Rustfs => ServiceEngine::Rustfs,
    };
    engine.offering().serves.iter().map(move |&(kind, _)| (kind, engine))
}

#[must_use]
pub fn interface(category: ServiceKind) -> Interface {
    match category {
        ServiceKind::Resource(ResourceKind::Postgres | ResourceKind::Stream) | ServiceKind::Queue => Interface { engine: Some(ServiceEngine::Postgres), lengths: 1..=longest_name(), .. },
        ServiceKind::Resource(ResourceKind::Bucket) => Interface { engine: Some(ServiceEngine::Seaweedfs), lengths: 3..=63, separator: '-', routing: Routing::Proxied, .. },
        ServiceKind::Resource(ResourceKind::Cache) => Interface { engine: Some(ServiceEngine::Valkey), keeps_data: false, .. },
        ServiceKind::Resource(ResourceKind::Kv) => Interface { engine: Some(ServiceEngine::Valkey), .. },
        ServiceKind::Resource(ResourceKind::Identity) => Interface { engine: Some(ServiceEngine::Zitadel), .. },
        ServiceKind::ReverseProxy => Interface { engine: Some(ServiceEngine::Traefik), keeps_data: false, .. },
        ServiceKind::Process | ServiceKind::SecretStore => Interface { keeps_data: false, .. },
    }
}

#[must_use]
pub const fn ports(engine: ServiceEngine) -> &'static [NonZero<u16>] { engine.offering().ports }

#[must_use]
#[expect(clippy::expect_used, reason = "Each release image is pinned to a tag beginning with a nonzero release major")]
pub fn major(engine: ServiceEngine) -> NonZero<u16> {
    let reference = &engine.image().reference;
    reference.tag().and_then(|tag| tag.trim_start_matches('v').split(|letter: char| !letter.is_ascii_digit()).next()).and_then(|major| major.parse().ok()).expect("a published release major")
}

#[must_use]
#[expect(clippy::expect_used, reason = "`main` and each category's kebab-case word are lowercase words joined by one `-`, all `Name` admits")]
pub fn instance(category: ServiceKind) -> Name {
    let word = if category == ServiceKind::Resource(ResourceKind::Postgres) { "main".to_owned() } else { category.to_string() };
    Name::try_new(word).expect("a category's word")
}

#[must_use]
pub fn requirements(category: ServiceKind, engine: ServiceEngine) -> Option<Requirements> {
    let Offering { serves, requirements, .. } = engine.offering();
    requirements.filter(|_| serves.iter().any(|(kind, _)| *kind == category))
}

#[must_use]
pub fn service_memory(category: ServiceKind, engine: ServiceEngine) -> Option<Size> { engine.offering().serves.iter().find(|(kind, _)| *kind == category).and_then(|(_, memory)| *memory) }
