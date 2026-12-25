use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use async_trait::async_trait;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use http::StatusCode;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tokio::runtime::Runtime;
use tokio::time::timeout;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, online, reply};
use zirbana_docker_tests::docker as native;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::PORT;

use crate::database::settings::Own;
use crate::support::Report;
use crate::support::machine::{Machine, WITHIN, app, with};

// --- [FIXTURES] ------------------------------------------------------------------------

const CLUSTER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

const PASSWORD: &str = "managed-trial";

const SIZE: &str = "db-s-1vcpu-1gb";

#[derive(Debug)]
struct Digitalocean {
    connection: Value,
    authority: String,
    cluster: Mutex<Option<Value>>,
    pools: Mutex<BTreeMap<String, Value>>,
    admitted: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl Cloud for Digitalocean {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let body = str::from_utf8(request.body()).ok().and_then(|text| text.parse::<Value>().ok()).unwrap_or_default();
        let (Self { connection, authority, .. }, mut held, mut pools) = (self, self.cluster.lock(), self.pools.lock());
        let pooled = |name: &str| {
            let reached = with(connection.clone(), &json!({ "database": body.get("db") }));
            with(body.clone(), &json!({ "name": name, "connection": reached }))
        };
        let cluster =
            |ordered: &Value| with(with(json!({ "rules": [] }), ordered), &json!({ "id": CLUSTER, "engine": "pg", "version": "19", "num_nodes": 1, "status": "online", "connection": connection }));
        let path = request.uri().path().trim_start_matches("/v2/").split('/').collect::<Vec<_>>();
        let answer = match (request.method().as_str(), path.as_slice()) {
            ("GET", ["", ""]) => Some("198.51.100.9\n".into()),
            ("PUT", ["databases", CLUSTER, "firewall"]) => held.as_mut().map(|ordered| {
                self.admitted.lock().extend(body.get("rules").cloned());
                *ordered = with(ordered.clone(), &body);
                json!({})
            }),
            ("GET", ["account"]) => Some(json!({ "account": { "status": "active", "team": { "uuid": "team" } } })),
            ("GET", ["databases", "options"]) => {
                let offered = json!({ "regions": ["nyc3"], "versions": ["19"], "layouts": [{ "num_nodes": 1, "sizes": [SIZE] }] });
                Some(json!({ "options": { "pg": offered } }))
            }
            ("GET", ["catalog", ..]) => {
                let attributes = [("vcpu", "1"), ("memory_gb", "1"), ("cpu_type", "Shared")].map(|(name, value)| json!({ "name": name, "value": value }));
                Some(json!({ "skus": [{ "sku": SIZE, "attributes": attributes, "prices": [{ "currency": "USD", "rate": "0.02", "unit": "ITEM_PER_HOUR" }] }] }))
            }
            ("GET", ["databases"]) => Some(json!({ "databases": held.iter().map(cluster).collect::<Vec<_>>() })),
            ("POST", ["databases"]) => Some(json!({ "database": cluster(held.insert(body)) })),
            ("GET", ["databases", CLUSTER]) => held.as_ref().map(|ordered| json!({ "database": cluster(ordered) })),
            ("GET", ["databases", CLUSTER, "ca"]) => Some(json!({ "ca": { "certificate": BASE64_STANDARD.encode(authority) } })),
            ("GET", ["databases", CLUSTER, "pools"]) => Some(json!({ "pools": pools.values().collect::<Vec<_>>() })),
            ("GET", ["databases", CLUSTER, "pools", name]) => pools.get(*name).map(|pool| json!({ "pool": pool })),
            ("POST", ["databases", CLUSTER, "pools"]) => {
                let name = body.get("name").and_then(Value::as_str).unwrap_or_default();
                Some(json!({ "pool": pools.entry(name.to_owned()).insert_entry(pooled(name)).get() }))
            }
            ("PUT", ["databases", CLUSTER, "pools", name]) => Some(json!({ "pool": pools.entry((*name).to_owned()).insert_entry(pooled(name)).get() })),
            ("DELETE", ["databases", CLUSTER, "pools", name]) => pools.remove(*name).map(|_| json!({})),
            _ => None,
        };
        match answer {
            None => reply(StatusCode::NOT_FOUND, "{}"),
            Some(Value::String(text)) => reply(StatusCode::OK, text),
            Some(found) => reply(StatusCode::OK, found.to_string()),
        }
    }

