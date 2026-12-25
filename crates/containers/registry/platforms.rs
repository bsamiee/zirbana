use core::cmp::Ordering;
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
pub fn compare(one: &Platform, other: &Platform) -> Option<Ordering> {
    let is_one_system = (one.os(), one.architecture()) == (other.os(), other.architecture()) && one.os_version().as_ref().zip(other.os_version().as_ref()).is_none_or(|(one, other)| one == other);
    match (is_one_system, one.variant() == other.variant()) {
        (false, _) => None,
        (true, true) => Some(Ordering::Equal),
        (true, false) => level(one)?.partial_cmp(&level(other)?),
    }
}

fn level(platform: &Platform) -> Option<u8> {
    match (platform.architecture(), platform.variant().as_deref().unwrap_or_default()) {
        (Arch::Amd64, "") => Some(1),
        (Arch::ARM, "") => Some(7),
        (Arch::ARM64, "") => Some(8),
        (_, stated) => stated.trim_start_matches('v').parse().ok(),
    }
}

#[must_use]
pub fn linux_architectures(platforms: &[Platform]) -> Vec<Arch> {
    let architectures = platforms.iter().filter(|platform| platform.os() == &Os::Linux).map(|platform| platform.architecture().clone());
    architectures.sorted_by_cached_key(Arch::to_string).dedup().collect()
}

pub(crate) fn is_runnable(platform: &Platform) -> bool {
    let unknown = |text: &str| matches!(text, "" | "unknown");
    !matches!(platform.os(), Os::Other(os) if unknown(os)) && !matches!(platform.architecture(), Arch::Other(architecture) if unknown(architecture))
}
