use core::fmt;

use itertools::Itertools;
use oci_spec::image::{Arch, Os, Platform};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn new(os: Os, architecture: Arch, variant: Option<String>) -> Platform {
    let mut platform = Platform::default();
    platform.set_os(os).set_architecture(architecture).set_variant(variant.filter(|stated| !stated.is_empty()));
    platform
}

#[must_use]
pub fn parse(text: &str) -> Option<Platform> {
    let mut parts = text.split('/');
    let (os, architecture, variant) = (Os::from(parts.next()?), Arch::from(parts.next()?), parts.next());
    match (&os, &architecture, variant, parts.next()) {
        (Os::Other(_), ..) | (_, Arch::Other(_), ..) | (_, _, Some(""), _) | (.., Some(_)) => None,
        (_, _, variant, None) => Some(new(os, architecture, variant.map(str::to_owned))),
    }
}

#[must_use]
pub fn display(platform: &Platform) -> impl fmt::Display {
    fmt::from_fn(|out| {
        write!(out, "{}/{}", platform.os(), platform.architecture())?;
        platform.variant().iter().try_for_each(|variant| write!(out, "/{variant}"))
    })
}

#[must_use]
pub fn matches(available: &Platform, wanted: &Platform) -> bool {
    fn variant(platform: &Platform) -> Option<&str> {
        platform.variant().as_deref().filter(|stated| !stated.is_empty()).or(match platform.architecture() {
            Arch::Amd64 => Some("v1"),
            Arch::ARM64 => Some("v8"),
            Arch::ARM => Some("v7"),
            _ => None,
        })
    }
    (available.os(), available.architecture(), variant(available)) == (wanted.os(), wanted.architecture(), variant(wanted))
}

#[must_use]
pub fn linux_architectures(platforms: &[Platform]) -> Vec<Arch> {
    let architectures = platforms.iter().filter(|platform| platform.os() == &Os::Linux).map(|platform| platform.architecture().clone());
    architectures.unique_by(Arch::to_string).sorted_by_cached_key(Arch::to_string).collect()
}

#[must_use]
pub fn is_runnable(platform: &Platform) -> bool {
    let unknown = |text: &str| matches!(text, "" | "unknown");
    !matches!(platform.os(), Os::Other(os) if unknown(os)) && !matches!(platform.architecture(), Arch::Other(architecture) if unknown(architecture))
}
