use core::net::SocketAddr;
use core::time::Duration;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
pub enum RouteError {
    #[error("HTTP route for {host}{path} contains a query")]
    Query { host: String, path: String },
    #[error("HTTP route for {host}{path} appears more than once on {entry_point}")]
    Duplicate { host: String, path: String, entry_point: String },
    #[error("response timeout {0:?} cannot be represented by Traefik")]
    Timeout(Duration),
    #[error("Traefik upstream {0} does not name a socket")]
    Upstream(String),
    #[error("Traefik upstream {0} has no replacement address")]
    UnknownUpstream(SocketAddr),
    #[error("could not write a Traefik configuration as TOML")]
    Encode(#[from] toml::ser::Error),
    #[error("could not read a Traefik configuration as TOML")]
    Decode(#[from] toml::de::Error),
    #[error("a Traefik configuration contains invalid UTF-8")]
    Text(#[from] core::str::Utf8Error),
    #[error("could not encode a Traefik rule or transport")]
    Rule(#[from] serde_json::Error),
}
