use core::fmt;

use oci_client::manifest;
use oci_spec::image::{Arch, ImageConfiguration, Os, Platform};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [TEXT]

#[must_use]
pub fn parse(text: &str) -> Option<Platform> {
    let mut parts = text.split('/');
    let (os, architecture, variant) = (Os::from(parts.next()?), Arch::from(parts.next()?), parts.next());
    match (&os, &architecture, variant, parts.next()) {
        (Os::Other(_), ..) | (_, Arch::Other(_), ..) | (_, _, Some(""), _) | (.., Some(_)) => None,
        (_, _, variant, None) => {
            let mut platform = Platform::default();
            platform.set_os(os).set_architecture(architecture).set_variant(variant.map(str::to_owned));
            Some(platform)
        }
    }
}

#[must_use]
pub fn display(platform: &Platform) -> impl fmt::Display {
    fmt::from_fn(|out| {
        write!(out, "{}/{}", platform.os(), platform.architecture())?;
        platform.variant().iter().try_for_each(|variant| write!(out, "/{variant}"))
    })
}

// --- [MATCHING]

#[must_use]
pub fn matches(available: &Platform, wanted: &Platform) -> bool {
    fn stated(value: Option<&str>) -> Option<&str> { value.filter(|text| !text.is_empty()) }
    fn variant(platform: &Platform) -> Option<&str> {
        stated(platform.variant().as_deref()).or(match platform.architecture() {
            Arch::Amd64 => Some("v1"),
            Arch::ARM64 => Some("v8"),
            Arch::ARM => Some("v7"),
            _ => None,
        })
    }
    available.os() == wanted.os()
        && available.architecture() == wanted.architecture()
        && variant(available) == variant(wanted)
        && stated(wanted.os_version().as_deref()).is_none_or(|version| stated(available.os_version().as_deref()) == Some(version))
        && wanted.os_features().iter().flatten().all(|feature| available.os_features().as_ref().is_some_and(|features| features.contains(feature)))
}

#[must_use]
pub fn is_runnable(platform: &Platform) -> bool {
    let unknown = |text: &str| matches!(text, "" | "unknown");
    !matches!(platform.os(), Os::Other(os) if unknown(os)) && !matches!(platform.architecture(), Arch::Other(architecture) if unknown(architecture))
}

// --- [DECODING]

pub(crate) fn described(platform: manifest::Platform) -> Platform {
    let manifest::Platform { architecture, os, os_version, os_features, variant, features } = platform;
    let mut decoded = Platform::default();
    decoded.set_architecture(architecture).set_os(os).set_os_version(os_version).set_os_features(os_features).set_variant(variant).set_features(features);
    decoded
}

pub(crate) fn configured(configuration: &ImageConfiguration) -> Platform {
    let mut decoded = Platform::default();
    decoded
        .set_architecture(configuration.architecture().clone())
        .set_os(configuration.os().clone())
        .set_variant(configuration.variant().clone())
        .set_os_version(configuration.os_version().clone())
        .set_os_features(configuration.os_features().clone());
    decoded
}
