use core::error::Error;
use std::collections::BTreeMap;
use std::env;
use std::process::Stdio;
use std::sync::nonpoison::Mutex;
use std::sync::{Arc, OnceLock};

use async_trait::async_trait;
use base64::Engine as _;
use base64::prelude::BASE64_STANDARD;
use http::StatusCode;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, online, reply};
use zirbana_placement::catalog::ServiceEngine;

use super::settings::Own;
use crate::support::{BUSYBOX, ENGINE, Report, home, unique};

// --- [FIXTURES] ------------------------------------------------------------------------

const CLUSTER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

const PASSWORD: &str = "managed-trial";

#[derive(Debug, Default)]
struct Digitalocean {
    connection: Arc<OnceLock<(Value, String)>>,
    pools: Mutex<BTreeMap<String, Value>>,
}

#[async_trait]
impl Cloud for Digitalocean {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let stated = serde_json::from_slice::<Value>(request.body()).unwrap_or_default();
        let (Some((connection, authority)), mut pools) = (self.connection.get(), self.pools.lock()) else { return reply(StatusCode::SERVICE_UNAVAILABLE, "{}") };
        let pooled = |name: &str, stated: &Value| {
            let mut reached = connection.clone();
            reached["database"] = stated["db"].clone();
            json!({ "name": name, "mode": "transaction", "db": stated["db"], "user": stated["user"], "size": stated["size"], "connection": reached })
        };
        let cluster = json!({ "id": CLUSTER, "name": "ledgers", "engine": "pg", "version": "19", "size": "db-s-1vcpu-1gb", "num_nodes": 1, "region": "nyc3", "status": "online", "rules": [], "connection": connection });
        let path = request.uri().path().trim_start_matches("/v2/").split('/').collect::<Vec<_>>();
        let answer = match (request.method().as_str(), path.as_slice()) {
            ("GET", ["account"]) => Some(json!({ "account": { "team": { "uuid": "team" } } })),
            ("GET", ["databases"]) => Some(json!({ "databases": [cluster] })),
            ("GET", ["databases", CLUSTER]) => Some(json!({ "database": cluster })),
            ("GET", ["databases", CLUSTER, "ca"]) => Some(json!({ "ca": { "certificate": BASE64_STANDARD.encode(authority) } })),
            ("GET", ["databases", CLUSTER, "pools"]) => Some(json!({ "pools": pools.values().collect::<Vec<_>>() })),
            ("GET", ["databases", CLUSTER, "pools", name]) => pools.get(*name).map(|pool| json!({ "pool": pool })),
            ("POST", ["databases", CLUSTER, "pools"]) => {
                let name = stated["name"].as_str().unwrap_or_default();
                Some(json!({ "pool": pools.entry(name.to_owned()).insert_entry(pooled(name, &stated)).get() }))
            }
            ("PUT", ["databases", CLUSTER, "pools", name]) => Some(json!({ "pool": pools.entry((*name).to_owned()).insert_entry(pooled(name, &stated)).get() })),
            ("DELETE", ["databases", CLUSTER, "pools", name]) => pools.remove(*name).map(|_| json!({})),
            _ => None,
        };
        answer.map_or_else(|| reply(StatusCode::NOT_FOUND, "{}"), |body| reply(StatusCode::OK, body.to_string()))
    }

    fn is_near(&self) -> bool { false }
}

async fn served_over_tls(own: &Own) -> Result<(Value, String), Box<dyn Error>> {
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed(["127.0.0.1".to_owned()])?;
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
    Ok((json!({ "host": "127.0.0.1", "port": port, "user": "doadmin", "password": PASSWORD, "database": "defaultdb", "ssl": true }), cert.pem()))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_app_given_a_database_of_its_own_on_a_managed_cluster_leaves_the_one_it_read() -> Outcome {
    let cloud = Digitalocean::default();
    let connection = Arc::clone(&cloud.connection);
    online(cloud, async move |_| {
        let own = Own::start("host-managed", ServiceEngine::Postgres.image(), &BTreeMap::new()).await?;
        connection.set(served_over_tls(&own).await?).map_err(|_| "the cluster is stated twice")?;
        let [port, _] = own.ports;
        for statement in ["SET ROLE doadmin; CREATE ROLE ledger LOGIN", "CREATE DATABASE ledger", "REVOKE CONNECT ON DATABASE ledger FROM PUBLIC"] {
            sqlx::raw_sql(statement).execute(&mut own.login(port, "postgres").await?).await?;
        }
        sqlx::raw_sql("ALTER DATABASE ledger OWNER TO doadmin").execute(&mut own.login(port, "postgres").await?).await?;

        let (author, folder, backend) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, home()?, unique("managed"));
        let applied = async |readers: &[&str]| -> Result<Vec<String>, Box<dyn Error>> {
            let apps = ["shop", "desk"].map(|name| json!({ "id": format!("app:{name}"), "source": { "image": { "reference": BUSYBOX } }, "resources": { "db": { "postgres": {} } } }));
            let overrides = readers.iter().map(|name| json!({ "app": format!("app:{name}"), "resources": { "db": { "existing": "ledger" } } })).collect::<Vec<_>>();
            let cluster = json!({ "service": "postgres", "id": "instance:rows", "existing": CLUSTER, "hosted": { "digitalocean.postgres": { "region": "nyc3", "size": "db-s-1vcpu-1gb" } } });
            let production = json!({ "id": "environment:production", "instances": [cluster], "overrides": overrides });
            let definition = json!({ "schema": env!("CARGO_PKG_VERSION"), "backend": backend, "apps": apps, "environments": [production] });
            fs_err::write(author.path().join("backend.ts"), format!("export default {definition};\n"))?;
            let mut command = Command::new(ENGINE);
            command.args(["apply", "--json", "production"]).current_dir(&author).env_clear().envs(["PATH", "HTTPS_PROXY", "SSL_CERT_FILE"].map(|name| (name, env::var_os(name).unwrap_or_default())));
            command.env("HOME", folder.path()).env("DIGITALOCEAN_TOKEN", "token").stdin(Stdio::null()).kill_on_drop(true);
            Report::read(&command.output().await?)?.whole()?;
            let entering = "SELECT rolname::text FROM pg_roles WHERE rolname IN ('shop_db', 'desk_db') AND has_database_privilege(rolname, 'ledger', 'CONNECT') ORDER BY 1";
            Ok(sqlx::query_scalar(entering).fetch_all(&mut own.login(port, "postgres").await?).await?)
        };
        assert_eq!(applied(&["shop", "desk"]).await?, ["desk_db", "shop_db"], "two apps read one database");
        assert_eq!(applied(&["desk"]).await?, ["desk_db"], "one of them got a database of its own");
        Ok(())
    })
}
