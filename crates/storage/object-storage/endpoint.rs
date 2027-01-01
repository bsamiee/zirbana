use core::{fmt, num::NonZero};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(8333).unwrap();
pub const REGION: &str = "us-east-1";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, strum::Display, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[strum(serialize_all = "lowercase")]
pub enum Engine {
    Seaweedfs,
    Rustfs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(clippy::enum_variant_names, reason = "The clients of AWS read `WHEN_SUPPORTED` and `WHEN_REQUIRED`")]
pub enum ChecksumMode {
    WhenSupported,
    WhenRequired,
}

impl fmt::Display for ChecksumMode {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(match self {
            Self::WhenSupported => "WHEN_SUPPORTED",
            Self::WhenRequired => "WHEN_REQUIRED",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub url: String,
    pub region: String,
    pub virtual_hosted: bool,
    pub checksums: ChecksumMode,
    pub authority: Option<String>,
}

impl Endpoint {
    pub const AUTOMATIC_REGION: &str = "auto";

    pub fn new(url: &str, region: &str) -> Self { Self { url: url.to_owned(), region: region.to_owned(), virtual_hosted: false, checksums: ChecksumMode::WhenRequired, authority: None } }
    pub fn digitalocean(region: &str) -> Self { Self::new(&format!("https://{region}.digitaloceanspaces.com"), region) }
}
