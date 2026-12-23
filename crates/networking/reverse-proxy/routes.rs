use core::net::SocketAddr;
use core::time::Duration;

use nonempty_collections::NEBTreeSet;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Route<'route> {
    pub host: &'route str,
    pub path: Option<&'route str>,
    pub listener: Listener<'route>,
    pub backends: &'route NEBTreeSet<SocketAddr>,
    pub response_timeout: Option<Duration>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Listener<'names> {
    Http { entry_point: &'names str },
    Https { entry_point: &'names str, resolver: &'names str },
}
