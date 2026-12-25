// Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`. Change that file in place of this one.

use core::num::NonZero;

use crate::reading::{Secret, Value, Variables};

/// PostgreSQL database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationalDatabase {
    pub host: String,
    pub port: NonZero<u16>,
    pub user: String,
    pub password: Secret,
    pub database: String,
    /// Direct connection, for session state, `LISTEN` and advisory locks.
    pub url: Secret,
    /// Connection through the transaction pool, for request handlers and workers.
    pub pool_url: Secret,
    /// Connection of a role that only reads, to the reader endpoint or the primary.
    pub read_url: Secret,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
}

impl Value for RelationalDatabase {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let host = variables.property("HOST");
        let port = variables.property("PORT");
        let user = variables.property("USER");
        let password = variables.property("PASSWORD");
        let database = variables.property("DATABASE");
        let url = variables.property("URL");
        let pool_url = variables.property("POOL_URL");
        let read_url = variables.property("READ_URL");
        let tls = variables.property("TLS");
        Some(Self {
            host: host?,
            port: port?,
            user: user?,
            password: password?,
            database: database?,
            url: url?,
            pool_url: pool_url?,
            read_url: read_url?,
            tls: tls?,
        })
    }
}

/// Bucket behind the S3 API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectStorage {
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: Secret,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
    /// Whether the bucket is named in the path of a URL in place of its host.
    pub force_path_style: bool,
    /// When an S3 client sends a checksum, `WHEN_REQUIRED` or `WHEN_SUPPORTED`.
    pub request_checksum_calculation: String,
}

impl Value for ObjectStorage {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let endpoint = variables.property("ENDPOINT");
        let region = variables.property("REGION");
        let bucket = variables.property("BUCKET");
        let access_key_id = variables.property("ACCESS_KEY_ID");
        let secret_access_key = variables.property("SECRET_ACCESS_KEY");
        let tls = variables.property("TLS");
        let force_path_style = variables.property("FORCE_PATH_STYLE");
        let request_checksum_calculation = variables.property("REQUEST_CHECKSUM_CALCULATION");
        Some(Self {
            endpoint: endpoint?,
            region: region?,
            bucket: bucket?,
            access_key_id: access_key_id?,
            secret_access_key: secret_access_key?,
            tls: tls?,
            force_path_style: force_path_style?,
            request_checksum_calculation: request_checksum_calculation?,
        })
    }
}

/// Keys and channels of a cache, which can evict them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cache {
    pub host: String,
    pub port: NonZero<u16>,
    pub user: String,
    pub password: Secret,
    /// Start of every key and channel this app can use.
    pub prefix: String,
    pub url: Secret,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
}

impl Value for Cache {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let host = variables.property("HOST");
        let port = variables.property("PORT");
        let user = variables.property("USER");
        let password = variables.property("PASSWORD");
        let prefix = variables.property("PREFIX");
        let url = variables.property("URL");
        let tls = variables.property("TLS");
        Some(Self {
            host: host?,
            port: port?,
            user: user?,
            password: password?,
            prefix: prefix?,
            url: url?,
            tls: tls?,
        })
    }
}

/// Keys and channels that stay until they are deleted or expire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyValue {
    pub host: String,
    pub port: NonZero<u16>,
    pub user: String,
    pub password: Secret,
    /// Start of every key and channel this app can use.
    pub prefix: String,
    pub url: Secret,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
}

impl Value for KeyValue {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let host = variables.property("HOST");
        let port = variables.property("PORT");
        let user = variables.property("USER");
        let password = variables.property("PASSWORD");
        let prefix = variables.property("PREFIX");
        let url = variables.property("URL");
        let tls = variables.property("TLS");
        Some(Self {
            host: host?,
            port: port?,
            user: user?,
            password: password?,
            prefix: prefix?,
            url: url?,
            tls: tls?,
        })
    }
}

/// Queue of this app alone, which sends and receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queue {
    /// Service that holds the messages, such as `postgres`.
    pub store: String,
    /// Direct connection, for session state, `LISTEN` and advisory locks.
    pub url: Secret,
    /// Connection through the transaction pool, for request handlers and workers.
    pub pool_url: Secret,
    pub name: String,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
}

impl Value for Queue {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let store = variables.property("STORE");
        let url = variables.property("URL");
        let pool_url = variables.property("POOL_URL");
        let name = variables.property("NAME");
        let tls = variables.property("TLS");
        Some(Self {
            store: store?,
            url: url?,
            pool_url: pool_url?,
            name: name?,
            tls: tls?,
        })
    }
}

/// Queue this app sends to and another app receives from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueSender {
    /// Service that holds the messages, such as `postgres`.
    pub store: String,
    /// Direct connection, for session state, `LISTEN` and advisory locks.
    pub url: Secret,
    /// Connection through the transaction pool, for request handlers and workers.
    pub pool_url: Secret,
    pub name: String,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
}

impl Value for QueueSender {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let store = variables.property("STORE");
        let url = variables.property("URL");
        let pool_url = variables.property("POOL_URL");
        let name = variables.property("NAME");
        let tls = variables.property("TLS");
        Some(Self {
            store: store?,
            url: url?,
            pool_url: pool_url?,
            name: name?,
            tls: tls?,
        })
    }
}

