use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::env;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use http::StatusCode;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tokio::time::timeout;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, online, reply};
use zirbana_docker_tests::docker as native;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::server::PORT;

use crate::database::settings::Own;
use crate::support::Report;
use crate::support::machine::{Machine, WITHIN, app, with};

// --- [FIXTURES] ------------------------------------------------------------------------

const CLUSTER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

const PASSWORD: &str = "managed-trial";

const SIZE: &str = "db-s-1vcpu-1gb";

const PROVIDER: [&str; 2] = ["HTTPS_PROXY", "SSL_CERT_FILE"];

#[derive(Debug, Default)]
struct Digitalocean {
    reached: Arc<OnceLock<(Value, String)>>,
    cluster: Mutex<Option<Value>>,
    pools: Mutex<BTreeMap<String, Value>>,
}

#[async_trait]
impl Cloud for Digitalocean {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let stated = zirbana::decoding::read::<Value>(request.body()).unwrap_or_default();
        let field = |name: &str| stated.get(name).cloned().unwrap_or_default();
        let (Some((endpoint, authority)), mut pools, mut held) = (self.reached.get(), self.pools.lock(), self.cluster.lock()) else { return reply(StatusCode::SERVICE_UNAVAILABLE, "{}") };
        let connection = |database: &Value| with(endpoint.clone(), &json!({ "user": "doadmin", "password": PASSWORD, "database": database, "ssl": true }));
        let pooled = |name: &str| json!({ "name": name, "mode": "transaction", "db": field("db"), "user": field("user"), "size": field("size"), "connection": connection(&field("db")) });
        let cluster = |ordered: &Value| with(json!({ "id": CLUSTER, "engine": "pg", "version": "19", "num_nodes": 1, "status": "online", "rules": [], "connection": connection(&json!("defaultdb")) }), ordered);
        let path = request.uri().path().trim_start_matches("/v2/").split('/').collect::<Vec<_>>();
        let answer = match (request.method().as_str(), path.as_slice()) {
            ("GET", ["account"]) => Some(json!({ "account": { "team": { "uuid": "team" } } })),
            ("GET", ["databases", "options"]) => {
                let offered = json!({ "regions": ["nyc3"], "versions": ["19"], "layouts": [{ "num_nodes": 1, "sizes": [SIZE] }] });
                Some(json!({ "options": { "pg": offered }, "version_availability": {} }))
            }
            ("GET", ["catalog", ..]) => {
                let attributes = [("vcpu", "1"), ("memory_gb", "1"), ("cpu_type", "Shared")].map(|(name, value)| json!({ "name": name, "value": value }));
                Some(json!({ "skus": [{ "sku": SIZE, "attributes": attributes, "prices": [{ "currency": "USD", "rate": "0.02", "unit": "ITEM_PER_HOUR" }] }] }))
            }
            ("GET", ["databases"]) => Some(json!({ "databases": held.iter().map(cluster).collect::<Vec<_>>() })),
            ("POST", ["databases"]) => Some(json!({ "database": cluster(held.insert(json!({ "name": field("name"), "size": field("size"), "region": field("region"), "tags": field("tags") }))) })),
            ("GET", ["databases", CLUSTER]) => held.as_ref().map(|ordered| json!({ "database": cluster(ordered) })),
            ("GET", ["databases", CLUSTER, "ca"]) => Some(json!({ "ca": { "certificate": BASE64_STANDARD.encode(authority) } })),
            ("GET", ["databases", CLUSTER, "pools"]) => Some(json!({ "pools": pools.values().collect::<Vec<_>>() })),
            ("GET", ["databases", CLUSTER, "pools", name]) => pools.get(*name).map(|pool| json!({ "pool": pool })),
            ("POST", ["databases", CLUSTER, "pools"]) => {
                let named = field("name");
                let name = named.as_str().unwrap_or_default();
                Some(json!({ "pool": pools.entry(name.to_owned()).insert_entry(pooled(name)).get() }))
            }
            ("PUT", ["databases", CLUSTER, "pools", name]) => Some(json!({ "pool": pools.entry((*name).to_owned()).insert_entry(pooled(name)).get() })),
            ("DELETE", ["databases", CLUSTER, "pools", name]) => pools.remove(*name).map(|_| json!({})),
            _ => None,
        };
        answer.map_or_else(|| reply(StatusCode::NOT_FOUND, "{}"), |body| reply(StatusCode::OK, body.to_string()))
    }

    fn is_near(&self) -> bool { false }
}

async fn served_over_tls(own: &Own, (host, reached): (&str, NonZero<u16>)) -> Result<(Value, String), Box<dyn Error>> {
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
    Ok((json!({ "host": host, "port": reached }), cert.pem()))
}

