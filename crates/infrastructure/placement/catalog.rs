use core::{num::NonZero, ops::RangeInclusive};
use std::{collections::BTreeMap, sync::LazyLock};

use serde::{Deserialize, Serialize};
use zirbana::app::source::ImageDigest;
use zirbana::hosting::{ResourceKind, SelfHostedService, ServiceKind};
use zirbana::{names::Name, quantities::Size};
use zirbana_postgres::installation::{POOLER_PORT, PORT};

use crate::postgres::max_login_length;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, strum::EnumString, strum::IntoStaticStr, schemars::JsonSchema)]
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

    pub(crate) fn accepts(self, name: &str, value: &zirbana::values::SettingValue) -> bool {
        use zirbana::values::SettingValue::{Boolean, Integer, Text};

        let flag = |separators: &[char]| name.split(separators).all(|word| !word.is_empty() && word.bytes().all(|letter| letter.is_ascii_alphanumeric() || letter == b'_'));
        let natural = matches!(value, Integer(0..));
        match self {
            Self::Postgres => true,
            Self::Valkey | Self::Redis => match name {
                "io-threads" => matches!(value, Integer(1..=128)) || self == Self::Valkey && matches!(value, Integer(129..=256)),
                "timeout" | "tcp-keepalive" => matches!(value, Integer(seconds @ 0..) if i32::try_from(*seconds).is_ok()),
                "maxclients" => matches!(value, Integer(count @ 1..) if u32::try_from(*count).is_ok()),
                "aclfile"
                | "user"
                | "requirepass"
                | "port"
                | "bind"
                | "dir"
                | "databases"
                | "save"
                | "dbfilename"
                | "appendonly"
                | "appendfilename"
                | "appenddirname"
                | "maxmemory"
                | "maxmemory-policy"
                | "shutdown-timeout"
                | "repl-diskless-sync-delay"
                | "daemonize"
                | "include" => false,
                _ => flag(&['-']) && !name.bytes().any(|letter| letter.is_ascii_uppercase()) && !matches!(value, Text(text) if text.starts_with("--")),
            },
            Self::Seaweedfs => match name {
                "idleTimeout" | "master.volumeSizeLimitMB" => matches!(value, Integer(1..)),
                "volume.max" | "volume.compactionMBps" | "volume.concurrentUploadLimitMB" | "volume.concurrentDownloadLimitMB" => natural,
                "volume.index" => matches!(value, Text(mode) if matches!(mode.as_str(), "memory" | "leveldb" | "leveldbMedium" | "leveldbLarge")),
                "dir" | "ip" | "ip.bind" | "s3" | "s3.config" | "master.telemetry" | "webdav" | "admin.ui" | "admin.port.legacy" | "s3.autoCreateBucket" | "s3.allowedOrigins" | "s3.iam.readOnly" =>
                    false,
                _ => flag(&['.', '-']) && !name.starts_with("s3.port"),
            },
            Self::Rustfs => match name {
                "RUSTFS_API_RATE_LIMIT_ENABLE" => matches!(value, Boolean(_)),
                "RUSTFS_API_RATE_LIMIT_RPM" | "RUSTFS_API_RATE_LIMIT_BURST" | "RUSTFS_API_RATE_LIMIT_BUCKET_RPM" | "RUSTFS_API_RATE_LIMIT_BUCKET_BURST" =>
                    matches!(value, Integer(count) if u32::try_from(*count).is_ok()),
                "RUSTFS_API_MAX_CONNECTIONS" => natural,
                "RUSTFS_API_OBJECT_MAX_VERSIONS" => matches!(value, Integer(1..)),
                "RUSTFS_VOLUMES"
                | "RUSTFS_ADDRESS"
                | "RUSTFS_ACCESS_KEY"
                | "RUSTFS_ACCESS_KEY_FILE"
                | "RUSTFS_SECRET_KEY"
                | "RUSTFS_SECRET_KEY_FILE"
                | "RUSTFS_SSE_S3_MASTER_KEY"
                | "RUSTFS_CONSOLE_ENABLE"
                | "RUSTFS_CHECK_UPDATE"
                | "RUSTFS_OBS_LOG_DIRECTORY"
                | "RUSTFS_HTTP_GRACEFUL_SHUTDOWN_TIMEOUT" => false,
                _ => name.starts_with("RUSTFS_") && flag(&['_']) && !name.bytes().any(|letter| letter.is_ascii_lowercase()),
            },
            Self::Traefik | Self::Zitadel | Self::Cloudflared => false,
        }
    }

    const fn offering(self) -> Offering {
        match self {
            Self::Postgres => Offering {
                serves: const { &[(ServiceKind::Resource(ResourceKind::Postgres), Some(Size(NonZero::new(512 << 20).unwrap())))] },
                ports: &[PORT, POOLER_PORT],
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
            Self::Seaweedfs | Self::Rustfs => Offering {
                serves: const { &[(ServiceKind::Resource(ResourceKind::Bucket), Some(Size(NonZero::new(256 << 20).unwrap())))] },
                ports: const { &[NonZero::new(8333).unwrap()] },
                requirements: Some(Requirements { secrets: &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey] }),
            },
            Self::Traefik => Offering { serves: const { &[(ServiceKind::ReverseProxy, Some(Size(NonZero::new(64 << 20).unwrap())))] }, requirements: Some(Requirements { .. }), .. },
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
        ServiceKind::Resource(ResourceKind::Postgres | ResourceKind::Stream) | ServiceKind::Queue => Interface { engine: Some(ServiceEngine::Postgres), lengths: 1..=max_login_length(), .. },
        ServiceKind::Resource(ResourceKind::Bucket) => Interface { engine: Some(ServiceEngine::Seaweedfs), lengths: 3..=63, separator: '-', routing: Routing::Proxied, .. },
        ServiceKind::Resource(ResourceKind::Cache) => Interface { engine: Some(ServiceEngine::Valkey), keeps_data: false, .. },
        ServiceKind::Resource(ResourceKind::Kv) => Interface { engine: Some(ServiceEngine::Valkey), .. },
        ServiceKind::Resource(ResourceKind::Identity) => Interface { engine: Some(ServiceEngine::Zitadel), .. },
        ServiceKind::ReverseProxy => Interface { engine: Some(ServiceEngine::Traefik), keeps_data: false, .. },
        ServiceKind::Process => Interface { keeps_data: false, .. },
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
