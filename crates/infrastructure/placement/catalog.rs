use core::num::NonZero;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use serde::{Deserialize, Serialize};
use zirbana::app::source::ImageDigest;
use zirbana::names::Name;
use zirbana::provider::aws;
use zirbana::quantities::Size;
use zirbana::service::ServiceKind;
use zirbana::service::self_hosted::SelfHosted;

use self::postgres::{ENGINE_ROLE_SUFFIX, MAX_IDENTIFIER_LENGTH};

// --- [MODULES] -------------------------------------------------------------------------

pub mod postgres;

// --- [VALUES] --------------------------------------------------------------------------

#[expect(clippy::expect_used, reason = "The bundled TOML inventory lists concrete OCI image pins")]
static IMAGES: LazyLock<BTreeMap<String, ImageDigest>> = LazyLock::new(|| toml::from_str(include_str!("../../definition/project/images.toml")).expect("a pinned OCI image inventory"));

pub const REGION: &str = "us-east-1";
const VALKEY_PORT: NonZero<u16> = NonZero::new(6379).unwrap();
const SEAWEEDFS_PORT: NonZero<u16> = NonZero::new(8333).unwrap();

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, derive_more::Display, strum::IntoStaticStr)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Member {
    Postgres,
    Valkey,
    Redis,
    Seaweedfs,
    Rustfs,
    Traefik,
    Zitadel,
    Cloudflared,
}

impl Member {
    #[must_use]
    #[expect(clippy::expect_used, reason = "The bundled catalog declares every release image")]
    pub fn image(self) -> &'static ImageDigest { IMAGES.get(self.into()).expect("a published OCI image") }
}

impl From<Member> for ImageDigest {
    fn from(member: Member) -> Self { member.image().clone() }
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

#[derive(Debug, Clone, PartialEq, Eq, derive_more::Display)]
#[display("port {port} of `{instance}`")]
pub struct InstancePort {
    pub instance: Name,
    pub port: NonZero<u16>,
}

#[derive(Debug)]
pub struct Interface {
    pub instance: Option<(ServiceKind, Member)>,
    pub limit: Option<usize> = None,
    pub dot: char = '_',
    reserved: Option<fn(&str) -> bool> = None,
    pub routing: Routing = Routing::Direct,
}

impl Interface {
    #[must_use]
    pub fn reserves_name(&self, name: &str) -> bool { self.reserved.is_some_and(|reserved| reserved(name)) }
}

#[derive(Debug, Clone, Copy)]
pub struct Requirements {
    pub secrets: &'static [Generated],
    pub volume: Option<&'static str>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn engines(selected: SelfHosted) -> impl Iterator<Item = (ServiceKind, Member)> {
    let (member, kinds): (_, &[_]) = match selected {
        SelfHosted::Redis => (Member::Redis, &[ServiceKind::Cache, ServiceKind::KeyValue]),
        SelfHosted::Rustfs => (Member::Rustfs, &[ServiceKind::ObjectStorage]),
    };
    kinds.iter().map(move |&kind| (kind, member))
}

#[must_use]
pub const fn interface(category: ServiceKind) -> Interface {
    let relational = Some((ServiceKind::RelationalDatabase, Member::Postgres));
    match category {
        ServiceKind::RelationalDatabase => Interface { instance: relational, limit: Some(MAX_IDENTIFIER_LENGTH - ENGINE_ROLE_SUFFIX), .. },
        ServiceKind::ObjectStorage => Interface { instance: Some((category, Member::Seaweedfs)), limit: Some(63), dot: '-', reserved: Some(aws::reserves_bucket_name), routing: Routing::Proxied },
        ServiceKind::Cache | ServiceKind::KeyValue => Interface { instance: Some((category, Member::Valkey)), .. },
        ServiceKind::Queue | ServiceKind::Stream => Interface { instance: relational, .. },
        ServiceKind::Identity => Interface { instance: Some((category, Member::Zitadel)), .. },
        ServiceKind::ReverseProxy => Interface { instance: Some((category, Member::Traefik)), .. },
        ServiceKind::Process => Interface { instance: None, .. },
    }
}

#[must_use]
pub const fn ports(member: Member) -> &'static [NonZero<u16>] {
    match member {
        Member::Postgres => &postgres::PORTS,
        Member::Redis | Member::Valkey => &[VALKEY_PORT],
        Member::Seaweedfs => &[SEAWEEDFS_PORT],
        Member::Rustfs => const { &[NonZero::new(9000).unwrap()] },
        Member::Traefik | Member::Cloudflared => &[],
        Member::Zitadel => const { &[NonZero::new(8080).unwrap()] },
    }
}

#[must_use]
#[expect(clippy::expect_used, reason = "Each release image is pinned to a tag beginning with a nonzero release major")]
pub fn major(member: Member) -> NonZero<u16> {
    let reference = &member.image().reference;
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
        | ServiceKind::Process => category.to_string(),
    };
    Name::try_new(word).expect("a category's word")
}

#[must_use]
pub const fn requirements(category: ServiceKind, member: Member) -> Option<Requirements> {
    match (category, member) {
        (ServiceKind::RelationalDatabase, Member::Postgres) => Some(Requirements { secrets: &[Generated::Password], volume: Some("/var/lib/postgresql") }),
        (ServiceKind::Cache | ServiceKind::KeyValue, Member::Redis | Member::Valkey) => Some(Requirements { secrets: &[Generated::Password], volume: Some("/data") }),
        (ServiceKind::ObjectStorage, Member::Seaweedfs) => Some(Requirements { secrets: &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey], volume: Some("/data") }),
        (ServiceKind::ReverseProxy, Member::Traefik) => Some(Requirements { secrets: &[], volume: None }),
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
