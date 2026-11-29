use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::NEVec;
use secrecy::SecretString;
use zirbana_types::{Generated, Http, HttpPath, Name, Probe, Ready, Stop};

use crate::{Machine, Unit, Use};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const PIN: &str = "ghcr.io/traefik/traefik:v3.8.0@sha256:cd3078e07dfe0c551b1df6fca2697c52f35da0a18c7bd81da4d3b1f012405098";

pub const FRONTS: &str = "/etc/traefik/dynamic/fronts.toml";

pub const BUCKETS: &str = "/etc/traefik/dynamic/buckets.toml";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn machine(_: &Name, _: Use, _: &BTreeMap<Generated, SecretString>) -> Machine {
    const PING: NonZero<u16> = NonZero::new(8080).unwrap();
    const PINGED: HttpPath = HttpPath::from_static("/ping");
    let flags = ["--ping=true", "--global.checkNewVersion=false"];
    let providers = ["--providers.file.directory=/etc/traefik/dynamic", "--providers.providersThrottleDuration=0s"];
    Machine {
        units: NEVec::new(Unit {
            command: NEVec::from(("traefik".to_owned(), iter::chain(flags, providers).map(str::to_owned).collect())),
            port: PING,
            ready: Ready::Probe { probe: Probe::Http(Http { port: PING, path: PINGED }), .. },
            stop: Stop { .. },
            ..
        }),
    }
}
