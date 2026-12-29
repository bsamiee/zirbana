use core::error::Error;
use core::num::NonZero;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::process::Output;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use async_trait::async_trait;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use http::StatusCode;
use rcgen::{CertifiedKey, generate_simple_self_signed};
use serde_json::{Value, json};
use sqlx::AssertSqlSafe;
use sqlx::postgres::PgConnectOptions;
use tokio::runtime::Runtime;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, online, reply};
use zirbana_docker_tests::docker;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::{OwnServer, image};

use crate::support::machine::{Machine, WITHIN, app, with};
use crate::support::{Report, succeeded};

// --- [FIXTURES] ------------------------------------------------------------------------

const CLUSTER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

const REPLACEMENT: &str = "3423c1b5-ebc4-4917-900d-078b088bd9e0";

const TAKEN: &str = "2026-12-24T03:00:00Z";

const PASSWORD: &str = "managed-trial";

const SIZE: &str = "db-s-1vcpu-1gb";

const POOLED_CONNECTIONS: u64 = 97;

#[derive(Debug)]
struct Digitalocean {
    engine: &'static str,
    refuses_growth: AtomicBool,
    connection: Value,
    authority: String,
    cluster: Mutex<Option<Value>>,
    replacement: Mutex<Option<Value>>,
    pools: Arc<Mutex<BTreeMap<String, BTreeMap<String, Value>>>>,
    admitted: Arc<Mutex<Vec<Value>>>,
}

