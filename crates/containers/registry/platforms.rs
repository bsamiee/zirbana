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
    match (level(one), level(other)) {
        _ if (one.os(), one.architecture()) != (other.os(), other.architecture()) => None,
        (Some((base, extended)), Some((other_base, other_extended))) => match (base.cmp(&other_base), extended.cmp(&other_extended)) {
            (Ordering::Equal, order) | (order, Ordering::Equal) => Some(order),
            (order, extension) => (order == extension).then_some(order),
        },
        _ => (one.variant() == other.variant()).then_some(Ordering::Equal),
    }
}

fn level(platform: &Platform) -> Option<(u8, u8)> {
    let stated = platform.variant().as_deref().unwrap_or_default().trim_start_matches('v');
    let (major, minor) = stated.split_once('.').unwrap_or((stated, "0"));
    match (platform.architecture(), major, minor.parse::<u8>().ok()?) {
        (Arch::Amd64, "", 0) => Some((1, 0)),
        (Arch::ARM, "", 0) => Some((7, 0)),
        (Arch::Amd64 | Arch::ARM, version, 0) => Some((version.parse().ok()?, 0)),
        (Arch::ARM64, "" | "8", revision) => Some((revision, 0)),
        (Arch::ARM64, "9", revision) => Some((revision.saturating_add(5), revision.saturating_add(1))),
        _ => None,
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
