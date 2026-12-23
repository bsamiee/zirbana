use core::num::NonZero;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zirbana::app::source::ImageDigest;
use zirbana::hosting::{SelfHostedService, ServiceKind};
use zirbana::names::Name;
use zirbana::quantities::Size;

use crate::postgres::{ENGINE_ROLE_SUFFIX, MAX_IDENTIFIER_LENGTH};

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML inventory lists concrete OCI image pins")]
pub(crate) static IMAGES: LazyLock<BTreeMap<String, ImageDigest>> = LazyLock::new(|| toml::from_str(include_str!("images.toml")).expect("a pinned OCI image inventory"));

pub const REGION: &str = "us-east-1";
const VALKEY_PORT: NonZero<u16> = NonZero::new(6379).unwrap();
const SEAWEEDFS_PORT: NonZero<u16> = NonZero::new(8333).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[expect(clippy::expect_used, reason = "The bundled catalog declares every release image")]
    pub fn image(self) -> &'static ImageDigest { IMAGES.get(self.into()).expect("a published OCI image") }
}

impl From<ServiceEngine> for ImageDigest {
    fn from(engine: ServiceEngine) -> Self { engine.image().clone() }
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
    pub instance: Option<(ServiceKind, ServiceEngine)>,
    pub limit: Option<usize> = None,
    pub dot: char = '_',
    pub routing: Routing = Routing::Direct,
}

#[derive(Debug, Clone, Copy)]
pub struct Requirements {
    pub secrets: &'static [Generated],
    pub volume: Option<&'static str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn engines(selected: SelfHostedService) -> impl Iterator<Item = (ServiceKind, ServiceEngine)> {
    let (engine, kinds): (_, &[_]) = match selected {
        SelfHostedService::Redis => (ServiceEngine::Redis, &[ServiceKind::Cache, ServiceKind::KeyValue]),
        SelfHostedService::Rustfs => (ServiceEngine::Rustfs, &[ServiceKind::ObjectStorage]),
    };
    kinds.iter().map(move |&kind| (kind, engine))
}

#[must_use]
pub const fn interface(category: ServiceKind) -> Interface {
    let relational = Some((category.server(), ServiceEngine::Postgres));
    match category {
        ServiceKind::RelationalDatabase => Interface { instance: relational, limit: Some(MAX_IDENTIFIER_LENGTH - ENGINE_ROLE_SUFFIX), .. },
        ServiceKind::ObjectStorage => Interface { instance: Some((category, ServiceEngine::Seaweedfs)), limit: Some(63), dot: '-', routing: Routing::Proxied },
        ServiceKind::Cache | ServiceKind::KeyValue => Interface { instance: Some((category, ServiceEngine::Valkey)), .. },
        ServiceKind::Queue | ServiceKind::Stream => Interface { instance: relational, .. },
        ServiceKind::Identity => Interface { instance: Some((category, ServiceEngine::Zitadel)), .. },
        ServiceKind::ReverseProxy => Interface { instance: Some((category, ServiceEngine::Traefik)), .. },
        ServiceKind::Process | ServiceKind::SecretStore => Interface { instance: None, .. },
    }
}

#[must_use]
pub const fn ports(engine: ServiceEngine) -> &'static [NonZero<u16>] {
    match engine {
        ServiceEngine::Postgres => &crate::postgres::PORTS,
        ServiceEngine::Redis | ServiceEngine::Valkey => &[VALKEY_PORT],
        ServiceEngine::Seaweedfs => &[SEAWEEDFS_PORT],
        ServiceEngine::Rustfs => const { &[NonZero::new(9000).unwrap()] },
        ServiceEngine::Traefik | ServiceEngine::Cloudflared => &[],
        ServiceEngine::Zitadel => const { &[NonZero::new(8080).unwrap()] },
    }
}

#[must_use]
#[expect(clippy::expect_used, reason = "Each release image is pinned to a tag beginning with a nonzero release major")]
pub fn major(engine: ServiceEngine) -> NonZero<u16> {
    let reference = &engine.image().reference;
    reference.tag().and_then(|tag| tag.trim_start_matches('v').split(|letter: char| !letter.is_ascii_digit()).next()).and_then(|major| major.parse().ok()).expect("a published release major")
}

#[must_use]
#[expect(clippy::expect_used, reason = "`main` and each category's kebab-case word are lowercase words joined by one `-`, all `Name` admits")]
pub fn instance(category: ServiceKind) -> Name {
    let word = match category {
        ServiceKind::RelationalDatabase => "main".to_owned(),
        ServiceKind::ObjectStorage
        | ServiceKind::Cache
        | ServiceKind::KeyValue
        | ServiceKind::Queue
        | ServiceKind::Stream
        | ServiceKind::Identity
        | ServiceKind::ReverseProxy
        | ServiceKind::Process
        | ServiceKind::SecretStore => category.to_string(),
    };
    Name::try_new(word).expect("a category's word")
}

#[must_use]
pub const fn requirements(category: ServiceKind, engine: ServiceEngine) -> Option<Requirements> {
    match (category, engine) {
        (ServiceKind::RelationalDatabase, ServiceEngine::Postgres) => Some(Requirements { secrets: &[Generated::Password], volume: Some("/var/lib/postgresql") }),
        (ServiceKind::Cache | ServiceKind::KeyValue, ServiceEngine::Redis | ServiceEngine::Valkey) => Some(Requirements { secrets: &[Generated::Password], volume: Some("/data") }),
        (ServiceKind::ObjectStorage, ServiceEngine::Seaweedfs) =>
            Some(Requirements { secrets: &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey], volume: Some("/data") }),
        (ServiceKind::ReverseProxy, ServiceEngine::Traefik) => Some(Requirements { secrets: &[], volume: None }),
        _ => None,
    }
}

#[must_use]
pub const fn memory_limit(category: ServiceKind) -> Option<Size> {
    match category {
        ServiceKind::Cache => Some(Size(const { NonZero::new(512 << 20).unwrap() })),
        ServiceKind::KeyValue => Some(Size(const { NonZero::new(1 << 30).unwrap() })),
        _ => None,
    }
}
