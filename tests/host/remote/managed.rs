use core::error::Error;
use core::mem;
use core::net::Ipv4Addr;
use core::sync::atomic::{AtomicBool, Ordering};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::process::Output;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;
use std::{env, io};

use async_trait::async_trait;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use futures::{StreamExt, TryStreamExt, stream};
use http::StatusCode;
use itertools::Itertools;
use jiff::Timestamp;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::runtime::Runtime;
use tokio::task::spawn_blocking;
use tokio::time::timeout;
use url::Url;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Outcome, Reply, Request, online, reply};
use zirbana_backup::Archive;
use zirbana_deployment::Failure;
use zirbana_deployment::state::work;
use zirbana_deployment::state::work::servers::AdmittedMachine;
use zirbana_docker_tests::{Endpoint, Network, docker, engine_socket, machine_image};
use zirbana_object_storage::REGION;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::{OwnServer, image};
use zirbana_provisioning::record::Record;
use zirbana_state::{Scope, StateFailure};
use zirbana_state_tests::holder;

use super::grants::{Consumer, DATABASE, ROWS};
use crate::support::checkout::with;
use crate::support::deployment::{Deployment, Plan, REGISTRIES, app, authorities, eventually};
use crate::support::machines::{Machine, creates_a_component};
use crate::support::names::text;
use crate::support::stores::{Archives, archive_store, archive_store_on};
use crate::support::{Report, WITHIN, succeeded, variant};

// --- [VALUES] --------------------------------------------------------------------------

const CLUSTER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";

const REPLACEMENT: &str = "3423c1b5-ebc4-4917-900d-078b088bd9e0";

const TAKEN: &str = "2026-12-24T03:00:00Z";

const PASSWORD: &str = "managed-trial";

const SIZE: &str = "db-s-1vcpu-1gb";

const RANGE: &str = "203.0.113.0/24";

const DIRECT: &str = "ZIRBANA_DB_URL";

const POOLED: &str = "ZIRBANA_DB_POOL_URL";

const POOLED_CONNECTIONS: u64 = 97;

const POOLER_PORT: u16 = 25_061;

const SERVE: &str = r#"umask 077
cat >/tmp/server.pem
printf '%s\n' "$1" >/tmp/logins.txt
: >/tmp/pools.ini
echo 'local pgbouncer postgres trust' >/tmp/pools.conf
cat >/tmp/pgbouncer.ini <<'SETTINGS'
[databases]
%include /tmp/pools.ini
[pgbouncer]
listen_addr = *
listen_port = 25061
unix_socket_dir = /tmp
pidfile = /tmp/pgbouncer.pid
logfile = /tmp/pgbouncer.log
admin_users = postgres
auth_type = hba
auth_hba_file = /tmp/pools.conf
auth_file = /tmp/logins.txt
auth_user = postgres
pool_mode = transaction
ignore_startup_parameters = extra_float_digits
client_tls_sslmode = require
client_tls_ca_file = /tmp/server.pem
client_tls_cert_file = /tmp/server.pem
client_tls_key_file = /tmp/server.pem
SETTINGS
psql --username=postgres --dbname=postgres -Xq --set=ON_ERROR_STOP=1 <<'SQL'
ALTER SYSTEM SET ssl_cert_file = '/tmp/server.pem';
ALTER SYSTEM SET ssl_key_file = '/tmp/server.pem';
ALTER SYSTEM SET ssl = on;
SELECT pg_reload_conf();
SQL
exec pgbouncer --daemon /tmp/pgbouncer.ini"#;

const POOL: &str = r#"printf %s "$1" >/tmp/pools.ini
printf 'local pgbouncer postgres trust\n%s' "$2" >/tmp/pools.conf
exec psql --host=/tmp --port=25061 --username=postgres --dbname=pgbouncer -Xq --command=RELOAD"#;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [HOSTS]

#[derive(Debug, Clone)]
struct Host {
    container: String,
    address: Ipv4Addr,
    authority: String,
    translated: BTreeMap<String, String>,
}

#[derive(Debug)]
enum Change {
    Firewall(Option<Vec<Value>>),
    Pools(Vec<Value>),
}

impl Host {
    fn prepare(own: &OwnServer, address: Ipv4Addr) -> Result<Self, Box<dyn Error>> {
        let (authority, key) = (authority()?, KeyPair::generate()?);
        let certificate = CertificateParams::new([address.to_string()])?.signed_by(&key, &authority)?;
        let host = Self { container: own.container(), address, authority: authority.pem(), translated: BTreeMap::new() };
        let administrator = format!(r#""postgres" "{}""#, own.password.expose_secret().replace('"', "\"\""));
        docker(&["exec", "--interactive", "--user=postgres", &host.container, "sh", "-ec", SERVE, "sh", &administrator], &[key.serialize_pem(), certificate.pem()].concat())?;
        host.apply(&Change::Firewall(None))?;
        Ok(host)
    }

    fn connection(&self, port: u16, database: &str) -> Value { json!({ "host": self.address, "port": port, "user": "doadmin", "password": PASSWORD, "database": database, "ssl": true }) }

    fn apply(&self, change: &Change) -> io::Result<()> {
        match change {
            Change::Firewall(rules) => {
                let seen = |address: &str| self.translated.get(address).map_or(address, String::as_str).to_owned();
                let admitted = match rules.as_deref() {
                    Some([]) => "accept;".to_owned(),
                    rules => rules.into_iter().flatten().filter(|rule| text(rule, "type") == "ip_addr").map(|rule| format!("ip saddr {} accept;", seen(text(rule, "value")))).join(" "),
                };
                let table = format!(
                    "add table inet supplier
                    delete table inet supplier
                    table inet supplier {{
                        chain admitted {{ {admitted} drop; }}
                        chain incoming {{ type filter hook input priority 0; ip daddr {} tcp dport {{ {PORT}, {POOLER_PORT} }} ct state new jump admitted; }}
                    }}",
                    self.address
                );
                let (network, machine) = (format!("--network=container:{}", self.container), machine_image()?);
                docker(&["run", "--rm", "--interactive", "--cap-add=NET_ADMIN", &network, "--entrypoint=nft", &machine, "--file", "-"], &table).map(drop)
            }
            Change::Pools(pools) => {
                let database = |pool: &Value| {
                    let size = pool.get("size").and_then(Value::as_u64).unwrap_or_default();
                    format!("{} = host=127.0.0.1 port={PORT} dbname={} pool_size={size}\n", text(pool, "name"), text(pool, "db"))
                };
                let login = |pool: &Value| format!("hostssl \"{}\" \"{}\" all scram-sha-256\n", text(pool, "name"), text(pool, "user"));
                let (databases, logins) = (pools.iter().map(database).join(""), pools.iter().map(login).join(""));
                docker(&["exec", "--user=postgres", &self.container, "sh", "-ec", POOL, "sh", &databases, &logins], "").map(drop)
            }
        }
    }
}

// --- [SUPPLIER]

#[derive(Debug, Default)]
struct Cluster {
    ordered: Value,
    is_online: bool,
    pools: BTreeMap<String, Value>,
}

impl Cluster {
    fn firewall(&self) -> Change { Change::Firewall(Some(self.ordered.get("rules").and_then(Value::as_array).cloned().unwrap_or_default())) }
}

#[derive(Debug, Clone)]
struct Digitalocean {
    operator: Ipv4Addr,
    hosts: Arc<Mutex<BTreeMap<&'static str, Host>>>,
    clusters: Arc<Mutex<BTreeMap<String, Cluster>>>,
    admitted: Arc<Mutex<Vec<Value>>>,
    refuses_growth: Arc<AtomicBool>,
    refuses_deletion: Arc<AtomicBool>,
    changing: Arc<tokio::sync::Mutex<()>>,
}

#[async_trait]
impl Cloud for Digitalocean {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let _turn = self.changing.lock().await;
        let (answer, change) = self.respond(&request);
        let Some((host, change)) = change else { return answer };
        let changed = spawn_blocking(move || host.apply(&change)).await.map_err(io::Error::other).flatten();
        changed.map_or_else(|error| failed(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()).0, |()| answer)
    }

