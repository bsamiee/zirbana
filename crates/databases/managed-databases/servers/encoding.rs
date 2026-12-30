use core::net::IpAddr;
#[cfg(any(feature = "azure", feature = "google", feature = "neon"))]
use core::num::NonZero;
use std::collections::BTreeSet;

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
use jiff::Timestamp;
use url::Host;
use zirbana_accounts::{Provider, ProviderError, Refusal};

use super::orders::Source;

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const EXPIRY: &str = "expires-at";

#[cfg(any(feature = "azure", feature = "google", feature = "neon"))]
pub(super) const POSTGRES_PORT: NonZero<u16> = NonZero::new(5432).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn parse_host(text: &str) -> Option<Host<String>> {
    match text.parse() {
        Ok(IpAddr::V4(address)) => Some(Host::Ipv4(address)),
        Ok(IpAddr::V6(address)) => Some(Host::Ipv6(address)),
        Err(_) => Host::parse(text).ok(),
    }
}

#[cfg(any(feature = "aws", feature = "azure", feature = "digitalocean", feature = "google"))]
pub(super) fn expiry(mark: &str) -> Option<Timestamp> { Timestamp::from_second(mark.parse().ok()?).ok() }

pub(super) fn access_rules<Rule, Rules>(sources: &BTreeSet<Source>, provider: Provider, requirement: &'static str, encode: impl Fn(&Source) -> Option<Rule>) -> Result<Rules, ProviderError>
where Rules: FromIterator<Rule> {
    sources.iter().map(|source| encode(source).ok_or_else(|| provider.refuse(source, Refusal::Unsupported(requirement)))).collect()
}
