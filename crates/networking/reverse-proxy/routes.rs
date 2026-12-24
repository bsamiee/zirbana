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

#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("HTTP route for {host}{path} contains a query")]
    Query { host: String, path: String },
    #[error("HTTP route for {host}{path} appears more than once on {entry_point}")]
    Duplicate { host: String, path: String, entry_point: String },
    #[error("HTTP route for {host}{path} has a response timeout of {timeout:?}, which is outside Traefik's duration range")]
    Timeout { host: String, path: String, timeout: Duration },
    #[error("Traefik upstream {0} has no replacement address")]
    Upstream(String),
    #[error("could not write a Traefik configuration as TOML")]
    Encode(#[from] toml::ser::Error),
    #[error("could not read a Traefik configuration as TOML")]
    Decode(#[from] toml::de::Error),
    #[error("could not read Traefik's answer")]
    Answer(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("Traefik has not loaded {0}")]
    Unloaded(String),
}
