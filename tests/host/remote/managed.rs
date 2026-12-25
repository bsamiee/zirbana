use core::error::Error;
use core::net::{IpAddr, SocketAddr};
use core::time::Duration;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::{env, io};

use axum::body::Bytes;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::serve::Listener;
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rcgen::{CertifiedKey, KeyPair, generate_simple_self_signed};
use serde_json::{Value, json};
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use sqlx::{AssertSqlSafe, ConnectOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Instant, sleep, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::aws_lc_rs;
use tokio_rustls::rustls::pki_types::PrivateKeyDer;
use tokio_rustls::server::TlsStream;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana_docker_tests::{Object, docker as native};
use zirbana_placement::catalog::ServiceEngine;

use crate::support::machine::{Machine, WITHIN, with};
use crate::support::{Report, own, unique};

// --- [VALUES] --------------------------------------------------------------------------

const API: &str = "api.digitalocean.com";
const ADMINISTRATOR: &str = "doadmin";
const MAINTENANCE: &str = "defaultdb";
const PASSWORD: &str = "zirbana-trial";
const SIZE: &str = "db-s-1vcpu-1gb";

// --- [TYPES] ---------------------------------------------------------------------------

struct Intercepted(TcpListener, TlsAcceptor);

impl Intercepted {
    async fn opened(&self) -> io::Result<(TlsStream<TcpStream>, SocketAddr)> {
        let (mut stream, address) = self.0.accept().await?;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await?);
        }
        stream.write_all(b"HTTP/1.1 200 Connected\r\n\r\n").await?;
        Ok((self.1.accept(stream).await?, address))
    }
}

impl Listener for Intercepted {
    type Addr = SocketAddr;
    type Io = TlsStream<TcpStream>;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if let Ok(opened) = self.opened().await {
                break opened;
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> { self.0.local_addr() }
}

struct Server {
    at: IpAddr,
    certified: CertifiedKey<KeyPair>,
    major: i32,
}

impl Server {
    fn login(&self, database: &str) -> PgConnectOptions {
        let options = PgConnectOptions::new_without_pgpass().host(&self.at.to_string()).username("postgres").password(PASSWORD).database(database);
        options.ssl_mode(PgSslMode::VerifyFull).ssl_root_cert_from_pem(self.certified.cert.pem().into_bytes())
    }