/// Queue this app receives from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueReceiver {
    /// Service that holds the messages, such as `postgres`.
    pub store: String,
    /// Direct connection, for session state, `LISTEN` and advisory locks.
    pub url: Secret,
    /// Connection through the transaction pool, for request handlers and workers.
    pub pool_url: Secret,
    pub name: String,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
}

impl Value for QueueReceiver {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let store = variables.property("STORE");
        let url = variables.property("URL");
        let pool_url = variables.property("POOL_URL");
        let name = variables.property("NAME");
        let tls = variables.property("TLS");
        Some(Self {
            store: store?,
            url: url?,
            pool_url: pool_url?,
            name: name?,
            tls: tls?,
        })
    }
}

/// Event stream this app publishes and subscribes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stream {
    /// Service that holds the messages, such as `postgres`.
    pub store: String,
    /// Direct connection, for session state, `LISTEN` and advisory locks.
    pub url: Secret,
    /// Connection through the transaction pool, for request handlers and workers.
    pub pool_url: Secret,
    pub name: String,
    /// Name of this app, which starts the name of each of its subscriptions.
    pub app: String,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
}

impl Value for Stream {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let store = variables.property("STORE");
        let url = variables.property("URL");
        let pool_url = variables.property("POOL_URL");
        let name = variables.property("NAME");
        let app = variables.property("APP");
        let tls = variables.property("TLS");
        Some(Self {
            store: store?,
            url: url?,
            pool_url: pool_url?,
            name: name?,
            app: app?,
            tls: tls?,
        })
    }
}

/// Identity provider whose tokens this app verifies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub issuer: String,
    pub discovery_url: String,
    /// Address of the keys that sign tokens.
    pub jwks_url: String,
    /// Value the `aud` claim of a token must hold.
    pub audience: String,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
}

impl Value for Identity {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let issuer = variables.property("ISSUER");
        let discovery_url = variables.property("DISCOVERY_URL");
        let jwks_url = variables.property("JWKS_URL");
        let audience = variables.property("AUDIENCE");
        let tls = variables.property("TLS");
        Some(Self {
            issuer: issuer?,
            discovery_url: discovery_url?,
            jwks_url: jwks_url?,
            audience: audience?,
            tls: tls?,
        })
    }
}

/// Identity provider that signs users in to this app, which holds no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityPublicClient {
    pub issuer: String,
    pub discovery_url: String,
    /// Address of the keys that sign tokens.
    pub jwks_url: String,
    /// Value the `aud` claim of a token must hold.
    pub audience: String,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
    pub client_id: String,
    /// Address the provider returns a user to after sign-in.
    pub callback: String,
}

impl Value for IdentityPublicClient {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let issuer = variables.property("ISSUER");
        let discovery_url = variables.property("DISCOVERY_URL");
        let jwks_url = variables.property("JWKS_URL");
        let audience = variables.property("AUDIENCE");
        let tls = variables.property("TLS");
        let client_id = variables.property("CLIENT_ID");
        let callback = variables.property("CALLBACK");
        Some(Self {
            issuer: issuer?,
            discovery_url: discovery_url?,
            jwks_url: jwks_url?,
            audience: audience?,
            tls: tls?,
            client_id: client_id?,
            callback: callback?,
        })
    }
}

/// Identity provider that signs users in to this app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentityConfidentialClient {
    pub issuer: String,
    pub discovery_url: String,
    /// Address of the keys that sign tokens.
    pub jwks_url: String,
    /// Value the `aud` claim of a token must hold.
    pub audience: String,
    /// Whether the server proves its name with a certificate.
    pub tls: bool,
    pub client_id: String,
    pub client_secret: Secret,
    /// Address the provider returns a user to after sign-in.
    pub callback: String,
    /// Scopes to request, separated by spaces.
    pub scopes: String,
}

impl Value for IdentityConfidentialClient {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let issuer = variables.property("ISSUER");
        let discovery_url = variables.property("DISCOVERY_URL");
        let jwks_url = variables.property("JWKS_URL");
        let audience = variables.property("AUDIENCE");
        let tls = variables.property("TLS");
        let client_id = variables.property("CLIENT_ID");
        let client_secret = variables.property("CLIENT_SECRET");
        let callback = variables.property("CALLBACK");
        let scopes = variables.property("SCOPES");
        Some(Self {
            issuer: issuer?,
            discovery_url: discovery_url?,
            jwks_url: jwks_url?,
            audience: audience?,
            tls: tls?,
            client_id: client_id?,
            client_secret: client_secret?,
            callback: callback?,
            scopes: scopes?,
        })
    }
}

/// Process of another app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub host: String,
    pub port: NonZero<u16>,
    pub url: String,
}

impl Value for Process {
    fn read(variables: &mut Variables<'_>) -> Option<Self> {
        let host = variables.property("HOST");
        let port = variables.property("PORT");
        let url = variables.property("URL");
        Some(Self {
            host: host?,
            port: port?,
            url: url?,
        })
    }
}