#[async_trait]
impl Cloud for Digitalocean {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let body = str::from_utf8(request.body()).ok().and_then(|text| text.parse::<Value>().ok()).unwrap_or_default();
        let (Self { connection, authority, .. }, mut held, mut restored, mut pools) = (self, self.cluster.lock(), self.replacement.lock(), self.pools.lock());
        let pooled = |name: &str| {
            let reached = with(connection.clone(), &json!({ "database": body.get("db") }));
            with(body.clone(), &json!({ "name": name, "connection": reached }))
        };
        let cluster = |id, ordered: &Value| {
            with(with(json!({ "rules": [] }), ordered), &json!({ "id": id, "engine": self.engine, "version": "19", "num_nodes": 1, "status": "online", "connection": connection }))
        };
        let path = request.uri().path().trim_start_matches("/v2/").split('/').collect::<Vec<_>>();
        let pools = pools.entry(path.get(1).copied().unwrap_or_default().to_owned()).or_default();
        let size = |pool: &Value| pool.get("size").and_then(Value::as_u64).unwrap_or_default();
        let resized = path.get(3).copied().or_else(|| body.get("name").and_then(Value::as_str));
        let beside = pools.iter().filter(|(name, _)| resized != Some(name.as_str())).map(|(_, pool)| size(pool)).sum::<u64>();
        let answer = match (request.method().as_str(), path.as_slice()) {
            ("GET", ["", ""]) => Some("198.51.100.9\n".into()),
            ("PUT", ["databases", id @ (CLUSTER | REPLACEMENT), "firewall"]) => (if *id == CLUSTER { held.as_mut() } else { restored.as_mut() }).map(|ordered| {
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
            ("GET", ["databases"]) => {
                let databases = held.iter().map(|ordered| cluster(CLUSTER, ordered)).chain(restored.iter().map(|ordered| cluster(REPLACEMENT, ordered))).collect::<Vec<_>>();
                Some(json!({ "databases": databases }))
            }
            ("POST", ["databases"]) if let Some(point) = body.get("backup_restore") => (restored.is_none()
                && held.as_ref().is_some_and(|server| point == &json!({ "database_name": server.get("name"), "backup_created_at": TAKEN })))
            .then(|| json!({ "database": cluster(REPLACEMENT, restored.insert(body)) })),
            ("POST", ["databases"]) => Some(json!({ "database": cluster(CLUSTER, held.insert(body)) })),
            ("GET", ["databases", CLUSTER]) => held.as_ref().map(|ordered| json!({ "database": cluster(CLUSTER, ordered) })),
            ("GET", ["databases", REPLACEMENT]) => restored.as_ref().map(|ordered| json!({ "database": cluster(REPLACEMENT, ordered) })),
            ("GET", ["databases", CLUSTER | REPLACEMENT, "ca"]) => Some(json!({ "ca": { "certificate": BASE64_STANDARD.encode(authority) } })),
            ("GET", ["databases", CLUSTER, "backups"]) => Some(json!({ "backups": [{ "created_at": TAKEN, "size_gigabytes": 1.5 }] })),
            ("GET", ["databases", CLUSTER | REPLACEMENT, "pools"]) => Some(json!({ "pools": pools.values().collect::<Vec<_>>() })),
            ("GET", ["databases", CLUSTER | REPLACEMENT, "pools", name]) => pools.get(*name).map(|pool| json!({ "pool": pool })),
            ("POST" | "PUT", ["databases", CLUSTER | REPLACEMENT, "pools", ..]) if beside + size(&body) > POOLED_CONNECTIONS => {
                return reply(StatusCode::UNPROCESSABLE_ENTITY, json!({ "id": "unprocessable_entity", "message": "the pools of a cluster share its connections" }).to_string());
            }
            ("POST", ["databases", CLUSTER | REPLACEMENT, "pools"]) => {
                let name = body.get("name").and_then(Value::as_str).unwrap_or_default();
                Some(json!({ "pool": pools.entry(name.to_owned()).insert_entry(pooled(name)).get() }))
            }
            ("PUT", ["databases", CLUSTER | REPLACEMENT, "pools", name]) if pools.get(*name).is_some_and(|held| size(held) < size(&body)) && self.refuses_growth.swap(false, Ordering::Relaxed) => {
                return reply(StatusCode::FORBIDDEN, "{}");
            }
            ("PUT", ["databases", CLUSTER | REPLACEMENT, "pools", name]) => Some(json!({ "pool": pools.entry((*name).to_owned()).insert_entry(pooled(name)).get() })),
            ("DELETE", ["databases", CLUSTER | REPLACEMENT, "pools", name]) => pools.remove(*name).map(|_| json!({})),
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

async fn served_over_tls(own: &OwnServer, (host, reached): (&str, NonZero<u16>), cluster: Option<Value>) -> Result<Digitalocean, Box<dyn Error>> {
    let CertifiedKey { cert, signing_key } = generate_simple_self_signed([CLUSTER.to_owned()])?;
    let [port, _] = own.ports;
    let mut administrator = own.login(port, "postgres", "postgres").await?;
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
    Ok(Digitalocean {
        engine: "pg",
        refuses_growth: AtomicBool::new(false),
        connection,
        authority: cert.pem(),
        cluster: Mutex::new(cluster),
        replacement: Mutex::default(),
        pools: Arc::default(),
        admitted: Arc::default(),
    })
}

fn authorities() -> OsString { env::var_os("SSL_CERT_FILE").unwrap_or_else(|| "/etc/ssl/certs/ca-certificates.crt".into()) }

async fn execute(machine: &Machine, trusted: &OsStr, arguments: &[&str]) -> Result<Output, Box<dyn Error>> {
    let both = machine.path("authorities.pem");
    fs_err::write(&both, [fs_err::read(trusted)?, fs_err::read(authorities())?].concat())?;
    let mut command = machine.engine(arguments);
    command
        .envs(env::var_os("HTTPS_PROXY").map(|proxy| ("HTTPS_PROXY", proxy)))
        .env("NO_PROXY", "public.ecr.aws,cloudfront.net,ghcr.io,githubusercontent.com")
        .env("SSL_CERT_FILE", &both)
        .env("DIGITALOCEAN_TOKEN", "token");
    Ok(timeout(WITHIN, command.output()).await??)
}

async fn applied(machine: &Machine, trusted: &OsStr) -> Outcome { Report::read(&execute(machine, trusted, &["apply", "--json", "production"]).await?)?.whole() }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_administrator_session_switches_the_hosted_server_once_across_a_saved_restore_replay() -> Outcome {
    let (runtime, trusted) = (Runtime::new()?, authorities());
    let (machine, _own, cloud) = runtime.block_on(async {
        let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
        let cloud = served_over_tls(&own, ("127.0.0.1", own.ports[0]), None).await?;
        Ok::<_, Box<dyn Error>>((Machine::start("managed-restore").await?, own, cloud))
    })?;
    online(cloud, async move |internet| {
        let web = app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } }));
        let provider = json!({ "digitalocean.postgres": { "region": "nyc3", "size": SIZE, "admits": ["203.0.113.0/24", "runner"] } });
        let cluster = json!({ "service": "postgres", "id": "instance:rows", "serves": ["app:web"], "hosted": provider });
        machine.define(&json!([web]), &json!({ "instances": [cluster] }))?;
        applied(&machine, &trusted).await?;
        let address = "instance:rows/runtime".parse::<Address>()?;
        let order = "instance:rows/backup".parse::<Address>()?;
        assert_eq!(machine.state().await?.held(&address)?.map(|held| held.identity.id).as_deref(), Some(CLUSTER));
        internet.written();
        succeeded(execute(&machine, &trusted, &["backup", "restore", "production", "rows", TAKEN, "--out", "restore.json"]).await?)?;
        assert_eq!(internet.written(), 0, "the restore preview leaves its supplier untouched");
        let restore = ["apply", "--plan", "restore.json"];
        let first = succeeded(execute(&machine, &trusted, &restore).await?)?;
        let ordered = internet.written();
        let again = succeeded(execute(&machine, &trusted, &restore).await?)?;
        assert_eq!((ordered > 0, internet.written()), (true, 0), "the replacement is ordered once: {first:?}, then {again:?}");
        let state = machine.state().await?;
        let current = state.held(&address)?.map(|held| held.identity.id);
        let replacement = state.held(&order)?.map(|held| held.identity.id);
        let former = state.record(&order).and_then(|record| record.outputs()).and_then(|outputs| outputs.values.get("former")).and_then(|former| former.pointer("/identity/id"));
        assert_eq!(
            (current.as_deref(), replacement.as_deref(), former),
            (Some(REPLACEMENT), Some(REPLACEMENT), Some(&json!(CLUSTER))),
            "the reachable replacement serves the instance: {first:?}, then {again:?}"
        );
        Ok(())
    })
}

