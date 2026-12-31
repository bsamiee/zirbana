use serde::{Deserialize, Serialize};
use zirbana_accounts::{Provider, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [PROPERTIES]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, strum::Display, strum::VariantArray)]
#[serde(rename_all = "camelCase")]
pub enum ObjectProperty {
    #[strum(to_string = "Content-Type")]
    ContentType,
    #[strum(to_string = "Content-Encoding")]
    ContentEncoding,
    #[strum(to_string = "Content-Disposition")]
    ContentDisposition,
    #[strum(to_string = "Content-Language")]
    ContentLanguage,
    #[strum(to_string = "Cache-Control")]
    CacheControl,
    Expires,
    #[strum(to_string = "website redirects")]
    WebsiteRedirect,
    #[strum(to_string = "user metadata")]
    UserMetadata,
    #[strum(to_string = "object tags")]
    Tags,
    #[strum(to_string = "version ID")]
    VersionId,
    #[strum(to_string = "modification time")]
    LastModified,
    #[strum(to_string = "retention")]
    Retention,
    #[strum(to_string = "legal holds")]
    LegalHold,
    #[strum(to_string = "event holds")]
    EventHold,
}

// --- [STORES]

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Versioning {
    Never,
    Optional,
    Always,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema, strum::Display)]
#[serde(rename_all = "camelCase")]
pub enum Enforcement {
    #[strum(to_string = "supported by the selected store")]
    Supported,
    #[strum(to_string = "requested, server enforcement unconfirmed")]
    Requested,
    #[strum(to_string = "not enforced, the store keeps the former object as a version")]
    Recoverable,
    #[strum(to_string = "unsupported, restore blocked")]
    Unsupported,
}

impl Enforcement {
    pub(crate) const fn is_requested(self) -> bool { matches!(self, Self::Supported | Self::Requested) }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub versioning: Versioning = Versioning::Optional,
    pub longest_retention_days: Option<u16> = Some(36_500),
    pub conditional_writes: Enforcement = Enforcement::Requested,
    pub conditional_deletes: Enforcement = Enforcement::Requested,
    pub batched_deletes: bool = false,
    pub checksums: bool = false,
    pub missing_properties: &'static [ObjectProperty] = &[],
}

impl Capabilities {
    pub const fn of(provider: Provider) -> Self {
        match provider {
            Provider::Aws => Self { conditional_writes: Enforcement::Supported, conditional_deletes: Enforcement::Supported, batched_deletes: true, checksums: true, .. },
            Provider::Seaweedfs | Provider::Rustfs => Self { missing_properties: &[ObjectProperty::EventHold], ..Self::of(Provider::Aws) },
            Provider::Cloudflare => Self {
                versioning: Versioning::Never,
                longest_retention_days: None,
                conditional_deletes: Enforcement::Unsupported,
                missing_properties: &[ObjectProperty::Tags, ObjectProperty::WebsiteRedirect, ObjectProperty::EventHold],
                ..Self::of(Provider::Aws)
            },
            Provider::Backblaze => Self {
                versioning: Versioning::Always,
                longest_retention_days: Some(3_000),
                conditional_writes: Enforcement::Recoverable,
                conditional_deletes: Enforcement::Recoverable,
                missing_properties: &[ObjectProperty::Tags, ObjectProperty::WebsiteRedirect, ObjectProperty::EventHold],
                ..
            },
            Provider::Digitalocean => Self { longest_retention_days: None, missing_properties: &[ObjectProperty::EventHold], .. },
            _ => Self { .. },
        }
    }

    pub const fn keeps_versions(self) -> bool { !matches!(self.versioning, Versioning::Never) }

    pub fn keeps(self, property: ObjectProperty) -> bool {
        let has_versions = property != ObjectProperty::VersionId || self.keeps_versions();
        let has_holds = !matches!(property, ObjectProperty::Retention | ObjectProperty::LegalHold) || self.longest_retention_days.is_some();
        has_versions && has_holds && !self.missing_properties.contains(&property)
    }

    pub(crate) fn require_versions(self) -> Result<(), Refusal> { self.keeps_versions().ok_or(Refusal::Unsupported("it keeps one version of each object")) }

    pub(crate) fn require_retention(self) -> Result<u16, Refusal> { self.longest_retention_days.ok_or(Refusal::Unsupported("it cannot lock an object version")) }
}
