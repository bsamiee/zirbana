use core::fmt;

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const AUTOMATIC: &str = "auto";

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
}

impl Endpoint {
    #[must_use]
    pub fn aws(region: &str) -> Self {
        let domain = match region.split_once('-') {
            Some(("cn", _)) => "amazonaws.com.cn",
            Some(("eusc", _)) => "amazonaws.eu",
            _ => "amazonaws.com",
        };
        Self { addressing: AddressingStyle::VirtualHosted, checksums: ChecksumMode::WhenSupported, ..Self::compatible(&format!("https://s3.{region}.{domain}"), region) }
    }

    #[must_use]
    pub fn cloudflare(url: &str) -> Self { Self::compatible(url, AUTOMATIC) }

    #[must_use]
    pub fn digitalocean(region: &str) -> Self { Self { addressing: AddressingStyle::VirtualHosted, ..Self::compatible(&format!("https://{region}.digitaloceanspaces.com"), region) } }

    #[must_use]
    pub fn compatible(url: &str, region: &str) -> Self { Self { url: url.to_owned(), region: region.to_owned(), addressing: AddressingStyle::Path, checksums: ChecksumMode::WhenRequired } }
}