    fn is_near(&self) -> bool { false }
}

impl Digitalocean {
    fn in_front_of(own: &OwnServer, address: Ipv4Addr, operator: Ipv4Addr, existing: Option<Value>) -> Result<Self, Box<dyn Error>> {
        let host = Host::prepare(own, address)?;
        administer(own, "postgres", "CREATE ROLE doadmin LOGIN CREATEDB CREATEROLE PASSWORD 'managed-trial'; CREATE DATABASE defaultdb OWNER doadmin;")?;
        let existing = existing.map(|ordered| Cluster { ordered, is_online: true, ..Cluster::default() });
        existing.iter().try_for_each(|cluster| host.apply(&cluster.firewall()))?;
        Ok(Self {
            operator,
            hosts: Arc::new(Mutex::new(BTreeMap::from([(CLUSTER, host)]))),
            clusters: Arc::new(Mutex::new(existing.map(|cluster| (CLUSTER.to_owned(), cluster)).into_iter().collect())),
            admitted: Arc::default(),
            refuses_growth: Arc::default(),
            refuses_deletion: Arc::default(),
            changing: Arc::default(),
        })
    }

    // --- [ANSWERS]

    fn respond(&self, request: &Request<Bytes>) -> (Reply, Option<(Host, Change)>) {
        let body = read::<Value>(request.body()).unwrap_or_default();
        let path = request.uri().path().trim_start_matches("/v2/").split('/').collect::<Vec<_>>();
        let (hosts, mut clusters) = (self.hosts.lock(), self.clusters.lock());
        let shown = |id: &str, Cluster { ordered, is_online, .. }: &Cluster| {
            let connection = hosts.get(id).map(|host| host.connection(PORT.get(), "defaultdb"));
            let state = json!({ "id": id, "engine": "pg", "version": "19", "num_nodes": 1, "status": if *is_online { "online" } else { "creating" }, "connection": connection });
            with(with(json!({ "rules": [] }), ordered), &state)
        };
        match (request.method().as_str(), path.as_slice()) {
            ("GET", ["", ""]) => (reply(StatusCode::OK, format!("{}\n", self.operator)), None),
            ("GET", ["account"]) => done(&json!({ "account": { "status": "active", "team": { "uuid": "team" } } })),
            ("GET", ["catalog", ..]) => {
                let attributes = [("vcpu", "1"), ("memory_gb", "1"), ("cpu_type", "Shared")].map(|(name, value)| json!({ "name": name, "value": value }));
                done(&json!({ "skus": [{ "sku": SIZE, "attributes": attributes, "prices": [{ "currency": "USD", "rate": "0.02", "unit": "ITEM_PER_HOUR" }] }] }))
            }
            ("GET", ["databases", "options"]) => {
                let offered = json!({ "regions": ["nyc3"], "versions": ["18", "19"], "layouts": [{ "num_nodes": 1, "sizes": [SIZE] }] });
                done(&json!({ "options": { "pg": offered }, "version_availability": { "pg": [] } }))
            }
            ("GET", ["databases"]) => done(&json!({ "databases": clusters.iter().map(|(id, cluster)| shown(id, cluster)).collect::<Vec<_>>() })),
            ("POST", ["databases"]) => {
                let copied = body.get("backup_restore").filter(|point| !point.is_null());
                let id = copied.map_or(CLUSTER, |_| REPLACEMENT);
                let points =
                    clusters.get(CLUSTER).and_then(|server| server.ordered.get("name")).map(|name| [json!({ "database_name": name }), json!({ "database_name": name, "backup_created_at": TAKEN })]);
                let is_kept = copied.is_none_or(|point| points.is_some_and(|points| points.contains(point)));
                match clusters.entry(id.to_owned()) {
                    Entry::Vacant(ordering) if is_kept => {
                        let ordered = with(body, &json!({ "created_at": Timestamp::now() }));
                        let cluster = ordering.insert(Cluster { ordered, ..Cluster::default() });
                        done(&json!({ "database": shown(id, cluster) }))
                    }
                    Entry::Vacant(_) | Entry::Occupied(_) => failed(StatusCode::NOT_FOUND, "no backup to order from, or the server exists"),
                }
            }
            ("GET", ["databases", id]) if let Some((cluster, host)) = clusters.get_mut(*id).zip(hosts.get(*id)) => {
                let (answer, _) = done(&json!({ "database": shown(id, cluster) }));
                let has_started = !mem::replace(&mut cluster.is_online, true);
                (answer, has_started.then(|| (host.clone(), cluster.firewall())))
            }
            ("DELETE", ["tags", _]) => (reply(StatusCode::NO_CONTENT, ""), None),
            ("DELETE", ["databases", _]) if self.refuses_deletion.swap(false, Ordering::Relaxed) => failed(StatusCode::FORBIDDEN, "you do not have access for the attempted action"),
            ("DELETE", ["databases", id]) if clusters.remove(*id).is_some() => (reply(StatusCode::NO_CONTENT, ""), None),
            ("POST", ["databases", _, "users", user, "reset_auth"]) => done(&json!({ "user": { "name": user } })),
            ("GET", ["databases", id, "ca"]) if let Some(host) = hosts.get(*id) => done(&json!({ "ca": { "certificate": BASE64_STANDARD.encode(&host.authority) } })),
            ("GET", ["databases", CLUSTER, "backups"]) => done(&json!({ "backups": [{ "created_at": TAKEN, "size_gigabytes": 1.5 }] })),
            ("PUT", ["databases", id, "firewall"]) if let Some((cluster, host)) = clusters.get_mut(*id).zip(hosts.get(*id)) => {
                self.admitted.lock().extend(body.get("rules").cloned());
                cluster.ordered = with(mem::take(&mut cluster.ordered), &body);
                (reply(StatusCode::OK, "{}"), cluster.is_online.then(|| (host.clone(), cluster.firewall())))
            }
            (method, ["databases", id, "pools", name @ ..]) if let Some((cluster, host)) = clusters.get_mut(*id).zip(hosts.get(*id)) =>
                self.answer_pool(method, name.first().copied(), &body, &mut cluster.pools, host),
            _ => failed(StatusCode::NOT_FOUND, "not found"),
        }
    }

    fn answer_pool(&self, method: &str, name: Option<&str>, body: &Value, pools: &mut BTreeMap<String, Value>, host: &Host) -> (Reply, Option<(Host, Change)>) {
        let size = |pool: &Value| pool.get("size").and_then(Value::as_u64).unwrap_or_default();
        let named = name.unwrap_or_else(|| text(body, "name"));
        let beside = pools.iter().filter(|(other, _)| *other != named).map(|(_, pool)| size(pool)).sum::<u64>();
        let is_growing = pools.get(named).is_some_and(|held| size(held) < size(body));
        let answer = match (method, name) {
            ("GET", None) => return done(&json!({ "pools": pools.values().collect::<Vec<_>>() })),
            ("GET", Some(name)) => return pools.get(name).map_or_else(|| failed(StatusCode::NOT_FOUND, "no such pool"), |pool| done(&json!({ "pool": pool }))),
            ("DELETE", Some(name)) => match pools.remove(name) {
                Some(_) => json!({}),
                None => return failed(StatusCode::NOT_FOUND, "no such pool"),
            },
            _ if beside + size(body) > POOLED_CONNECTIONS => return failed(StatusCode::UNPROCESSABLE_ENTITY, "the pools of a cluster share its connections"),
            ("PUT", _) if is_growing && self.refuses_growth.swap(false, Ordering::Relaxed) => return failed(StatusCode::FORBIDDEN, "you do not have access for the attempted action"),
            _ => {
                let pool = with(body.clone(), &json!({ "name": named, "connection": host.connection(POOLER_PORT, named) }));
                pools.insert(named.to_owned(), pool.clone());
                json!({ "pool": pool })
            }
        };
        (reply(StatusCode::OK, answer.to_string()), Some((host.clone(), Change::Pools(pools.values().cloned().collect()))))
    }

