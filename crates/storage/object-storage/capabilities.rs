use serde::Serialize;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Support {
    Supported,
    Unsupported,
    Unknown,
}

impl Support {
    #[must_use]
    pub const fn is_supported(self) -> bool { matches!(self, Self::Supported) }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub conditional_put: Support,
    pub additional_checksums: Support,
    pub batch_delete: Support,
    pub bucket_creation: Support,
    pub versioning: Support,
    pub public_policy: Support,
    pub object_lock: Support,
    pub encryption: Support,
}

impl Capabilities {
    pub const AWS: Self = Self {
        conditional_put: Support::Supported,
        additional_checksums: Support::Supported,
        batch_delete: Support::Supported,
        bucket_creation: Support::Supported,
        versioning: Support::Supported,
        public_policy: Support::Supported,
        object_lock: Support::Supported,
        encryption: Support::Supported,
    };

    pub const BACKBLAZE: Self = Self { batch_delete: Support::Supported, object_lock: Support::Supported, encryption: Support::Supported, ..Self::COMPATIBLE };

    pub const CLOUDFLARE: Self = Self {
        conditional_put: Support::Supported,
        additional_checksums: Support::Unsupported,
        batch_delete: Support::Supported,
        versioning: Support::Unsupported,
        encryption: Support::Supported,
        ..Self::COMPATIBLE
    };

    pub const COMPATIBLE: Self = Self {
        conditional_put: Support::Unknown,
        additional_checksums: Support::Unknown,
        batch_delete: Support::Unknown,
        bucket_creation: Support::Unknown,
        versioning: Support::Supported,
        public_policy: Support::Unknown,
        object_lock: Support::Unknown,
        encryption: Support::Unknown,
    };

    pub const DIGITALOCEAN: Self = Self { batch_delete: Support::Supported, ..Self::COMPATIBLE };

    pub(crate) const AWS_ENDPOINT: Self =
        Self { conditional_put: Support::Unknown, additional_checksums: Support::Unknown, batch_delete: Support::Unknown, bucket_creation: Support::Unknown, ..Self::AWS };
}