#[test]
fn a_cluster_with_a_certificate_no_public_authority_issued_gets_no_login() -> Outcome {
    let (runtime, trusted) = (Runtime::new()?, authorities());
    let (machine, _own, cloud) = runtime.block_on(async {
        let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
        let cloud = served_over_tls(&own, ("127.0.0.1", own.ports[0]), None).await?;
        Ok::<_, Box<dyn Error>>((Machine::start("managed-roots").await?, own, cloud))
    })?;
    online(Digitalocean { engine: "advanced_pg", ..cloud }, async move |_| {
        let web = app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } }));
        let provider = json!({ "digitalocean.postgres": { "region": "nyc3", "size": SIZE, "admits": ["203.0.113.0/24"] } });
        machine.define(&json!([web]), &json!({ "instances": [{ "service": "postgres", "id": "instance:rows", "serves": ["app:web"], "hosted": provider }] }))?;
        let refused = execute(&machine, &trusted, &["apply", "--json", "production"]).await?;
        let printed = [refused.stdout.as_slice(), &refused.stderr].map(String::from_utf8_lossy).concat();
        assert!(!refused.status.success() && printed.contains("invalid peer certificate"), "{refused:?}");
        Ok(())
    })
}

#[test]
fn a_rotated_login_ends_with_the_whole_pool_of_the_former_one() -> Outcome {
    let (runtime, trusted) = (Runtime::new()?, authorities());
    let (machine, _own, cloud) = runtime.block_on(async {
        let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
        let cloud = served_over_tls(&own, ("127.0.0.1", own.ports[0]), None).await?;
        Ok::<_, Box<dyn Error>>((Machine::start("managed-pool").await?, own, cloud))
    })?;
    let pools = Arc::clone(&cloud.pools);
    online(Digitalocean { refuses_growth: AtomicBool::new(true), ..cloud }, async move |_| {
        let web = app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } }));
        let provider = json!({ "digitalocean.postgres": { "region": "nyc3", "size": SIZE, "admits": ["203.0.113.0/24"] } });
        machine.define(&json!([web]), &json!({ "instances": [{ "service": "postgres", "id": "instance:rows", "serves": ["app:web"], "hosted": provider }] }))?;
        applied(&machine, &trusted).await?;
        let serving = || {
            let held = pools.lock();
            let pools = held.get(CLUSTER).into_iter().flat_map(BTreeMap::values);
            pools.map(|pool| ["user", "size"].map(|field| pool.get(field).cloned().unwrap_or_default())).collect::<Vec<_>>()
        };
        let before = serving();
        let interrupted = execute(&machine, &trusted, &["rotate", "production", "app:web/database:db", "--apply"]).await?;
        succeeded(execute(&machine, &trusted, &["rotate", "production", "--apply"]).await?)?;
        let address = docker(&["exec", &machine.project.container_name("app.web.serve.1"), "printenv", "ZIRBANA_DB_POOL_URL"], "")?;
        let user = address.trim().parse::<PgConnectOptions>()?.get_username().to_owned();
        let expected = before.iter().map(|[_, size]| [json!(user), size.clone()]).collect::<Vec<_>>();
        assert_eq!((interrupted.status.success(), before.len(), serving()), (false, 1, expected), "the login that the app now has takes over the size of the one before: {interrupted:?}");
        assert!(before.iter().all(|[former, _]| *former != json!(user)), "another login than {before:?}");
        Ok(())
    })
}