    // --- [OBSERVATIONS]

    fn pools(&self) -> BTreeMap<String, u64> {
        let clusters = self.clusters.lock();
        let pools = clusters.get(CLUSTER).into_iter().flat_map(|cluster| cluster.pools.values());
        pools.filter_map(|pool| Some((text(pool, "user").to_owned(), pool.get("size")?.as_u64()?))).collect()
    }

    fn rules(&self) -> BTreeSet<String> {
        let clusters = self.clusters.lock();
        let rules = clusters.get(CLUSTER).and_then(|cluster| cluster.ordered.get("rules")?.as_array());
        rules.into_iter().flatten().map(|rule| text(rule, "value").to_owned()).collect()
    }

    fn readdress(&self, current: &str, former: &str) {
        let mut clusters = self.clusters.lock();
        let rules = clusters.get_mut(CLUSTER).and_then(|cluster| cluster.ordered.get_mut("rules")?.as_array_mut());
        rules.into_iter().flatten().filter(|rule| text(rule, "value") == current).for_each(|rule| rule["value"] = former.into());
    }

    fn replace_authority(&self, authority: String) -> Option<String> { Some(mem::replace(&mut self.hosts.lock().get_mut(CLUSTER)?.authority, authority)) }
}

// --- [METRICS]

#[derive(Deserialize)]
struct Sampled {
    machines: BTreeMap<String, Sample>,
}

#[derive(Deserialize)]
struct Sample {
    readings: Vec<Reading>,
}

#[derive(Deserialize)]
struct Reading {
    source: String,
    instance: Option<String>,
    sample: Option<IgnoredAny>,
    failure: Option<Failure>,
}

// --- [ARCHIVES]

#[derive(Debug, Deserialize)]
struct Sanitized {
    archives: Vec<Archive>,
    #[serde(default)]
    copies: Vec<RemovedCopy>,
    #[serde(default)]
    failures: Vec<IgnoredAny>,
}

#[derive(Debug, Deserialize)]
struct RemovedCopy {
    source: String,
    copy: String,
}

// --- [CASES]

struct Managed<'case, const MACHINES: usize = 1> {
    shop: &'case Deployment<MACHINES>,
    own: &'case OwnServer,
    supplier: &'case Digitalocean,
    internet: &'case Internet,
    trusted: &'case OsStr,
}

impl<const MACHINES: usize> Managed<'_, MACHINES> {
    fn variables(&self) -> io::Result<BTreeMap<&'static str, OsString>> {
        let both = self.shop.path("authorities.pem");
        fs_err::write(&both, [fs_err::read(self.trusted)?, fs_err::read(authorities())?].concat())?;
        let proxy = env::var_os("HTTPS_PROXY").map(|proxy| ("HTTPS_PROXY", proxy));
        Ok(proxy.into_iter().chain([("NO_PROXY", REGISTRIES.into()), ("SSL_CERT_FILE", both.into_os_string())]).collect())
    }

    fn command(&self, arguments: &[&str]) -> io::Result<Command> {
        let mut command = self.shop.engine(arguments);
        command.envs(self.variables()?).env("DIGITALOCEAN_TOKEN", "token");
        Ok(command)
    }

    async fn execute(&self, arguments: &[&str]) -> Result<Output, Box<dyn Error>> { Ok(timeout(WITHIN, self.command(arguments)?.output()).await??) }

    async fn apply(&self) -> Outcome { Report::read(&self.execute(&["apply", "--json", "production"]).await?)?.whole() }

    async fn move_from(&self, machine: &Machine, former: &str) -> Outcome {
        let current = machine.address().to_string();
        self.supplier.readdress(&current, former);
        let admitted = AdmittedMachine::deserialize(json!({ "server": null, "sources": [{ "network": format!("{former}/32") }] }))?;
        let (server, id) = ("instance:rows/runtime".parse::<Address>()?, format!("machine:{}", machine.name()).parse()?);
        let claim = self.shop.store.open(&literal!(Name, "production"), Scope::everything(), &holder("apply")).await?;
        let recording = claim.update(|state| {
            let recorded = state.records.get_mut(&server).and_then(Record::outputs_mut).map(|outputs| &mut outputs.values);
            Ok::<_, StateFailure>(if let Some(work::Outputs::HostedServer(serving)) = recorded { serving.details.machines.insert(id, admitted) } else { None })
        });
        let recorded = recording.await;
        claim.release().await?;
        recorded?.ok_or_else(|| format!("the record says nothing of {}", machine.name()))?;
        Ok(())
    }

    async fn copied_for_programs(&self) -> Result<OwnServer, Box<dyn Error>> {
        const BRIDGE: &str = "bridge";
        let copy = duplicate(self.own).await?;
        docker(&["network", "connect", BRIDGE, &copy.container()], "")?;
        let address = docker(&["inspect", "--format", "{{.NetworkSettings.Networks.bridge.IPAddress}}", &copy.container()], "")?.parse()?;
        let programs = docker(&["network", "inspect", "--format", "{{(index .IPAM.Config 0).Subnet}}", BRIDGE], "")?;
        let host = Host { translated: [(self.supplier.operator.to_string(), programs)].into(), ..Host::prepare(&copy, address)? };
        self.supplier.hosts.lock().insert(REPLACEMENT, host);
        Ok(copy)
    }

    async fn back_up(&self) -> Result<(OwnServer, Endpoint), Box<dyn Error>> {
        let copy = duplicate(self.own).await?;
        let endpoint = self.shop.network.join(&copy.container())?;
        self.supplier.hosts.lock().insert(REPLACEMENT, Host::prepare(&copy, endpoint.address)?);
        Ok((copy, endpoint))
    }

    // --- [APPS]

    async fn inside(&self, app: &str, command: &[&str]) -> Result<String, Box<dyn Error>> {
        let process = format!("app:{app}/process:serve").parse::<Address>()?;
        let copies = stream::iter(&self.shop.machines).then(async |machine| {
            let running = machine.components().await?.into_iter().filter(|(component, _)| process.contains(component));
            Ok::<_, Box<dyn Error>>(running.map(|(_, program)| (machine, program)).collect::<Vec<_>>())
        });
        let (machine, program) = copies.try_concat().await?.into_iter().exactly_one().map_err(|found| format!("{} copies of {process} run", found.count()))?;
        Ok(machine.exec(&[&["docker", "exec", "--env=PGCONNECT_TIMEOUT=10", &program], command].concat())?)
    }

    async fn url(&self, app: &str, variable: &str) -> Result<String, Box<dyn Error>> { self.inside(app, &["printenv", variable]).await }

    async fn ask(&self, app: &str, url: &str, statement: &str) -> Result<String, Box<dyn Error>> { self.inside(app, &["psql", url, "-XAtq", "--set=ON_ERROR_STOP=1", "--command", statement]).await }

    async fn query(&self, app: &str, variable: &str, statement: &str) -> Result<String, Box<dyn Error>> { self.ask(app, &self.url(app, variable).await?, statement).await }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn done(answer: &Value) -> (Reply, Option<(Host, Change)>) { (reply(StatusCode::OK, answer.to_string()), None) }

fn failed(status: StatusCode, message: &str) -> (Reply, Option<(Host, Change)>) { (reply(status, json!({ "id": status.canonical_reason(), "message": message }).to_string()), None) }

