use core::{fmt, num::NonZero};

// --- [VALUES] --------------------------------------------------------------------------

pub const PORT: NonZero<u16> = NonZero::new(8333).unwrap();

pub const REGION: &str = "us-east-1";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressingStyle {
    Path,
    VirtualHosted,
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
    pub addressing: AddressingStyle,
    pub checksums: ChecksumMode,
    pub authority: Option<String>,
}

impl Endpoint {
    pub const AUTOMATIC_REGION: &str = "auto";

    #[must_use]
    pub fn cloudflare(url: &str) -> Self { Self::compatible(url, Self::AUTOMATIC_REGION) }

    #[must_use]
    pub fn digitalocean(region: &str) -> Self { Self { addressing: AddressingStyle::VirtualHosted, ..Self::compatible(&format!("https://{region}.digitaloceanspaces.com"), region) } }

    #[must_use]
    pub fn compatible(url: &str, region: &str) -> Self {
        Self { url: url.to_owned(), region: region.to_owned(), addressing: AddressingStyle::Path, checksums: ChecksumMode::WhenRequired, authority: None }
    }
}
