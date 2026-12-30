use core::{cmp::Ordering, fmt};

use itertools::Itertools;
use oci_client::manifest;
use oci_spec::image::{Arch, Os, Platform};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn new(os: Os, architecture: Arch, variant: Option<String>) -> Platform {
    let mut platform = Platform::default();
    platform.set_os(os).set_architecture(architecture).set_variant(variant.filter(|variant| !variant.is_empty()));
    platform
}

pub(crate) fn of_entry(entry: manifest::Platform) -> Platform {
    let manifest::Platform { architecture, os, os_version, os_features, variant, features } = entry;
    let mut platform = new(os, architecture, variant);
    platform.set_os_version(os_version).set_os_features(os_features).set_features(features);
    platform
}

#[must_use]
pub fn parse(text: &str) -> Option<Platform> {
    let (os, architecture, variant) = match *text.split('/').collect::<Vec<_>>() {
        [os, architecture] => (os, architecture, None),
        [os, architecture, variant] if !variant.is_empty() => (os, architecture, Some(variant.to_owned())),
        _ => return None,
    };
    match (Os::from(os), Arch::from(architecture)) {
        (Os::Other(_), _) | (_, Arch::Other(_)) => None,
        (os, architecture) => Some(new(os, architecture, variant)),
    }
}

#[must_use]
pub fn display(platform: &Platform) -> impl fmt::Display {
    fmt::from_fn(|out| {
        match (platform.os_version().as_deref().unwrap_or_default(), platform.os_features().as_deref().unwrap_or_default()) {
            ("", []) => write!(out, "{}", platform.os()),
            (version, features) => write!(out, "{}({version}{})", platform.os(), features.iter().format_with("", |feature, write| write(&format_args!("+{feature}")))),
        }?;
        write!(out, "/{}", platform.architecture())?;
        platform.variant().iter().filter(|variant| !variant.is_empty()).try_for_each(|variant| write!(out, "/{variant}"))
    })
}

#[must_use]
pub fn normalized(mut platform: Platform) -> Platform {
    let variant = Some(variant(&platform)).filter(|&variant| variant != base_variant(platform.architecture())).map(str::to_owned);
    platform.set_variant(variant);
    platform
}

#[must_use]
pub fn runs(machine: &Platform, image: &Platform) -> bool { compare(machine, image).is_some_and(Ordering::is_ge) }

pub(crate) fn compare(one: &Platform, other: &Platform) -> Option<Ordering> {
    let is_one_system = (one.os(), one.architecture()) == (other.os(), other.architecture()) && one.os_version().as_ref().zip(other.os_version().as_ref()).is_none_or(|(one, other)| one == other);
    let [one, other] = [one, other].map(variant);
    let generation = |variant: &str| variant.trim_start_matches('v').parse::<u8>().ok();
    match (is_one_system, one == other) {
        (false, _) => None,
        (true, true) => Some(Ordering::Equal),
        (true, false) => Some(generation(one)?.cmp(&generation(other)?)),
    }
}

pub(crate) fn is_known(platform: &Platform) -> bool { [platform.os().to_string(), platform.architecture().to_string()].iter().all(|name| !matches!(name.as_str(), "" | "unknown")) }

fn variant(platform: &Platform) -> &str { platform.variant().as_deref().filter(|variant| !variant.is_empty()).unwrap_or_else(|| base_variant(platform.architecture())) }

const fn base_variant(architecture: &Arch) -> &'static str {
    match architecture {
        Arch::Amd64 => "v1",
        Arch::ARM => "v7",
        Arch::ARM64 => "v8",
        _ => "",
    }
}
