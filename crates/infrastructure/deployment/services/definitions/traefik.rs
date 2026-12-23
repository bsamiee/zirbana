use core::iter;
use core::num::NonZero;

use nonempty_collections::NEVec;
use zirbana::app::process::{Http, HttpPath, Probe, Ready, Stop};

use super::ServiceDefinition;

// --- [VALUES] --------------------------------------------------------------------------

pub const FRONTS: &str = "/etc/traefik/dynamic/fronts.toml";

pub const BUCKETS: &str = "/etc/traefik/dynamic/buckets.toml";

pub const USER: (u32, u32) = (0, 0);

pub const ADMIN_PORT: NonZero<u16> = NonZero::new(8080).unwrap();

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn services() -> NEVec<ServiceDefinition> {
    let flags = ["--ping=true", "--api.insecure=true", "--api.dashboard=false", "--global.checkNewVersion=false"];
    let providers = ["--providers.file.directory=/etc/traefik/dynamic", "--providers.providersThrottleDuration=0s"];
    NEVec::new(ServiceDefinition {
        command: NEVec::from(("traefik".to_owned(), iter::chain(flags, providers).map(str::to_owned).collect())),
        port: ADMIN_PORT,
        ready: ready(ADMIN_PORT),
        stop: Stop { .. },
        ..
    })
}

pub(super) const fn ready(port: NonZero<u16>) -> Ready<NonZero<u16>> {
    const PINGED: HttpPath = HttpPath::from_static("/ping");
    Ready::Probe { probe: Probe::Http(Http { port, path: PINGED }), .. }
}
