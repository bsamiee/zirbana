use core::iter;
use core::num::NonZero;

use nonempty_collections::NEVec;
use zirbana::app::process::{Http, HttpPath, Probe, Ready, Stop};
use zirbana_reverse_proxy::traefik::Administration;

use super::ServiceDefinition;

// --- [VALUES] --------------------------------------------------------------------------

pub const FRONTS: &str = "/etc/traefik/dynamic/fronts.toml";

pub const BUCKETS: &str = "/etc/traefik/dynamic/buckets.toml";

pub const USER: (u32, u32) = (0, 0);

pub const ADMINISTRATION: Administration = Administration { port: NonZero::new(8080).unwrap() };

pub const PING_PORT: NonZero<u16> = NonZero::new(8081).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn services() -> NEVec<ServiceDefinition> {
    let ping = [format!("--entryPoints.traefik-ping.address=:{PING_PORT}"), "--ping=true".to_owned(), "--ping.entryPoint=traefik-ping".to_owned()];
    let flags = ["--global.checkNewVersion=false", "--providers.file.directory=/etc/traefik/dynamic", "--providers.providersThrottleDuration=0s"].map(str::to_owned);
    NEVec::new(ServiceDefinition {
        command: NEVec::from(("traefik".to_owned(), iter::chain(ADMINISTRATION.arguments(), ping).chain(flags).collect())),
        port: PING_PORT,
        ready: ready(PING_PORT),
        stop: Stop { .. },
        ..
    })
}

pub(super) const fn ready(port: NonZero<u16>) -> Ready<NonZero<u16>> {
    const PINGED: HttpPath = HttpPath::from_static("/ping");
    Ready::Probe { probe: Probe::Http(Http { port, path: PINGED }), .. }
}