fn authority() -> Result<CertifiedIssuer<'static, KeyPair>, rcgen::Error> {
    let mut issuer = CertificateParams::default();
    issuer.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    issuer.distinguished_name.push(DnType::CommonName, "Supplier");
    CertifiedIssuer::self_signed(issuer, KeyPair::generate()?)
}

fn administer(own: &OwnServer, database: &str, statements: &str) -> io::Result<Vec<String>> {
    let printed = docker(&["exec", "--interactive", &own.container(), "psql", "--username=postgres", "--dbname", database, "-XAtq", "--set=ON_ERROR_STOP=1"], statements)?;
    Ok(printed.lines().map(str::to_owned).collect())
}

async fn duplicate(own: &OwnServer) -> Result<OwnServer, Box<dyn Error>> {
    let copy = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
    let contents = docker(&["exec", &own.container(), "pg_dumpall", "--username=postgres"], "")?;
    docker(&["exec", "--interactive", &copy.container(), "psql", "--username=postgres", "--dbname=postgres", "--quiet", "--output=/dev/null"], &contents)?;
    Ok(copy)
}

fn managed(purpose: &str, existing: Option<Value>, work: impl AsyncFnOnce(Managed<'_>) -> Outcome) -> Outcome { managed_on(purpose, ["web"], existing, work) }

fn managed_on<const MACHINES: usize>(purpose: &str, machines: [&str; MACHINES], existing: Option<Value>, work: impl AsyncFnOnce(Managed<'_, MACHINES>) -> Outcome) -> Outcome {
    let (runtime, trusted) = (Runtime::new()?, authorities());
    let starting = async {
        let shop = Deployment::over(Network::public()?, purpose, machines).await?;
        Ok::<_, Box<dyn Error>>((shop, OwnServer::start(image("postgres")?, &BTreeMap::new()).await?))
    };
    let (shop, own) = runtime.block_on(starting)?;
    let endpoint = shop.network.join(&own.container())?;
    let supplier = Digitalocean::in_front_of(&own, endpoint.address, shop.network.gateway(), existing)?;
    online(supplier.clone(), async |internet| work(Managed { shop: &shop, own: &own, supplier: &supplier, internet, trusted: &trusted }).await)
}

fn consumer(name: &str, tasks: &Value) -> Value {
    let source = json!({ "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } } });
    with(app(name, &json!({ "db": { "postgres": {} } }), &with(json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } }), tasks)), &source)
}

fn rows(serves: &[&str], admits: &[&str]) -> Value {
    let hosted = json!({ "digitalocean.postgres": { "region": "nyc3", "size": SIZE, "admits": admits } });
    json!({ "service": "postgres", "id": "instance:rows", "serves": serves, "hosted": hosted })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_restore_orders_one_server_and_moves_the_app_to_it_however_often_its_plan_is_applied() -> Outcome {
    managed("managed-restore", None, async |rig| {
        let Managed { shop, own, supplier, internet, .. } = &rig;
        shop.define(&json!([consumer("web", &json!({}))]), &json!({ "instances": [rows(&["app:web"], &[RANGE, "runner"])] }))?;
        rig.apply().await?;
        rig.query("web", DIRECT, "CREATE TABLE kept AS SELECT 'archived' AS word").await?;
        let login = async || rig.query("web", DIRECT, "SELECT session_user").await;
        let (archived, mut lost) = (login().await?, rig.url("web", DIRECT).await?.parse::<Url>()?);
        administer(own, "postgres", "CREATE DATABASE discarded OWNER doadmin")?;
        let (_replacement, endpoint) = rig.back_up().await?;
        administer(own, "postgres", "DROP DATABASE discarded")?;
        rig.query("web", DIRECT, "INSERT INTO kept VALUES ('later')").await?;
        succeeded(rig.execute(&["rotate", "production", "app:web/database:db", "--apply"]).await?)?;
        let rotated = login().await?;
        assert_ne!(rotated, archived, "the rotation gave the app another login");

        internet.written();
        succeeded(rig.execute(&["backup", "restore", "production", "rows", TAKEN, "--out", "restore.json"]).await?)?;
        assert_eq!(internet.written(), 0, "a plan orders nothing");
        let restored = async || -> Result<Value, Box<dyn Error>> { variant(succeeded(rig.execute(&["apply", "--plan", "restore.json", "--json"]).await?)?.as_bytes()) };
        let first = restored().await?;
        let ordered = supplier.clusters.lock().keys().cloned().collect::<BTreeSet<_>>();
        assert_eq!(ordered, BTreeSet::from([CLUSTER, REPLACEMENT].map(str::to_owned)), "servers at the supplier: {first}");
        internet.written();
        let again = restored().await?;
        assert_eq!(internet.written(), 0, "the same plan orders again: {again}");
        let servers = [&first, &again].map(|restored| ["/server/identity/id", "/former/identity/id"].map(|server| restored.pointer(server).and_then(Value::as_str)));
        assert_eq!(servers, [[Some(REPLACEMENT), Some(CLUSTER)]; 2], "{first}, then {again}");
        assert_eq!(first.pointer("/returnedDatabases"), Some(&json!(["discarded"])), "what the team had deleted since the backup: {first}");

        let serving = rig.query("web", DIRECT, "SELECT host(inet_server_addr()), word FROM kept ORDER BY word").await?;
        assert_eq!(serving, format!("{}|archived", endpoint.address), "the server the app signs in at, and what it reads there");
        assert_eq!(administer(own, "web_db", "SELECT word FROM kept ORDER BY word")?, ["archived", "later"], "the former server stands with what came after the backup");
        lost.set_host(Some(&endpoint.address.to_string()))?;
        let refused = rig.ask("web", lost.as_str(), "SELECT 1").await.map_err(|refused| refused.to_string());
        assert!(matches!(&refused, Err(reason) if reason.contains("password authentication failed")), "the supplier brought back the password that a rotation had ended: {refused:?}");
        let opens = administer(own, "postgres", &format!("SELECT rolcanlogin FROM pg_roles WHERE rolname = '{rotated}'"))?;
        assert_eq!(opens, ["f"], "no login of the app opens the server it has left");
        let state = shop.state().await?;
        let recorded = state.record(&"instance:rows/runtime".parse()?).and_then(Record::outputs).map(|outputs| &outputs.values);
        let recorded = if let Some(work::Outputs::HostedServer(serving)) = recorded { serving.details.endpoint.as_ref() } else { None };
        assert_eq!(recorded.map(|recorded| recorded.host.to_string()), Some(endpoint.address.to_string()), "a copy that starts later signs in at the server the app was moved to");
        Ok(())
    })
}

#[test]
fn a_restore_of_a_managed_database_names_the_queue_whose_jobs_a_partner_got_since_and_waits_for_a_yes() -> Outcome {
    managed("managed-unsent", None, async |rig| {
        let Managed { shop, .. } = &rig;
        let using = |app: &str, resources: Value| with(consumer(app, &json!({})), &json!({ "resources": resources }));
        let orders = json!({ "queue": { "name": "orders", "keep": "3d" } });
        let apps = json!([using("web", json!({ "db": { "postgres": {} }, "outgoing": orders })), using("mail", json!({ "db": { "postgres": {} }, "incoming": { "receive": orders } }))]);
        let office = json!({ "service": "postgres", "id": "instance:office", "serves": ["app:mail"] });
        shop.define(&apps, &json!({ "instances": [with(rows(&["app:web"], &[RANGE]), &json!({ "major": 19 })), office] }))?;
        rig.apply().await?;
        let (_replacement, endpoint) = rig.back_up().await?;
        rig.query("web", POOLED, "SELECT jobs.send('orders', to_json('paid'::text))").await?;
        eventually(async || Ok((rig.query("mail", DIRECT, "SELECT count(*) FROM jobs.job WHERE queue = 'orders'").await? == "1").ok_or("the job has not arrived yet")?)).await?;

        let restore = ["backup", "restore", "production", "rows", TAKEN, "--apply"];
        let serving = async || rig.query("web", DIRECT, "SELECT host(inet_server_addr())").await;
        let former = serving().await?;
        let refused = rig.execute(&restore).await?;
        let printed = String::from_utf8([refused.stdout, refused.stderr].concat())?;
        assert!(!refused.status.success() && printed.contains("--unsent orders"), "the partner holds a job that the backup never sent: {printed}");
        assert_eq!(serving().await?, former, "no app learns the address of a copy that was refused");
        succeeded(rig.execute(&[&restore[..], &["--unsent", "orders"]].concat()).await?)?;
        assert_eq!(serving().await?, endpoint.address.to_string(), "the same copy serves once somebody accepts the job");
        Ok(())
    })
}

#[test]
fn an_environment_without_a_machine_sanitizes_its_database_on_a_copy_that_goes_although_the_supplier_kept_it_once() -> Outcome {
    const ORIGINAL: &str = "ada@shop.example";
    const EMAILS: &str = "SELECT email FROM customers";
    managed("managed-sanitized", None, async |rig| {
        let Managed { shop, own, supplier, .. } = &rig;
        let Archives { endpoint: store, writer, .. } = archive_store("archives", false).await?;
        let folder = shop.root.path().join("sanitize");
        fs_err::create_dir(&folder)?;
        fs_err::write(folder.join("customers.sql"), "UPDATE customers SET email = 'somebody';")?;
        let customers = with(consumer("web", &json!({})), &json!({ "resources": { "db": { "postgres": { "copies": { "sanitize": "sanitize" } } } } }));
        let serving = json!({ "instances": [rows(&["app:web"], &[RANGE])] });
        shop.define(&json!([customers]), &serving)?;
        rig.apply().await?;
        rig.query("web", DIRECT, &format!("CREATE TABLE customers AS SELECT '{ORIGINAL}' AS email")).await?;
        let copy = rig.copied_for_programs().await?;

        let elsewhere = json!({
            "machines": [],
            "clusters": [{ "id": "cluster:main", "distribution": { "kubernetes": { "egress": [RANGE] } } }],
            "place": [{ "workload": "app:web/process:serve", "on": "cluster:main" }],
            "backup": { "store": { "s3Compatible": { "bucket": "archives", "endpoint": store, "region": REGION } } }
        });
        shop.define(&json!([customers]), &with(serving, &elsewhere))?;
        let engine = format!("unix://{}", engine_socket()?.display());
        let sanitize = async || -> Result<(Result<ExitCode, _>, Sanitized), Box<dyn Error>> {
            let mut command = rig.command(&["backup", "create", "production", "--sanitized", "--json"])?;
            let output = timeout(WITHIN, command.env("DOCKER_HOST", &engine).envs(writer).output()).await??;
            let report = read::<Sanitized>(&output.stdout).map_err(|error| format!("{error}: {output:?}"))?;
            Ok((ExitCode::try_from(output.status), report))
        };
        let servers = || supplier.clusters.lock().keys().cloned().collect::<BTreeSet<_>>();
        let is_named = async || -> Result<bool, Box<dyn Error>> { Ok(shop.state().await?.record(&"operation/instance:rows".parse()?).is_some()) };

        supplier.refuses_deletion.store(true, Ordering::Relaxed);
        let (status, kept) = sanitize().await?;
        assert_eq!((status, kept.archives.len(), kept.copies.len(), kept.failures.len()), (Ok(ExitCode::NoPerm), 1, 0, 1), "the archive counts although its copy stays: {kept:?}");
        let both = BTreeSet::from([CLUSTER, REPLACEMENT].map(str::to_owned));
        assert_eq!((servers(), is_named().await?), (both, true), "the supplier refused to delete the copy, and the state names what is still paid for");

        let (status, made) = sanitize().await?;
        let removed = made.copies.iter().map(|copy| (copy.source.as_str(), copy.copy.as_str())).collect::<Vec<_>>();
        assert_eq!((status, made.archives.len(), removed), (Ok(ExitCode::Ok), 1, vec![(CLUSTER, REPLACEMENT)]), "the next run ends the former copy, and its own: {made:?}");
        assert_eq!((servers(), is_named().await?), (BTreeSet::from([CLUSTER.to_owned()]), false), "nothing is left of either copy, at the supplier or in the state");
        let read_there = [administer(own, "web_db", EMAILS)?, administer(&copy, "web_db", EMAILS)?];
        assert_eq!(read_there, [[ORIGINAL], ["somebody"]], "rows change on the copy alone");
        let admitted = supplier.admitted.lock().last().and_then(Value::as_array).map(|rules| rules.iter().map(|rule| text(rule, "value").to_owned()).collect::<BTreeSet<_>>());
        assert_eq!(admitted, Some(supplier.rules()), "once the work ended, the copy admitted those its server admits");
        Ok(())
    })
}

#[test]
fn a_leader_stopped_while_it_works_on_the_copy_of_a_server_archives_it_at_once_when_it_leads_again() -> Outcome {
    const CUSTOMERS: &str = r"SELECT format('SET ROLE %I', pg_get_userbyid(datdba)) FROM pg_database WHERE datname = current_database() \gexec
        CREATE TABLE customers AS SELECT 'ada@shop.example' AS email";
    let systems = Runtime::new()?;
    let starting = async {
        let mut shop = Deployment::over(Network::public()?, "managed-led", ["web"]).await?.with_shared_state().await?;
        let archives = archive_store_on(&shop.network, "archives").await?;
        shop.author.credentials.extend(archives.writer.map(|(name, value)| (name.to_owned(), value.to_owned())));
        let own = OwnServer::start(image("postgres")?, &BTreeMap::new()).await?;
        let endpoint = shop.network.join(&own.container())?;
        Ok::<_, Box<dyn Error>>((shop, archives, own, endpoint))
    };
    let (shop, archives, own, endpoint) = systems.block_on(starting)?;
    let supplier = Digitalocean::in_front_of(&own, endpoint.address, shop.network.gateway(), None)?;
    shop.supplied(supplier.clone(), "DIGITALOCEAN_TOKEN", async || {
        let [web] = &shop.machines;
        let customers = with(consumer("web", &json!({})), &json!({ "resources": { "db": { "postgres": { "copies": {} } } } }));
        let serving = json!({ "instances": [rows(&["app:web"], &[RANGE])] });
        shop.define(&json!([customers]), &serving)?;
        shop.converge().await?;
        administer(&own, "web_db", CUSTOMERS)?;
        let copy = duplicate(&own).await?;
        let joined = shop.network.join(&copy.container())?;
        let programs = [(supplier.operator.to_string(), format!("{}/32", web.address()))].into();
        supplier.hosts.lock().insert(REPLACEMENT, Host { translated: programs, ..Host::prepare(&copy, joined.address)? });
        shop.install_controller(web).await?;

        let policy = json!({ "store": { "s3Compatible": { "bucket": "archives", "endpoint": archives.endpoint, "region": REGION } }, "sanitized": { "every": "1d", "keep": "30d" } });
        shop.define(&json!([customers]), &with(serving, &json!({ "backup": policy })))?;
        shop.converge().await?;
        let servers = || supplier.clusters.lock().keys().cloned().collect::<BTreeSet<_>>();
        let made = async || Ok::<_, Box<dyn Error>>(shop.answer::<Sanitized>(&["backup", "list", "production", "--sanitized"]).await?.archives.len());
        eventually(async || Ok(servers().contains(REPLACEMENT).ok_or("the leader ordered no copy")?)).await.map_err(|error| format!("{error}\n{}", shop.controller_journals()))?;
        let silent = supplier.changing.lock().await;
        shop.stop_controller(web, || drop(silent)).await?;
        assert_eq!(made().await?, 0, "the leader ended before the copy was archived\n{}", shop.controller_journals());

        web.exec(&["systemctl", "start", &shop.controller_unit()])?;
        let whole = async || {
            let (made, servers) = (made().await?, servers());
            let is_whole = made == 1 && servers == BTreeSet::from([CLUSTER.to_owned()]);
            Ok(is_whole.ok_or_else(|| format!("{made} archives, and {servers:?} at the supplier. A stopped run is no attempt that waits for the next day"))?)
        };
        drop(eventually(&whole).await);
        eventually(whole).await.map_err(|error| format!("{error}\n{}", shop.controller_journals()))?;
        assert!(shop.state().await?.record(&"operation/instance:rows".parse()?).is_none(), "the state names no copy any more");
        Ok(())
    })
}

#[test]
fn a_backend_that_borrows_a_database_gets_a_login_and_a_pool_on_the_server_a_restore_moves_it_to() -> Outcome {
    managed("managed-lent", None, async |rig| {
        let Managed { shop, own, .. } = &rig;
        let [web] = &shop.machines;
        let borrower = Consumer::new(shop, web, json!({ "machines": [web.declaration()] }), ROWS, "borrower")?.knowing(rig.variables()?);
        let grants = json!([{ "from": DATABASE, "to": [borrower.environment()], "access": "write" }]);
        shop.define(&json!([consumer("studio", &json!({}))]), &json!({ "instances": [rows(&["app:studio"], &[RANGE])], "grants": grants }))?;
        rig.apply().await?;
        borrower.review().await?;
        borrower.apply().await?;
        rig.apply().await?;
        borrower.converge().await?;
        let connections = async || -> Result<[Url; 2], Box<dyn Error>> { Ok([borrower.url().await?, borrower.within(&["printenv", "ZIRBANA_ORDERS_POOL_URL"]).await?.trim().parse()?]) };
        let [former, _] = connections().await?;

        let (replacement, endpoint) = rig.back_up().await?;
        let previewed = succeeded(rig.execute(&["backup", "restore", "production", "rows", TAKEN, "--json"]).await?)?;
        assert_eq!(variant::<Value>(previewed.as_bytes())?.pointer("/borrowers"), Some(&json!([borrower.environment()])), "who else the restore concerns: {previewed}");
        succeeded(rig.execute(&["backup", "restore", "production", "rows", TAKEN, "--apply"]).await?)?;
        let opens = |server: &OwnServer| administer(server, "postgres", &format!("SELECT rolcanlogin FROM pg_roles WHERE rolname = '{}'", former.username()));
        assert_eq!(opens(own)?, ["t"], "a backend that has not applied since keeps its login at the server it uses");
        borrower.converge().await?;
        let (current, host) = (connections().await?, endpoint.address.to_string());
        assert_eq!(current.each_ref().map(Url::host_str), [Some(host.as_str()); 2], "the server and the pool a backend gets after the restore");
        let [direct, _] = &current;
        assert_ne!(direct.username(), former.username(), "the former login has its pool at the former server");
        for url in &current {
            assert_eq!(borrower.ask(url, "SELECT current_user").await?, [direct.username()], "who signs in at {}", url.port().unwrap_or_default());
        }
        rig.apply().await?;
        assert_eq!([opens(own)?, opens(&replacement)?], [const { Vec::<String>::new() }; 2], "the former login ends on both servers once its backend uses the next one");
        Ok(())
    })
}

#[test]
fn a_backend_reaches_a_database_at_a_supplier_from_its_own_machine_until_its_access_is_revoked() -> Outcome {
    managed_on("managed-granted", ["web", "desk"], None, async |rig| {
        let Managed { shop, own, supplier, .. } = &rig;
        let [web, desk] = &shop.machines;
        let borrower = Consumer::new(shop, desk, json!({ "machines": [desk.declaration()] }), ROWS, "borrower")?.knowing(rig.variables()?);
        let admitted = |machines: &[&Machine]| machines.iter().map(|machine| machine.address().to_string()).chain([RANGE.to_owned()]).collect::<BTreeSet<_>>();
        let grants = json!([{ "from": DATABASE, "to": [borrower.environment()], "access": "write" }]);
        let environment = json!({ "machines": [web.declaration()], "instances": [rows(&["app:studio"], &[RANGE])], "grants": grants });
        shop.define(&json!([consumer("studio", &json!({}))]), &environment)?;
        rig.apply().await?;
        let alone = supplier.pools();
        assert_eq!(supplier.rules(), admitted(&[web]), "before anybody asked for the database");

        borrower.review().await?;
        borrower.apply().await?;
        rig.apply().await?;
        borrower.converge().await?;
        let given = [borrower.url().await?, borrower.within(&["printenv", "ZIRBANA_ORDERS_POOL_URL"]).await?.trim().parse()?];
        let [direct, _] = &given;
        assert_eq!(supplier.rules(), admitted(&[web, desk]), "the machines of both backends");
        assert_eq!(borrower.ask(direct, "SELECT host(inet_client_addr())").await?, [desk.address().to_string()], "where the app of the other backend calls from");
        for url in &given {
            assert_eq!(borrower.ask(url, "SELECT current_user").await?, [direct.username()], "who signs in at {}", url.port().unwrap_or_default());
        }
        let owner = rig.query("studio", DIRECT, "SELECT current_user").await?;
        assert_ne!(owner, direct.username(), "each backend has a login of its own");

        let named = borrower.environment();
        succeeded(rig.execute(&["grant", "revoke", "production", DATABASE, &named, "--apply"]).await?)?;
        let ended = async |when: &str| -> Outcome {
            for url in &given {
                assert!(borrower.ask(url, "SELECT 1").await.is_err(), "{when}, the login still gets in at {}", url.port().unwrap_or_default());
            }
            let left = administer(own, "postgres", &format!("SELECT rolname FROM pg_roles WHERE rolname = '{}' AND rolcanlogin", direct.username()))?;
            assert_eq!(left, Vec::<String>::new(), "{when}");
            assert!(!supplier.pools().contains_key(direct.username()), "{when}, its pool holds connections of the server");
            Ok(())
        };
        ended("after the revocation").await?;
        rig.apply().await?;
        ended("after an apply that still states the grant").await?;
        assert_eq!((supplier.rules(), supplier.pools()), (admitted(&[web]), alone), "the server admits the machine of its own backend alone, whose pool has its connections back");
        assert_eq!(rig.query("studio", DIRECT, "SELECT current_user").await?, owner, "the app of the backend that lent the database goes on");
        Ok(())
    })
}

#[test]
fn the_pool_of_a_login_goes_to_its_successor_and_back_although_the_supplier_refuses_once() -> Outcome {
    managed("managed-pools", None, async |rig| {
        let Managed { shop, supplier, .. } = &rig;
        let [web] = &shop.machines;
        let signed_in = async || rig.query("web", POOLED, "SELECT session_user").await;
        let refused_once = async |arguments: &[&str]| -> Outcome {
            supplier.refuses_growth.store(true, Ordering::Relaxed);
            let stopped = rig.execute(arguments).await?;
            assert_eq!(ExitCode::try_from(stopped.status), Ok(ExitCode::NoPerm), "the supplier refused to grow a pool: {stopped:?}");
            assert!(!supplier.refuses_growth.load(Ordering::Relaxed), "nobody asked the supplier for a pool: {stopped:?}");
            Ok(())
        };
        shop.define(&json!([consumer("web", &json!({}))]), &json!({ "instances": [rows(&["app:web"], &[RANGE])] }))?;
        rig.apply().await?;
        let (former, alone) = (signed_in().await?, supplier.pools());
        assert_eq!(alone.keys().collect::<Vec<_>>(), [&former]);

        let (begin, withdraw) = (["rotate", "production", "app:web/database:db", "--apply"], ["rotate", "production", "--withdraw", "--apply"]);
        timeout(WITHIN, web.killed(rig.command(&begin)?, creates_a_component)).await??;
        assert_eq!((supplier.pools().len(), signed_in().await?), (2, former.clone()), "each login has a pool while a program can hold either");
        refused_once(&withdraw).await?;
        succeeded(rig.execute(&withdraw).await?)?;
        assert_eq!((signed_in().await?, supplier.pools()), (former.clone(), alone.clone()), "after a rotation that was given up");

        let ended = [rig.url("web", DIRECT).await?, rig.url("web", POOLED).await?];
        refused_once(&begin).await?;
        succeeded(rig.execute(&["rotate", "production", "--apply"]).await?)?;
        let current = signed_in().await?;
        assert_ne!(current, former);
        assert_eq!(supplier.pools(), alone.into_values().map(|size| (current.clone(), size)).collect(), "the pool keeps its size and changes its login");
        assert_eq!(rig.query("web", DIRECT, "SELECT session_user").await?, current);
        for url in ended {
            assert_eq!(rig.ask("web", &url, "SELECT current_user").await.ok(), None, "the former login still gets in at {url}");
        }
        Ok(())
    })
}

#[test]
fn apps_share_the_pooled_connections_of_a_server_as_they_come_and_go() -> Outcome {
    managed("managed-apps", None, async |rig| {
        let Managed { shop, supplier, .. } = &rig;
        let declare = |names: &[&str]| {
            let serves = names.iter().map(|name| format!("app:{name}")).collect::<Vec<_>>();
            let instance = rows(&serves.iter().map(String::as_str).collect::<Vec<_>>(), &[RANGE]);
            shop.define(&json!(names.iter().map(|name| consumer(name, &json!({}))).collect::<Vec<_>>()), &json!({ "instances": [instance] }))
        };
        let signed_in = async |app: &str| rig.query(app, POOLED, "SELECT current_user").await;
        declare(&["web"])?;
        rig.apply().await?;
        let (web, alone) = (signed_in("web").await?, supplier.pools());

        declare(&["web", "shop"])?;
        let joining = rig.execute(&["apply", "--json", "production", "app:shop"]).await?;
        let report = Report::read(&joining)?;
        assert_eq!((ExitCode::try_from(joining.status), supplier.pools()), (Ok(ExitCode::DataErr), alone.clone()), "an apply of one app takes nothing from another: {report:?}");
        rig.apply().await?;
        let shared = supplier.pools();
        assert_eq!(shared.keys().cloned().collect::<BTreeSet<_>>(), BTreeSet::from([signed_in("web").await?, signed_in("shop").await?]), "each app has a pool of its own");
        assert!(shared.get(&web) < alone.get(&web), "web gives connections to shop: {alone:?}, then {shared:?}");

        declare(&["web"])?;
        rig.apply().await?;
        let left = supplier.pools();
        assert!(left.len() == 1 && left.get(&web) > shared.get(&web), "web gets the connections of shop back: {shared:?}, then {left:?}");
        assert_eq!(signed_in("web").await?, web);
        Ok(())
    })
}

#[test]
fn queues_reach_and_leave_a_managed_database_in_the_transactions_of_its_app_and_need_postgresql_19() -> Outcome {
    managed("managed-queues", None, async |rig| {
        let Managed { shop, supplier, .. } = &rig;
        let [web] = &shop.machines;
        let named = |name: &str| json!({ "queue": { "name": name, "keep": "3d" } });
        let using = |app: &str, resources: Value| with(consumer(app, &json!({})), &json!({ "resources": resources }));
        let exchanging = |app: &str, [sent, received]: [&str; 2]| using(app, json!({ "db": { "postgres": {} }, "outgoing": named(sent), "incoming": { "receive": named(received) } }));
        let apps = json!([exchanging("web", ["orders", "answers"]), exchanging("mail", ["answers", "orders"]), using("till", json!({ "outgoing": named("answers") }))]);
        let define = |major: u16| {
            let office = json!({ "service": "postgres", "id": "instance:office", "serves": ["app:mail"] });
            shop.define(&apps, &json!({ "instances": [with(rows(&["app:web"], &[RANGE]), &json!({ "major": major })), office] }))
        };
        define(18)?;
        let refused = rig.execute(&["apply", "--json", "production"]).await?;
        let printed = String::from_utf8([refused.stdout, refused.stderr].concat())?;
        assert!(!refused.status.success() && printed.contains("need PostgreSQL 19 or later"), "a server that cannot hold queues: {printed}");
        assert_eq!(supplier.clusters.lock().len(), 0, "servers ordered for a refused plan");

        define(19)?;
        rig.apply().await?;
        rig.query("web", DIRECT, "CREATE TABLE taken (word text)").await?;
        for (word, ending) in [("paid", "COMMIT"), ("dropped", "ROLLBACK")] {
            let order = format!("BEGIN; INSERT INTO taken VALUES ('{word}'); SELECT jobs.send('orders', to_json('{word}'::text)); {ending}");
            rig.query("web", POOLED, &order).await?;
        }
        rig.query("mail", POOLED, "SELECT jobs.send('answers', to_json('posted'::text))").await?;
        rig.query("till", "ZIRBANA_OUTGOING_POOL_URL", "SELECT jobs.send('answers', to_json('counted'::text))").await?;
        for (receiver, queue, expected) in [("mail", "orders", "paid"), ("web", "answers", "counted,posted")] {
            let stored = format!("SELECT string_agg(message #>> '{{}}', ',' ORDER BY message #>> '{{}}') FROM jobs.job WHERE queue = '{queue}'");
            eventually(async || {
                let words = rig.query(receiver, DIRECT, &stored).await?;
                Ok((words == expected).ok_or_else(|| format!("{receiver} has {words} of {queue}"))?)
            })
            .await?;
            let leased = rig.query(receiver, POOLED, &format!("SELECT count(*) FROM jobs.lease('{queue}', ARRAY(SELECT uuidv7() FROM generate_series(1, 10)), 5, '1 min', NULL)")).await?;
            assert_eq!(leased, expected.split(',').count().to_string(), "jobs of {queue} that a worker of {receiver} leases");
        }
        assert_eq!(rig.query("web", DIRECT, "SELECT string_agg(word, ',') FROM taken").await?, "paid", "orders whose transaction committed");
        let measured = rig.execute(&["metrics", "--json", "production"]).await?;
        let Sampled { machines } = read(&measured.stdout).map_err(|error| format!("{error}: {measured:?}"))?;
        let readings = machines.into_values().flat_map(|sample| sample.readings).filter(|reading| reading.source == "queue");
        let queues = readings.map(|reading| (reading.instance, (reading.sample.is_some(), reading.failure.map(|failure| failure.message)))).collect::<BTreeMap<_, _>>();
        assert_eq!(queues, ["mail_db", "web_db"].map(|database| (Some(database.to_owned()), (true, None))).into(), "queues that are measured on the machine and at the supplier");

        let pools = supplier.pools();
        rig.apply().await?;
        assert_eq!(supplier.pools(), pools, "another apply leaves the pools of the app and of the sender as they are");
        assert_eq!(supplier.rules(), BTreeSet::from([web.address().to_string(), RANGE.to_owned()]), "a plan that read the queues leaves no admission behind");
        Ok(())
    })
}

#[test]
fn an_app_given_a_database_of_its_own_on_a_managed_cluster_leaves_the_one_it_read() -> Outcome {
    const CONNECTED: &str = "SELECT rolname FROM pg_roles WHERE rolname IN ('shop_db', 'desk_db') AND has_database_privilege(rolname, 'ledger', 'CONNECT') ORDER BY 1";
    const LEDGER: &str = "SET ROLE doadmin; CREATE ROLE ledger LOGIN; CREATE DATABASE ledger; REVOKE CONNECT ON DATABASE ledger FROM PUBLIC;";
    managed("managed-readers", Some(json!({ "name": "ledgers", "size": SIZE, "region": "nyc3" })), async |rig| {
        let (Managed { shop, own, .. }, readers) = (&rig, ["shop", "desk"]);
        let [web] = &shop.machines;
        administer(own, "postgres", LEDGER)?;
        let entering = async |readers: &[&str]| -> Result<(Vec<String>, [String; 2]), Box<dyn Error>> {
            let overrides = readers.iter().map(|name| json!({ "app": format!("app:{name}"), "resources": { "db": { "existing": "ledger" } } })).collect::<Vec<_>>();
            let hosted = json!({ "digitalocean.postgres": { "region": "nyc3", "size": SIZE } });
            let cluster = json!({ "service": "postgres", "id": "instance:rows", "serves": ["app:shop", "app:desk"], "existing": CLUSTER, "hosted": hosted });
            let trust = json!({ "output": { "from": "app:shop/database:db", "field": "authority" } });
            let audit = json!({ "id": "daemon:audit", "command": ["sleep", "infinity"], "user": "nobody", "env": { "TRUST": trust } });
            let daemons = readers.contains(&"shop").then_some(audit).into_iter().collect::<Vec<_>>();
            shop.define(&json!(["shop", "desk"].map(|name| consumer(name, &json!({})))), &json!({ "instances": [cluster], "overrides": overrides, "daemons": daemons }))?;
            rig.apply().await?;
            let read = [rig.query("shop", DIRECT, "SELECT current_database()").await?, rig.query("desk", DIRECT, "SELECT current_database()").await?];
            Ok((administer(own, "postgres", CONNECTED)?, read))
        };
        let connected = |roles: &[&str], databases: [&str; 2]| (roles.iter().map(|role| (*role).to_owned()).collect::<Vec<_>>(), databases.map(str::to_owned));
        let authority = format!("/etc/ssl/authorities/{}.rows.pem", shop.project);
        assert_eq!(entering(&readers).await?, connected(&["desk_db", "shop_db"], ["ledger", "ledger"]), "two apps read one database");
        assert_eq!(web.exec(&["stat", "-c", "%U %a", &authority])?, "root 644", "a daemon trusts the server by a file of its own");
        assert_eq!(entering(&["desk"]).await?, connected(&["desk_db"], ["shop_db", "ledger"]), "one of them got a database of its own");
        web.exec(&["test", "!", "-e", &authority])?;
        Ok(())
    })
}

#[test]
fn a_database_ordered_at_a_provider_waits_for_its_authority_and_admits_the_engine_only_while_it_works() -> Outcome {
    managed("managed-order", None, async |rig| {
        let Managed { shop, own, supplier, .. } = &rig;
        let [web] = &shop.machines;
        let statement = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 --command='CREATE TABLE seeded AS SELECT 1 AS filled'"#;
        let app = consumer("web", &json!({ "fill": { "entry": ["sh", "-c", statement], "run": { "seed": "db" } } }));
        let define = |range: &str| shop.define(&json!([app]), &json!({ "hosted": [{ "digitalocean.postgres": { "region": "nyc3", "size": SIZE, "admits": [range] } }] }));
        let rules = |sources: &[&str]| Some(Value::from_iter(sources.iter().map(|source| json!({ "type": "ip_addr", "value": source }))));
        let admitted = |place: fn(&[Value]) -> Option<&Value>| place(&supplier.admitted.lock()).cloned();
        let [operator, machine] = [shop.network.gateway(), web.address()].map(|address| address.to_string());

        let genuine = supplier.replace_authority(authority()?.pem()).ok_or("the supplier has no server")?;
        define(RANGE)?;
        let refused = rig.execute(&["apply", "--json", "production"]).await?;
        let report = Report::read(&refused)?;
        assert_eq!(ExitCode::try_from(refused.status), Ok(ExitCode::DataErr), "an authority that did not sign the certificate of the server: {report:?}");
        assert!(report.failures.iter().any(|failure| failure.contains("instance:")), "nothing names the server: {report:?}");
        assert_eq!(administer(own, "postgres", "SELECT rolname FROM pg_roles WHERE rolname LIKE 'web%'")?, Vec::<String>::new(), "logins at a server nobody vouches for");
        assert_eq!(admitted(<[_]>::first), rules(&[&operator, &machine, RANGE]), "the operator joins the machine of the app and the declared range during setup");
        supplier.replace_authority(genuine);

        for range in [RANGE, "203.0.113.0/25"] {
            define(range)?;
            rig.apply().await?;
            assert_eq!(admitted(<[_]>::last), rules(&[&machine, range]), "only the machine of the app and the declared range remain after each apply");
        }
        assert_eq!(supplier.clusters.lock().len(), 1, "the server that was refused serves once its authority is known");
        assert_eq!(rig.query("web", DIRECT, "SELECT filled FROM seeded").await?, "1", "a second seed would fail on the table that exists");
        let measured = rig.execute(&["metrics", "--json", "production"]).await?;
        let Sampled { mut machines } = read(&measured.stdout).map_err(|error| format!("{error}: {measured:?}"))?;
        let readings = machines.remove("web").map_or_default(|sample| sample.readings).into_iter().filter(|reading| reading.source == "hosted-postgres");
        let outcomes = readings.map(|reading| (reading.instance, reading.sample.is_some(), reading.failure.map(|failure| failure.message))).collect::<Vec<_>>();
        assert_eq!(outcomes, [(Some("web_db".to_owned()), true, None)], "the server is measured from outside its declared ranges");

        let known = supplier.replace_authority(authority()?.pem()).ok_or("the supplier has no server")?;
        let planned = rig.execute(&["plan", "--json", "production"]).await?;
        let plan = read::<Plan>(&planned.stdout).map_err(|error| format!("{error}: {planned:?}"))?;
        let changes = plan.interruptions().into_keys().flat_map(|address| plan.differences(address)).map(|field| field.name.as_str()).collect::<BTreeSet<_>>();
        assert!(changes.contains("endpoint.authority"), "a plan says that the supplier signs with another authority: {plan:?}");
        supplier.replace_authority(known);
        Ok(())
    })
}

#[test]
fn a_copy_that_moves_without_an_apply_reaches_its_database_from_the_address_its_machine_has_now() -> Outcome {
    const FORMER: &str = "198.51.100.7";
    managed_on("managed-moves", ["web", "spare"], None, async |rig| {
        let Managed { shop, supplier, .. } = &rig;
        let [web, spare] = &shop.machines;
        let machine = async |operation: &str, on: &Machine| succeeded(rig.execute(&["machine", operation, "production", &format!("machine:{}", on.name()), "--json"]).await?);
        let connected_from = async || rig.query("web", DIRECT, "SELECT host(inet_client_addr())").await;
        shop.define(&json!([consumer("web", &json!({}))]), &json!({ "instances": [rows(&["app:web"], &[RANGE])] }))?;
        rig.apply().await?;
        let admitted = BTreeSet::from([web.address().to_string(), spare.address().to_string(), RANGE.to_owned()]);
        assert_eq!(supplier.rules(), admitted, "each machine the app may run on");

        let first = connected_from().await?;
        let (left, other) = if first == web.address().to_string() { (web, spare) } else { (spare, web) };
        machine("drain", left).await?;
        assert_eq!(connected_from().await?, other.address().to_string(), "the copy that took over started without an apply");

        rig.move_from(left, FORMER).await?;
        machine("return", left).await?;
        assert_eq!(supplier.rules(), admitted, "the present address is in and the former one out");
        machine("drain", other).await?;
        assert_eq!(connected_from().await?, first, "the copy is back on the machine that returned");
        Ok(())
    })
}
