use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::SecretString;

use crate::{Generated, Http, HttpPath, Name, Probe, Ready, Service, ServiceMode, Stop};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const PIN: &str = "ghcr.io/traefik/traefik:v3.8.0@sha256:cd3078e07dfe0c551b1df6fca2697c52f35da0a18c7bd81da4d3b1f012405098";

pub const FRONTS: &str = "/etc/traefik/dynamic/fronts.toml";

pub const BUCKETS: &str = "/etc/traefik/dynamic/buckets.toml";

pub const USER: (u32, u32) = (0, 0);

pub(super) const PING: NonZero<u16> = NonZero::new(8080).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) const fn ready(port: NonZero<u16>) -> Ready<NonZero<u16>> {
    const PINGED: HttpPath = HttpPath::from_static("/ping");
    Ready::Probe { probe: Probe::Http(Http { port, path: PINGED }), .. }
}

pub(crate) fn services(_: &Name, _: ServiceMode, _: &BTreeMap<Generated, SecretString>) -> NEVec<Service> {
    let flags = ["--ping=true", "--global.checkNewVersion=false"];
    let providers = ["--providers.file.directory=/etc/traefik/dynamic", "--providers.providersThrottleDuration=0s"];
    NEVec::new(Service { command: NEVec::from(("traefik".to_owned(), iter::chain(flags, providers).map(str::to_owned).collect())), port: PING, ready: ready(PING), stop: Stop { .. }, .. })
}