    fn is_near(&self) -> bool { false }
}

async fn served_over_tls(own: &Own, (host, reached): (&str, NonZero<u16>), cluster: Option<Value>) -> Result<Digitalocean, Box<dyn Error>> {
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed([host.to_owned()])?;
    let [port, _] = own.ports;
    let mut administrator = own.login(port, "postgres").await?;
    for (file, text) in [("crt", cert.pem()), ("key", signing_key.serialize_pem())] {
        let written = format!("COPY (SELECT unnest(string_to_array($pem${}$pem$, E'\\n'))) TO PROGRAM 'umask 077; cat > /tmp/server.{file}'", text.trim_end());
        sqlx::raw_sql(AssertSqlSafe(written)).execute(&mut administrator).await?;
    }
    for statement in [
        "ALTER SYSTEM SET ssl_cert_file = '/tmp/server.crt'",
        "ALTER SYSTEM SET ssl_key_file = '/tmp/server.key'",
        "ALTER SYSTEM SET ssl = on",
        "SELECT pg_reload_conf()",
        "CREATE ROLE doadmin LOGIN CREATEDB CREATEROLE PASSWORD 'managed-trial'",
        "CREATE DATABASE defaultdb OWNER doadmin",
    ] {
        sqlx::raw_sql(statement).execute(&mut administrator).await?;
    }
    let connection = json!({ "host": host, "port": reached, "user": "doadmin", "password": PASSWORD, "database": "defaultdb", "ssl": true });
    Ok(Digitalocean { connection, authority: cert.pem(), cluster: Mutex::new(cluster), pools: Mutex::default(), admitted: Arc::default() })
}

fn authorities() -> OsString { env::var_os("SSL_CERT_FILE").unwrap_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into()) }

async fn applied(machine: &Machine, trusted: &OsStr) -> Outcome {
    let both = machine.path("authorities.pem");
    fs_err::write(&both, [fs_err::read(trusted)?, fs_err::read(authorities())?].concat())?;
    let mut command = machine.engine(&["apply", "--json", "production"]);
    command
        .envs(env::var_os("HTTPS_PROXY").map(|proxy| ("HTTPS_PROXY", proxy)))
        .env("NO_PROXY", "public.ecr.aws,cloudfront.net,ghcr.io,githubusercontent.com")
        .env("SSL_CERT_FILE", &both)
        .env("DIGITALOCEAN_TOKEN", "token");
    Report::read(&timeout(WITHIN, command.output()).await??)?.whole()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_app_given_a_database_of_its_own_on_a_managed_cluster_leaves_the_one_it_read() -> Outcome {
    let runtime = Runtime::new()?;
    let (own, machine, cloud) = runtime.block_on(async {
        let own = Own::start("host-managed", ServiceEngine::Postgres.image(), &BTreeMap::new()).await?;
        let [port, _] = own.ports;
        let cloud = served_over_tls(&own, ("127.0.0.1", port), Some(json!({ "name": "ledgers", "size": SIZE, "region": "nyc3" }))).await?;
        Ok::<_, Box<dyn Error>>((own, Machine::start("managed").await?, cloud))
    })?;
    let trusted = authorities();
    online(cloud, async move |_| {
        let [port, _] = own.ports;
        for statement in ["SET ROLE doadmin; CREATE ROLE ledger LOGIN", "CREATE DATABASE ledger", "REVOKE CONNECT ON DATABASE ledger FROM PUBLIC"] {
            sqlx::raw_sql(statement).execute(&mut own.login(port, "postgres").await?).await?;
        }
        sqlx::raw_sql("ALTER DATABASE ledger OWNER TO doadmin").execute(&mut own.login(port, "postgres").await?).await?;

        let entering = async |readers: &[&str]| -> Result<Vec<String>, Box<dyn Error>> {
            let apps = ["shop", "desk"].map(|name| app(name, &json!({ "db": { "postgres": {} } }), &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } })));
            let overrides = readers.iter().map(|name| json!({ "app": format!("app:{name}"), "resources": { "db": { "existing": "ledger" } } })).collect::<Vec<_>>();
            let cluster = json!({ "service": "postgres", "id": "instance:rows", "serves": ["app:shop", "app:desk"], "existing": CLUSTER,
                "hosted": { "digitalocean.postgres": { "region": "nyc3", "size": SIZE } } });
            machine.define(&json!(apps), &json!({ "instances": [cluster], "overrides": overrides }))?;
            applied(&machine, &trusted).await?;
            let logins = "SELECT rolname::text FROM pg_roles WHERE rolname IN ('shop_db', 'desk_db') AND has_database_privilege(rolname, 'ledger', 'CONNECT') ORDER BY 1";
            Ok(sqlx::query_scalar(logins).fetch_all(&mut own.login(port, "postgres").await?).await?)
        };
        assert_eq!(entering(&["shop", "desk"]).await?, ["desk_db", "shop_db"], "two apps read one database");
        assert_eq!(entering(&["desk"]).await?, ["desk_db"], "one of them got a database of its own");
        Ok(())
    })
}