    fn connection(&self, database: &str) -> Value { json!({ "host": self.at, "port": 5432, "ssl": true, "user": ADMINISTRATOR, "password": PASSWORD, "database": database }) }
}

#[derive(Default)]
struct Account {
    cluster: Option<Value>,
    pools: BTreeMap<String, Value>,
}

impl Account {
    fn answer(&mut self, server: &Server, method: &Method, path: &str, body: &[u8]) -> Response {
        let stated = zirbana::decoding::read::<Value>(body).unwrap_or_default();
        let field = |name: &str| stated.get(name).cloned().unwrap_or_default();
        let version = server.major.to_string();
        let answer = match (method, path.trim_start_matches("/v2/").split('/').collect::<Vec<_>>().as_slice()) {
            (&Method::GET, ["account"]) => Some(json!({ "account": { "status": "active", "team": { "uuid": "5df3e3004a17e242b7c20ca6c9fc25b701a47ece" } } })),
            (&Method::GET, ["databases", "options"]) => {
                let offered = json!({ "regions": ["nyc3"], "versions": [version], "layouts": [{ "num_nodes": 1, "sizes": [SIZE] }] });
                Some(json!({ "options": { "pg": offered }, "version_availability": {} }))
            }
            (&Method::GET, ["catalog", ..]) => {
                let attributes = [("vcpu", "1"), ("memory_gb", "1"), ("cpu_type", "Shared")].map(|(name, value)| json!({ "name": name, "value": value }));
                Some(json!({ "skus": [{ "sku": SIZE, "attributes": attributes, "prices": [{ "currency": "USD", "rate": "0.02", "unit": "ITEM_PER_HOUR" }] }] }))
            }
            (&Method::GET, ["databases"]) => Some(json!({ "databases": self.cluster.iter().collect::<Vec<_>>() })),
            (&Method::POST, ["databases"]) => {
                let made = json!({
                    "id": Uuid::new_v4(), "name": field("name"), "engine": "pg", "version": version, "size": field("size"), "num_nodes": 1, "region": field("region"),
                    "status": "online", "tags": field("tags"), "rules": [], "connection": server.connection(MAINTENANCE)
                });
                Some(json!({ "database": self.cluster.insert(made) }))
            }
            (&Method::GET, ["databases", _]) => self.cluster.as_ref().map(|cluster| json!({ "database": cluster })),
            (&Method::GET, ["databases", _, "ca"]) => Some(json!({ "ca": { "certificate": STANDARD.encode(server.certified.cert.pem()) } })),
            (&Method::GET, ["databases", _, "pools"]) => Some(json!({ "pools": self.pools.values().collect::<Vec<_>>() })),
            (&Method::POST, ["databases", _, "pools"]) => {
                let [name, database] = ["name", "db"].map(|name| field(name).as_str().unwrap_or_default().to_owned());
                let pool = json!({ "name": name, "mode": "transaction", "db": database, "user": field("user"), "size": field("size"), "connection": server.connection(&database) });
                self.pools.insert(name, pool.clone());
                Some(json!({ "pool": pool }))
            }
            (&Method::GET, ["databases", _, "pools", name]) => self.pools.get(*name).map(|pool| json!({ "pool": pool })),
            _ => None,
        };
        answer.map_or_else(|| StatusCode::NOT_FOUND.into_response(), |answer| Json(answer).into_response())
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

async fn postgres(machine: &Machine) -> Result<Server, Box<dyn Error>> {
    const CERTIFY: &str = r#"cd "$PGDATA"; printf %s "$CERTIFICATE" > managed.crt; printf %s "$KEY" > managed.key; chown postgres managed.*; chmod 600 managed.key"#;
    let (name, network, image) = (unique("managed-postgres"), machine.project.network().name, ServiceEngine::Postgres.image().to_string());
    own(&machine.docker, &[Object::Named(&name)])?;
    native(&["run", "--detach", "--network", &network, "--name", &name, &format!("--env=POSTGRES_PASSWORD={PASSWORD}"), &image, "postgres", "-c", "listen_addresses=*"], "")?;
    let at = native(&["inspect", &name, "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}"], "")?.trim().parse::<IpAddr>()?;
    let certified = generate_simple_self_signed([API.to_owned(), at.to_string()])?;
    let [certificate, key] = [("CERTIFICATE", certified.cert.pem()), ("KEY", certified.signing_key.serialize_pem())].map(|(variable, value)| format!("--env={variable}={value}"));
    let server = Server { at, certified, major: 0 };
    let started = Instant::now();
    let mut superuser = loop {
        match server.login("postgres").ssl_mode(PgSslMode::Disable).connect().await {
            Err(_) if started.elapsed() < WITHIN => sleep(Duration::from_millis(100)).await,
            opened => break opened?,
        }
    };
    native(&["exec", &certificate, &key, &name, "sh", "-c", CERTIFY], "")?;
    let prepared = [
        format!("CREATE ROLE {ADMINISTRATOR} LOGIN CREATEDB CREATEROLE PASSWORD '{PASSWORD}'"),
        format!("CREATE DATABASE {MAINTENANCE} OWNER {ADMINISTRATOR}"),
        "ALTER SYSTEM SET ssl_cert_file = 'managed.crt'".to_owned(),
        "ALTER SYSTEM SET ssl_key_file = 'managed.key'".to_owned(),
        "ALTER SYSTEM SET ssl = on".to_owned(),
        "SELECT pg_reload_conf()".to_owned(),
    ];
    for statement in prepared {
        sqlx::raw_sql(AssertSqlSafe(statement)).execute(&mut superuser).await?;
    }
    let major = sqlx::query_scalar("SELECT current_setting('server_version_num')::int / 10000").fetch_one(&mut superuser).await?;
    Ok(Server { major, ..server })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_new_database_of_a_provider_runs_its_seed_once_over_a_verified_connection() -> Result<(), Box<dyn Error>> {
    let machine = Machine::start("managed").await?;
    let serve = json!({ "entry": ["sleep", "infinity"] });
    let web = json!({ "id": "app:web", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "processes": { "serve": serve } });
    machine.define(&Value::from(vec![web.clone()]), &json!({}))?;
    machine.converge().await?;

    let server = Arc::new(postgres(&machine).await?);
    let certified = &server.certified;
    let tls = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
    let tls = tls.with_single_cert(vec![certified.cert.der().clone()], PrivateKeyDer::Pkcs8(certified.signing_key.serialize_der().into()))?;
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let (proxy, account, held) = (format!("http://{}", listener.local_addr()?), Arc::new(Mutex::new(Account::default())), Arc::clone(&server));
    let router = Router::new().fallback(async move |method: Method, uri: Uri, body: Bytes| account.lock().answer(&held, &method, uri.path(), &body));
    let _serving = AbortOnDropHandle::new(tokio::spawn(axum::serve(Intercepted(listener, TlsAcceptor::from(Arc::new(tls))), router).into_future()));
    let (trusted, authorities) = (env::var_os("SSL_CERT_FILE").map_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into(), PathBuf::from), machine.path("authorities.pem"));
    fs_err::write(&authorities, [fs_err::read(trusted)?, certified.cert.pem().into_bytes()].join(&b'\n'))?;

    let seed = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 --command="CREATE TABLE seeded AS SELECT current_setting('server_version_num') AS version""#;
    let filled = json!({ "serve": serve, "fill": { "entry": ["sh", "-c", seed], "run": { "seed": "db" } } });
    let web = with(web, &json!({ "resources": { "db": { "postgres": {} } }, "processes": filled }));
    machine.define(&Value::from(vec![web]), &json!({ "hosted": [{ "digitalocean.postgres": { "region": "nyc3", "size": SIZE } }] }))?;
    for _ in 0..2 {
        let mut command = machine.engine(&["apply", "--json", "--timeout", "90s", "production"]);
        command.env("HTTPS_PROXY", &proxy).env("NO_PROXY", ServiceEngine::Postgres.image().reference.registry()).env("SSL_CERT_FILE", &authorities).env("DIGITALOCEAN_TOKEN", "token");
        Report::read(&timeout(WITHIN, command.output()).await??)?.whole()?;
    }
    let rows = sqlx::query_scalar::<_, String>("SELECT version FROM seeded").fetch_all(&mut server.login("web_db").connect().await?).await?;
    assert_eq!(rows.len(), 1, "the first apply fills the new database, and the second would fail on a table that exists");
    Ok(())
}
