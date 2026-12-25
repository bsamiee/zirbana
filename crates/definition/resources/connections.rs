// Written by `cargo xtask generate` from `crates/definition/project/resource/connection.rs`. Change that file in place of this one.

use crate::reading::{Secret, Value, Variables, record};

record! {
    /// PostgreSQL database.
    pub struct RelationalDatabase {
        host: String = "HOST",
        port: core::num::NonZero<u16> = "PORT",
        user: String = "USER",
        password: Secret = "PASSWORD",
        database: String = "DATABASE",
        /// Direct connection, for session state, `LISTEN` and advisory locks.
        url: Secret = "URL",
        /// Connection through the transaction pool, for request handlers and workers.
        pool_url: Secret = "POOL_URL",
        /// Connection of a role that only reads, to the reader endpoint or the primary.
        read_url: Secret = "READ_URL",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
    }

    /// Bucket behind the S3 API.
    pub struct ObjectStorage {
        endpoint: String = "ENDPOINT",
        region: String = "REGION",
        bucket: String = "BUCKET",
        access_key_id: String = "ACCESS_KEY_ID",
        secret_access_key: Secret = "SECRET_ACCESS_KEY",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
        force_path_style: bool = "FORCE_PATH_STYLE",
        /// When an S3 client sends a checksum, `WHEN_REQUIRED` or `WHEN_SUPPORTED`.
        request_checksum_calculation: String = "REQUEST_CHECKSUM_CALCULATION",
    }

    /// Keys and channels of a cache, which can evict them.
    pub struct Cache {
        host: String = "HOST",
        port: core::num::NonZero<u16> = "PORT",
        user: String = "USER",
        password: Secret = "PASSWORD",
        /// Start of every key and channel this app can use.
        prefix: String = "PREFIX",
        url: Secret = "URL",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
    }

    /// Keys and channels that stay until they are deleted or expire.
    pub struct KeyValue {
        host: String = "HOST",
        port: core::num::NonZero<u16> = "PORT",
        user: String = "USER",
        password: Secret = "PASSWORD",
        /// Start of every key and channel this app can use.
        prefix: String = "PREFIX",
        url: Secret = "URL",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
    }

    /// Queue of this app alone, which sends and receives.
    pub struct Queue {
        /// Service that holds the messages, such as `postgres`.
        store: String = "STORE",
        /// Direct connection, for session state, `LISTEN` and advisory locks.
        url: Secret = "URL",
        /// Connection through the transaction pool, for request handlers and workers.
        pool_url: Secret = "POOL_URL",
        name: String = "NAME",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
    }

    /// Queue this app sends to and another app receives from.
    pub struct QueueSender {
        /// Service that holds the messages, such as `postgres`.
        store: String = "STORE",
        /// Direct connection, for session state, `LISTEN` and advisory locks.
        url: Secret = "URL",
        /// Connection through the transaction pool, for request handlers and workers.
        pool_url: Secret = "POOL_URL",
        name: String = "NAME",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
    }

    /// Queue this app receives from.
    pub struct QueueReceiver {
        /// Service that holds the messages, such as `postgres`.
        store: String = "STORE",
        /// Direct connection, for session state, `LISTEN` and advisory locks.
        url: Secret = "URL",
        /// Connection through the transaction pool, for request handlers and workers.
        pool_url: Secret = "POOL_URL",
        name: String = "NAME",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
    }

    /// Event stream this app publishes and subscribes to.
    pub struct Stream {
        /// Service that holds the messages, such as `postgres`.
        store: String = "STORE",
        /// Direct connection, for session state, `LISTEN` and advisory locks.
        url: Secret = "URL",
        /// Connection through the transaction pool, for request handlers and workers.
        pool_url: Secret = "POOL_URL",
        name: String = "NAME",
        /// Name of this app, which starts the name of each of its subscriptions.
        app: String = "APP",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
    }

    /// Identity provider whose tokens this app verifies.
    pub struct Identity {
        issuer: String = "ISSUER",
        discovery_url: String = "DISCOVERY_URL",
        jwks_url: String = "JWKS_URL",
        /// Value the `aud` claim of a token must hold.
        audience: String = "AUDIENCE",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
    }

    /// Identity provider that signs users in to this app, which holds no secret.
    pub struct IdentityPublicClient {
        issuer: String = "ISSUER",
        discovery_url: String = "DISCOVERY_URL",
        jwks_url: String = "JWKS_URL",
        /// Value the `aud` claim of a token must hold.
        audience: String = "AUDIENCE",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
        client_id: String = "CLIENT_ID",
        callback: String = "CALLBACK",
    }

    /// Identity provider that signs users in to this app.
    pub struct IdentityConfidentialClient {
        issuer: String = "ISSUER",
        discovery_url: String = "DISCOVERY_URL",
        jwks_url: String = "JWKS_URL",
        /// Value the `aud` claim of a token must hold.
        audience: String = "AUDIENCE",
        /// Whether the server proves its name with a certificate.
        tls: bool = "TLS",
        client_id: String = "CLIENT_ID",
        client_secret: Secret = "CLIENT_SECRET",
        callback: String = "CALLBACK",
        /// Scopes to request, separated by spaces.
        scopes: String = "SCOPES",
    }

    /// Process of another app.
    pub struct Process {
        host: String = "HOST",
        port: core::num::NonZero<u16> = "PORT",
        url: String = "URL",
    }
}