#[test]
fn apps_that_join_or_leave_a_managed_server_divide_its_pooled_connections() -> Outcome {
    let (runtime, trusted) = (Runtime::new()?, authorities());
    let (machine, _own, cloud) = runtime.block_on(async {
        let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
        let cloud = served_over_tls(&own, ("127.0.0.1", own.ports[0]), None).await?;
        Ok::<_, Box<dyn Error>>((Machine::start("managed-apps").await?, own, cloud))
    })?;
    let pools = Arc::clone(&cloud.pools);
    online(cloud, async move |_| {
        let declare = |names: &[&str]| {
            let process = json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } });
            let apps = names.iter().map(|name| app(name, &json!({ "db": { "postgres": {} } }), &process)).collect::<Vec<_>>();
            let serves = names.iter().map(|name| format!("app:{name}")).collect::<Vec<_>>();
            let provider = json!({ "digitalocean.postgres": { "region": "nyc3", "size": SIZE, "admits": ["203.0.113.0/24"] } });
            machine.define(&json!(apps), &json!({ "instances": [{ "service": "postgres", "id": "instance:rows", "serves": serves, "hosted": provider }] }))
        };
        let sizes = || {
            let held = pools.lock();
            let pools = held.get(CLUSTER).into_iter().flat_map(BTreeMap::values);
            pools.map(|pool| pool.get("size").and_then(Value::as_u64).unwrap_or_default()).collect::<Vec<_>>()
        };
        declare(&["web"])?;
        applied(&machine, &trusted).await?;
        let alone = sizes();
        declare(&["web", "shop"])?;
        let joining = execute(&machine, &trusted, &["apply", "--json", "production", "app:shop"]).await?;
        assert_eq!((joining.status.success(), sizes()), (false, alone.clone()), "the pool of web stays as it is: {joining:?}");
        applied(&machine, &trusted).await?;
        let shared = sizes();
        assert_eq!(shared.len(), 2, "each app has a pool of its own");
        declare(&["web"])?;
        applied(&machine, &trusted).await?;
        let left = sizes();
        assert!(left.len() == 1 && left.iter().sum::<u64>() > shared.iter().copied().max().unwrap_or_default(), "web gets the connections of shop: {alone:?}, {shared:?}, {left:?}");
        Ok(())
    })
}

#[test]
fn an_app_given_a_database_of_its_own_on_a_managed_cluster_leaves_the_one_it_read() -> Outcome {
    let runtime = Runtime::new()?;
    let (own, machine, cloud) = runtime.block_on(async {
        let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
        let [port, _] = own.ports;
        let cloud = served_over_tls(&own, ("127.0.0.1", port), Some(json!({ "name": "ledgers", "size": SIZE, "region": "nyc3" }))).await?;
        Ok::<_, Box<dyn Error>>((own, Machine::start("managed").await?, cloud))
    })?;
    let trusted = authorities();
    online(cloud, async move |_| {
        let [port, _] = own.ports;
        for statement in ["SET ROLE doadmin; CREATE ROLE ledger LOGIN", "CREATE DATABASE ledger", "REVOKE CONNECT ON DATABASE ledger FROM PUBLIC"] {
            sqlx::raw_sql(statement).execute(&mut own.login(port, "postgres", "postgres").await?).await?;
        }
        sqlx::raw_sql("ALTER DATABASE ledger OWNER TO doadmin").execute(&mut own.login(port, "postgres", "postgres").await?).await?;

        let entering = async |readers: &[&str]| -> Result<Vec<String>, Box<dyn Error>> {
            let apps = ["shop", "desk"].map(|name| app(name, &json!({ "db": { "postgres": {} } }), &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } })));
            let overrides = readers.iter().map(|name| json!({ "app": format!("app:{name}"), "resources": { "db": { "existing": "ledger" } } })).collect::<Vec<_>>();
            let cluster = json!({ "service": "postgres", "id": "instance:rows", "serves": ["app:shop", "app:desk"], "existing": CLUSTER,
                "hosted": { "digitalocean.postgres": { "region": "nyc3", "size": SIZE } } });
            let trust = json!({ "output": { "from": "app:shop/database:db", "field": "authority" } });
            let audit = json!({ "id": "daemon:audit", "command": ["sleep", "infinity"], "user": "nobody", "env": { "TRUST": trust } });
            let daemons = readers.contains(&"shop").then_some(audit).into_iter().collect::<Vec<_>>();
            machine.define(&json!(apps), &json!({ "instances": [cluster], "overrides": overrides, "daemons": daemons }))?;
            applied(&machine, &trusted).await?;
            let logins = "SELECT rolname::text FROM pg_roles WHERE rolname IN ('shop_db', 'desk_db') AND has_database_privilege(rolname, 'ledger', 'CONNECT') ORDER BY 1";
            Ok(sqlx::query_scalar(logins).fetch_all(&mut own.login(port, "postgres", "postgres").await?).await?)
        };
        let authority = format!("/etc/ssl/{}.rows.pem", machine.project);
        assert_eq!(entering(&["shop", "desk"]).await?, ["desk_db", "shop_db"], "two apps read one database");
        assert_eq!(machine.exec(&["stat", "-c", "%U %a", &authority])?.trim(), "root 644", "a daemon trusts the server by a file of its own");
        assert_eq!(entering(&["desk"]).await?, ["desk_db"], "one of them got a database of its own");
        machine.exec(&["test", "!", "-e", &authority])?;
        Ok(())
    })
}