#[test]
fn a_database_ordered_at_a_provider_is_filled_once_and_admits_the_engine_while_it_works() -> Outcome {
    let image = json!({ "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } } });
    let serve = json!({ "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } });
    let (runtime, trusted) = (Runtime::new()?, authorities());
    let (own, machine, cloud) = runtime.block_on(async {
        let machine = Machine::start("ordered").await?;
        machine.define(&json!([with(app("web", &json!({}), &json!({ "serve": serve })), &image)]), &json!({}))?;
        machine.converge().await?;
        let own = Own::start("host-ordered", ServiceEngine::Postgres.image(), &BTreeMap::new()).await?;
        let (network, server) = (machine.project.network().name, own.container());
        native(&["network", "connect", &network, &server], "")?;
        let address = native(&["inspect", &server, "--format", &format!("{{{{(index .NetworkSettings.Networks {network:?}).IPAddress}}}}")], "")?;
        let cloud = served_over_tls(&own, (address.trim(), PORT), None).await?;
        Ok::<_, Box<dyn Error>>((own, machine, cloud))
    })?;
    let admitted = Arc::clone(&cloud.admitted);
    online(cloud, async move |_| {
        let statement = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 --command='CREATE TABLE seeded AS SELECT 1 AS filled'"#;
        let processes = json!({ "serve": serve, "fill": { "entry": ["sh", "-c", statement], "run": { "seed": "db" } } });
        let web = with(app("web", &json!({ "db": { "postgres": {} } }), &processes), &image);
        machine.define(&json!([web]), &json!({ "hosted": [{ "digitalocean.postgres": { "region": "nyc3", "size": SIZE, "admits": ["203.0.113.0/24"] } }] }))?;
        for _ in 0..2 {
            applied(&machine, &trusted).await?;
        }
        let [port, _] = own.ports;
        let rows = sqlx::query_scalar::<_, i32>("SELECT filled FROM seeded").fetch_all(&mut own.login(port, "web_db").await?).await?;
        assert_eq!(rows, [1], "the first apply fills the new database, and a second seed would fail on the table that exists");
        let [apps, engine] = ["203.0.113.0/24", "198.51.100.9"].map(|value| json!({ "type": "ip_addr", "value": value }));
        let admitted = admitted.lock().clone();
        assert_eq!((admitted.first(), admitted.last()), (Some(&json!([engine, apps])), Some(&json!([apps]))), "the engine closes behind itself: {admitted:?}");
        Ok(())
    })
}