async fn applied(machine: &Machine, inherited: &[&str]) -> Outcome {
    let mut command = machine.engine(&["apply", "--json", "production"]);
    command.envs(inherited.iter().filter_map(|name| Some((name, env::var_os(name)?)))).env("DIGITALOCEAN_TOKEN", "token");
    Report::read(&timeout(WITHIN, command.output()).await??)?.whole()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_app_given_a_database_of_its_own_on_a_managed_cluster_leaves_the_one_it_read() -> Outcome {
    let cloud = Digitalocean { cluster: Mutex::new(Some(json!({ "name": "ledgers", "size": SIZE, "region": "nyc3" }))), ..Digitalocean::default() };
    let reached = Arc::clone(&cloud.reached);
    online(cloud, async move |_| {
        let own = Own::start("host-managed", ServiceEngine::Postgres.image(), &BTreeMap::new()).await?;
        let [port, _] = own.ports;
        reached.set(served_over_tls(&own, ("127.0.0.1", port)).await?).map_err(|_| "the cluster is stated twice")?;
        for statement in ["SET ROLE doadmin; CREATE ROLE ledger LOGIN", "CREATE DATABASE ledger", "REVOKE CONNECT ON DATABASE ledger FROM PUBLIC"] {
            sqlx::raw_sql(statement).execute(&mut own.login(port, "postgres").await?).await?;
        }
        sqlx::raw_sql("ALTER DATABASE ledger OWNER TO doadmin").execute(&mut own.login(port, "postgres").await?).await?;

        let machine = Machine::start("managed").await?;
        let entering = async |readers: &[&str]| -> Result<Vec<String>, Box<dyn Error>> {
            let apps = ["shop", "desk"].map(|name| app(name, &json!({ "db": { "postgres": {} } }), &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } })));
            let overrides = readers.iter().map(|name| json!({ "app": format!("app:{name}"), "resources": { "db": { "existing": "ledger" } } })).collect::<Vec<_>>();
            let cluster = json!({ "service": "postgres", "id": "instance:rows", "serves": ["app:shop", "app:desk"], "existing": CLUSTER, "hosted": { "digitalocean.postgres": { "region": "nyc3", "size": SIZE } } });
            machine.define(&json!(apps), &json!({ "instances": [cluster], "overrides": overrides }))?;
            applied(&machine, &PROVIDER).await?;
            let logins = "SELECT rolname::text FROM pg_roles WHERE rolname IN ('shop_db', 'desk_db') AND has_database_privilege(rolname, 'ledger', 'CONNECT') ORDER BY 1";
            Ok(sqlx::query_scalar(logins).fetch_all(&mut own.login(port, "postgres").await?).await?)
        };
        assert_eq!(entering(&["shop", "desk"]).await?, ["desk_db", "shop_db"], "two apps read one database");
        assert_eq!(entering(&["desk"]).await?, ["desk_db"], "one of them got a database of its own");
        Ok(())
    })
}

#[test]
fn a_database_ordered_at_a_provider_is_filled_once_over_a_verified_connection() -> Outcome {
    let cloud = Digitalocean::default();
    let reached = Arc::clone(&cloud.reached);
    online(cloud, async move |_| {
        let machine = Machine::start("ordered").await?;
        let image = json!({ "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } } });
        let serve = json!({ "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } });
        let bare = with(app("web", &json!({}), &json!({ "serve": serve })), &image);
        machine.define(&json!([bare]), &json!({}))?;
        applied(&machine, &[]).await?;

        let own = Own::start("host-ordered", ServiceEngine::Postgres.image(), &BTreeMap::new()).await?;
        let (network, server) = (machine.project.network().name, own.container());
        native(&["network", "connect", &network, &server], "")?;
        let address = native(&["inspect", &server, "--format", &format!("{{{{(index .NetworkSettings.Networks {network:?}).IPAddress}}}}")], "")?;
        reached.set(served_over_tls(&own, (address.trim(), PORT)).await?).map_err(|_| "the cluster is stated twice")?;

        let statement = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 --command='CREATE TABLE seeded AS SELECT 1 AS filled'"#;
        let processes = json!({ "serve": serve, "fill": { "entry": ["sh", "-c", statement], "run": { "seed": "db" } } });
        let web = with(app("web", &json!({ "db": { "postgres": {} } }), &processes), &image);
        machine.define(&json!([web]), &json!({ "hosted": [{ "digitalocean.postgres": { "region": "nyc3", "size": SIZE } }] }))?;
        for _ in 0..2 {
            applied(&machine, &PROVIDER).await?;
        }
        let [port, _] = own.ports;
        let rows = sqlx::query_scalar::<_, i32>("SELECT filled FROM seeded").fetch_all(&mut own.login(port, "web_db").await?).await?;
        assert_eq!(rows, [1], "the first apply fills the new database, and a second seed would fail on the table that exists");
        Ok(())
    })
}