#[test]
fn a_database_ordered_at_a_provider_is_filled_once_admits_the_engine_while_it_works_and_is_measured_at_its_address() -> Outcome {
    let source = json!({ "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } } });
    let serve = json!({ "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } });
    let (runtime, trusted) = (Runtime::new()?, authorities());
    let (own, machine, cloud) = runtime.block_on(async {
        let machine = Machine::start("ordered").await?;
        machine.define(&json!([with(app("web", &json!({}), &json!({ "serve": serve })), &source)]), &json!({}))?;
        machine.converge().await?;
        let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
        let (network, server) = (machine.project.network().name, own.container());
        docker(&["network", "connect", &network, &server], "")?;
        let address = docker(&["inspect", &server, "--format", &format!("{{{{(index .NetworkSettings.Networks {network:?}).IPAddress}}}}")], "")?;
        let cloud = served_over_tls(&own, (address.trim(), PORT), None).await?;
        Ok::<_, Box<dyn Error>>((own, machine, cloud))
    })?;
    let admitted = Arc::clone(&cloud.admitted);
    online(cloud, async move |_| {
        let statement = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 --command='CREATE TABLE seeded AS SELECT 1 AS filled'"#;
        let processes = json!({ "serve": serve, "fill": { "entry": ["sh", "-c", statement], "run": { "seed": "db" } } });
        let web = with(app("web", &json!({ "db": { "postgres": {} } }), &processes), &source);
        let rule = |value: &str| json!({ "type": "ip_addr", "value": value });
        let [apps, narrowed] = ["203.0.113.0/24", "203.0.113.0/25"];
        for range in [apps, narrowed] {
            machine.define(&json!([web]), &json!({ "hosted": [{ "digitalocean.postgres": { "region": "nyc3", "size": SIZE, "admits": [range] } }] }))?;
            applied(&machine, &trusted).await?;
            assert_eq!(admitted.lock().last(), Some(&json!([rule(range)])), "only the declared range remains after each apply");
        }
        let [port, _] = own.ports;
        let rows = sqlx::query_scalar::<_, i32>("SELECT filled FROM seeded").fetch_all(&mut own.login(port, "postgres", "web_db").await?).await?;
        assert_eq!(rows, [1], "the first apply fills the new database, and a second seed would fail on the table that exists");
        assert_eq!(admitted.lock().first(), Some(&json!([rule("198.51.100.9"), rule(apps)])), "the operator joins the declared range during setup");
        let measured = execute(&machine, &trusted, &["metrics", "--json", "production"]).await?;
        let sample: Value = zirbana::decoding::read(&measured.stdout).map_err(|error| format!("{error}: {measured:?}"))?;
        let readings = sample.pointer("/machines/web/readings").and_then(Value::as_array).into_iter().flatten().filter(|reading| reading.get("source") == Some(&json!("hosted-postgres")));
        let outcomes = readings.map(|reading| (reading.get("instance").and_then(Value::as_str), reading.get("failure"))).collect::<Vec<_>>();
        assert_eq!(outcomes, [(Some("web_db"), None)], "its certificate names the server and not its address, as at Cloud SQL");
        Ok(())
    })
}
