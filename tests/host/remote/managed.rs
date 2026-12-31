use core::assert_matches;
use core::future::ready;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, nonpoison};

use async_trait::async_trait;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use http::{Method, StatusCode};
use itertools::Itertools;
use jiff::Timestamp;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, DnType, IsCa, KeyPair};
use secrecy::ExposeSecret;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::runtime::Runtime;
use tokio::sync::Mutex;
use url::Url;
use zirbana::decoding::read;
use zirbana::literal;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, Shelf, reply};
use zirbana_declarations::{
    Access, App, BackupSchedule, Binding, Daemon, Environment, Instance, PostgresCopies, Process, ProcessRun, ResourceKind, backups, cluster, digitalocean, environment, grant, granted, instance,
    kubernetes, override_, place, postgres, queue, receive,
};
use zirbana_deployment::continuity::recovery::hosted::Restored;
use zirbana_deployment::continuity::{Backups, CreatedArchives};
use zirbana_deployment::state::work;
use zirbana_deployment::state::work::servers::AdmittedMachine;
use zirbana_docker_tests::{Endpoint, Network, docker, engine_socket, machine_image};
use zirbana_faults::Fault;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_postgres::installation::PORT;
use zirbana_postgres_tests::OwnServer;
use zirbana_provisioning::record::Record;

use crate::support::checkout::revise;
use crate::support::deployment::Deployment;
use crate::support::fixtures::settles;
use crate::support::machines::{DIRECT, Machine, POOLED, creates_a_component, unblocked};
use crate::support::programs::{client, idle, idle_daemon};
use crate::support::stores::bucket_of;
use crate::support::suppliers::text;
use crate::support::{Invocation, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

const TAKEN: &str = "2026-12-24T03:00:00Z";

const REGION: &str = "nyc3";

const SIZE: &str = "db-s-1vcpu-1gb";

const RANGE: &str = "203.0.113.0/24";

const OPERATOR: &str = "192.0.2.1";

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

const FOLLOW: &str = r#"psql --username=postgres --dbname=postgres -Xq --set=ON_ERROR_STOP=1 --command="ALTER ROLE doadmin PASSWORD '$1'"
printf %s "$2" >/tmp/pools.ini
printf 'local pgbouncer postgres trust\n%s' "$3" >/tmp/pools.conf
exec psql --host=/tmp --port=25061 --username=postgres --dbname=pgbouncer -Xq --command=RELOAD"#;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [SERVERS]

#[derive(Debug, Clone)]
struct Host {
    account: Arc<Shelf>,
    container: String,
    address: String,
    network: Network,
    _joined: Arc<Endpoint>,
}

impl Host {
    fn start(account: &Arc<Shelf>, own: &OwnServer, network: &Network, authority: &CertifiedIssuer<'_, KeyPair>) -> Outcome<Self> {
        let (container, joined, key) = (own.container(), network.join(&own.container())?, KeyPair::generate()?);
        let address = joined.address.to_string();
        let certificate = CertificateParams::new([address.clone()])?.signed_by(&key, authority)?;
        let administrator = format!(r#""postgres" "{}""#, own.password.expose_secret().replace('"', "\"\""));
        docker(&["exec", "--interactive", "--user=postgres", &container, "sh", "-ec", SERVE, "sh", &administrator], &[key.serialize_pem(), certificate.pem()].concat())?;
        account.change(|objects| objects.publish("databases", &json!({ "connection": { "host": address } })));
        Ok(Self { account: Arc::clone(account), container, address, network: network.clone(), _joined: joined.into() })
    }

    fn cluster(&self) -> Value {
        let ordered = self.account.change(|objects| {
            let (place, cluster) = objects.rows("databases").filter(|(_, cluster)| cluster.pointer("/connection/host").is_some_and(|host| *host == self.address)).last()?;
            let pools = objects.rows(&format!("{place}/pools")).map(|(_, pool)| pool).collect_vec();
            Some(json!({ "password": cluster.pointer("/connection/password"), "rules": cluster.get("rules"), "pools": pools }))
        });
        ordered.unwrap_or_default()
    }

    fn follow(&self) -> io::Result<()> {
        let cluster = self.cluster();
        let databases = listed(&cluster, "pools").iter().map(|pool| format!("{} = host=127.0.0.1 port={PORT} dbname={} pool_size={}\n", text(pool, "name"), text(pool, "db"), pool["size"])).join("");
        let logins = listed(&cluster, "pools").iter().map(|pool| format!("hostssl {} {} all scram-sha-256\n", pool["name"], pool["user"])).join("");
        docker(&["exec", "--user=postgres", &self.container, "sh", "-ec", FOLLOW, "sh", text(&cluster, "password"), &databases, &logins], "")?;
        let sources = self.admitted().into_iter().map(|source| if source == OPERATOR { self.network.subnet().to_string() } else { source });
        let table = format!(
            "add table inet supplier
            delete table inet supplier
            table inet supplier {{
                chain admitted {{ {} drop; }}
                chain incoming {{ type filter hook input priority 0; ip daddr {} tcp dport {{ {PORT}, {POOLER_PORT} }} ct state new jump admitted; }}
            }}",
            sources.map(|source| format!("ip saddr {source} accept;")).join(" "),
            self.address
        );
        docker(&["run", "--rm", "--interactive", "--cap-add=NET_ADMIN", &format!("--network=container:{}", self.container), "--entrypoint=nft", &machine_image()?, "--file", "-"], &table).map(drop)
    }

    fn administer(&self, database: &str, statements: &str) -> io::Result<String> {
        docker(&["exec", "--interactive", &self.container, "psql", "--username=postgres", "--dbname", database, "-XAtq", "--set=ON_ERROR_STOP=1"], statements)
    }

    fn admitted(&self) -> BTreeSet<String> { listed(&self.cluster(), "rules").iter().map(|rule| text(rule, "value").to_owned()).collect() }

    fn pools(&self) -> BTreeMap<String, Option<u64>> { listed(&self.cluster(), "pools").iter().map(|pool| (text(pool, "user").to_owned(), pool["size"].as_u64())).collect() }
}

// --- [SUPPLIER]

#[derive(Clone, derive_more::Debug)]
struct Supplier {
    account: Arc<Shelf>,
    #[debug(skip)]
    authority: Arc<CertifiedIssuer<'static, KeyPair>>,
    hosts: Arc<nonpoison::Mutex<Vec<Host>>>,
    first: Host,
    turn: Arc<Mutex<()>>,
}

#[async_trait]
impl Cloud for Supplier {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let _turn = self.turn.lock().await;
        if request.uri().path() == "/" {
            return reply(StatusCode::OK, OPERATOR);
        }
        let hosts = if self.account.writes(&request) { self.hosts.lock().clone() } else { Vec::new() };
        let answer = self.account.answer(request).await;
        let followed = unblocked(move || hosts.iter().try_for_each(Host::follow)).await;
        followed.map_or_else(|error| reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()), |()| answer)
    }

    fn is_near(&self) -> bool { false }
}

impl Supplier {
    async fn open(network: &Network) -> Outcome<Self> {
        let account = Arc::new(Shelf::digitalocean(|objects| {
            let offered = json!({ "regions": [REGION], "versions": ["18", "19"], "layouts": [{ "num_nodes": 1, "sizes": [SIZE] }] });
            objects.publish("options", &json!({ "options": { "pg": offered }, "version_availability": { "pg": [] } }));
            objects.publish_rate("pg", SIZE, &[("cpu_type", "Shared"), ("vcpu", "1"), ("memory_gb", "1")], "ITEM_PER_HOUR", "0.02", "15");
            objects.publish("databases", &json!({ "region": REGION, "status": "online", "connection": { "port": PORT, "database": "defaultdb" } }));
        }));
        account.reset().await?;
        let authority = Arc::new(authority()?);
        let first = Host::start(&account, &OwnServer::start().await?, network, &authority)?;
        first.administer("postgres", "CREATE ROLE doadmin LOGIN CREATEDB CREATEROLE; CREATE DATABASE defaultdb OWNER doadmin;")?;
        let supplier = Self { account, authority, hosts: Arc::new(nonpoison::Mutex::new(vec![first.clone()])), first, turn: Arc::default() };
        supplier.trust(&supplier.authority);
        Ok(supplier)
    }

    fn trust(&self, authority: &CertifiedIssuer<'_, KeyPair>) { self.account.change(|objects| objects.publish("ca", &json!({ "certificate": BASE64_STANDARD.encode(authority.pem()) }))); }

    async fn back_up(&self, network: &Network) -> Outcome<Host> {
        let (contents, own) = (docker(&["exec", &self.first.container, "pg_dumpall", "--username=postgres"], "")?, OwnServer::start().await?);
        docker(&["exec", "--interactive", &own.container(), "psql", "--username=postgres", "--dbname=postgres", "--quiet", "--output=/dev/null"], &contents)?;
        let copy = Host::start(&self.account, &own, network, &self.authority)?;
        self.hosts.lock().push(copy.clone());
        let servers = self.servers();
        self.account.change(|objects| {
            objects.publish("databases", &json!({ "created_at": Timestamp::now() }));
            servers.keys().for_each(|server| objects.stock(&format!("{server}/backups/1"), &json!({ "created_at": TAKEN, "size_gigabytes": 1.5 })));
        });
        Ok(copy)
    }

    fn servers(&self) -> BTreeMap<String, Value> { self.account.change(|objects| objects.rows("databases").map(|(place, server)| (place.clone(), server.clone())).collect()) }
}

// --- [METRICS]

#[derive(Deserialize)]
struct Sampled {
    machines: BTreeMap<String, Vec<Reading>>,
}

#[derive(Debug, Deserialize)]
struct Reading {
    source: String,
    instance: Option<String>,
    sample: Option<IgnoredAny>,
    failure: Option<Value>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn listed<'cluster>(cluster: &'cluster Value, field: &str) -> &'cluster [Value] { cluster[field].as_array().map_or_default(Vec::as_slice) }

// --- [REQUESTS]

fn deletes_a_server(request: &Request<Bytes>) -> bool { *request.method() == Method::DELETE && matches!(request.uri().path().split('/').collect_vec()[..], [_, _, "databases", _]) }

fn grows_a_pool(account: &Shelf, request: &Request<Bytes>) -> bool {
    let size = |pool: &Value| pool["size"].as_u64();
    let asked = read::<Value>(request.body()).ok().as_ref().and_then(size);
    account.change(|objects| objects.get(request.uri().path().trim_start_matches("/v2/")).and_then(size)).is_some_and(|size| asked > Some(size))
}

// --- [PROGRAMS]

async fn measured<const MACHINES: usize>(shop: &Deployment<MACHINES>, source: &str) -> Outcome<BTreeSet<String>> {
    let (_, Sampled { machines }) = shop.engine(&["metrics", "production"]).answered().await?;
    let readings = machines.into_values().flatten().filter(|reading| reading.source == source);
    let measured = readings.map(|reading| match reading {
        Reading { instance: Some(database), sample: Some(_), failure: None, .. } => Ok(database),
        unmeasured => Err(format!("{unmeasured:?}").into()),
    });
    measured.collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn authority() -> Result<CertifiedIssuer<'static, KeyPair>, rcgen::Error> {
    let mut issuer = CertificateParams::default();
    issuer.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    issuer.distinguished_name.push(DnType::CommonName, "Supplier");
    CertifiedIssuer::self_signed(issuer, KeyPair::generate()?)
}

fn at_supplier<const MACHINES: usize>(booting: impl Future<Output = Outcome<Deployment<MACHINES>>>, run: impl AsyncFnOnce(&Deployment<MACHINES>, &Supplier, &Internet) -> Outcome) -> Outcome {
    let systems = Runtime::new()?;
    let (shop, supplier) = systems.block_on(async {
        let shop = booting.await?;
        let supplier = Supplier::open(&shop.network).await?;
        Outcome::Ok((shop, supplier))
    })?;
    shop.supplied(supplier.clone(), "DIGITALOCEAN_TOKEN", async |internet| run(&shop, &supplier, internet).await)
}

async fn managed<const MACHINES: usize>(purpose: &str, machines: [&str; MACHINES]) -> Outcome<Deployment<MACHINES>> { Deployment::over(Network::public()?, purpose, machines).await }

fn running(name: &str) -> App { client(name, ServiceEngine::Postgres).processes("serve", idle()) }

fn storing(name: &str) -> App { running(name).resources("db", postgres()) }

fn offered() -> digitalocean::Postgres { digitalocean::postgres(REGION, SIZE) }

fn rows<'app>(apps: impl IntoIterator<Item = &'app App>) -> Instance { instance(ResourceKind::Postgres, "rows").serves(apps).hosted(offered().admits(RANGE)) }

fn sources<const COUNT: usize>(machines: [&Machine; COUNT], range: &str) -> BTreeSet<String> { machines.iter().map(|machine| machine.address().to_string()).chain([range.to_owned()]).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ORDERS]

#[test]
fn a_database_ordered_at_a_supplier_waits_for_its_authority_and_admits_the_engine_while_it_works_and_each_machine_where_it_is_now() -> Outcome {
    const SEED: &str = r#"psql "$ZIRBANA_DB_URL" -X --set=ON_ERROR_STOP=1 --command='CREATE TABLE seeded AS SELECT 1 AS filled'"#;
    const FORMER: &str = "198.51.100.7";
    at_supplier(managed("managed-order", ["web", "spare"]), async |shop, supplier, _| {
        let ([web, spare], Supplier { first, account, .. }) = (&shop.machines, supplier);
        let store = storing("web").processes("fill", Process::new().entry(["sh", "-c", SEED]).run(ProcessRun::seed("db")));
        let declaring = |range: &str| shop.backend().apps(&store).environments(shop.production().instances(rows([&store]).hosted(offered().admits(range))));

        supplier.trust(&authority()?);
        shop.declare(&declaring(RANGE))?;
        let refused = shop.apply().await?;
        assert_eq!(ExitCode::try_from(refused.exit), Ok(ExitCode::DataErr), "an authority that did not sign the certificate of the server: {refused:?}");
        assert!(refused.failures().iter().any(|failure| failure.contains("instance:rows")), "nothing names the server: {refused:?}");
        assert_eq!(first.administer("postgres", "SELECT rolname FROM pg_roles WHERE rolname LIKE 'web%'")?, "", "logins at a server nobody vouches for");
        supplier.trust(&supplier.authority);
        for range in ["203.0.113.0/25", RANGE] {
            shop.deploy(&declaring(range)).await?;
            assert_eq!(first.admitted(), sources([web, spare], range), "each machine the app may run on and the declared range, and no engine after its work");
        }
        assert_eq!(supplier.servers().len(), 1, "the server that was refused serves once its authority is known");
        assert_eq!(measured(shop, "hosted-postgres").await?, ["web_db".to_owned()].into(), "the server is measured from outside its declared ranges");

        supplier.trust(&authority()?);
        let plan = shop.review().await?;
        assert!(plan.drift.differences.values().flatten().any(|field| field.name == "endpoint.authority"), "the supplier signs with another authority: {plan:?}");
        supplier.trust(&supplier.authority);

        // --- [ANOTHER_ADDRESS]

        let machine = async |operation: &str, on: &Machine| shop.engine(&["machine", operation, "production", &on.handle().address()]).text().await;
        let calling = async |on: &Machine| on.psql(store.address(), DIRECT, "SELECT host(inet_client_addr()), filled FROM seeded").await;
        let (left, other) = if web.newest(&store.address()).await?.is_some() { (web, spare) } else { (spare, web) };
        machine("drain", left).await?;
        assert_eq!(calling(other).await?, format!("{}|1", other.address()), "the copy that took over started without an apply, and reads what one seed filled");

        let (server, id) = ("instance:rows/runtime".parse::<Address>()?, left.handle().address().parse()?);
        let rules = [&*other.address().to_string(), FORMER, RANGE].map(|source| json!({ "type": "ip_addr", "value": source }));
        let place = supplier.servers().into_keys().exactly_one()?;
        account.change(|objects| objects.edit(&place, &json!({ "rules": rules })).is_some()).ok_or("the supplier has no server")?;
        first.follow()?;
        let recording = revise(&shop.store, &literal!(Name, "production"), |state| {
            let recorded = state.records.get_mut(&server).and_then(Record::outputs_mut).map(|outputs| &mut outputs.values);
            let Some(work::Outputs::HostedServer(serving)) = recorded else { return Err("the state has no server".into()) };
            let admitted = AdmittedMachine { sources: [FORMER.to_owned().into()].into(), .. };
            Ok(serving.details.machines.insert(id, admitted).ok_or("the record of the server leaves the machine out")?)
        })
        .await;
        drop(recording?);

        machine("return", left).await?;
        assert_eq!(first.admitted(), sources([web, spare], RANGE), "the present address is in and the former one out");
        machine("drain", other).await?;
        assert_eq!(calling(left).await?, format!("{}|1", left.address()), "the copy is back on the machine that returned");
        Ok(())
    })
}

#[test]
fn an_app_given_a_database_of_its_own_on_a_managed_cluster_leaves_the_one_it_read() -> Outcome {
    const CLUSTER: &str = "9cc10173-e9ea-4176-9dbc-a4cee4c4ff30";
    const CONNECTED: &str = "SELECT string_agg(rolname, ' ' ORDER BY rolname) FROM pg_roles WHERE rolname IN ('shop_db', 'desk_db') AND has_database_privilege(rolname, 'ledger', 'CONNECT')";
    const LEDGER: &str = "SET ROLE doadmin; CREATE ROLE ledger LOGIN; CREATE DATABASE ledger; REVOKE CONNECT ON DATABASE ledger FROM PUBLIC;";
    at_supplier(managed("managed-readers", ["web"]), async |shop, supplier, _| {
        let ([web], Supplier { first, account, .. }, db) = (&shop.machines, supplier, postgres());
        let apps = ["shop", "desk"].map(|name| running(name).resources("db", &db));
        let [store, desk] = &apps;
        first.administer("postgres", LEDGER)?;
        let everyone = json!([{ "type": "ip_addr", "value": "0.0.0.0/0" }]);
        account.change(|objects| objects.stock(&format!("databases/{CLUSTER}"), &json!({ "name": "ledgers", "version": "19", "size": SIZE, "num_nodes": 1, "rules": everyone })));
        first.follow()?;
        let entering = async |readers: &[&App], daemons: Option<Daemon>| -> Outcome<[String; 3]> {
            let ledgers = readers.iter().map(|reader| override_(*reader).resources("db", Binding::existing("ledger")));
            let server = instance(ResourceKind::Postgres, "rows").serves(&apps).existing(CLUSTER).hosted(offered());
            shop.deploy(&shop.backend().apps(&apps).environments(shop.production().instances(server).overrides(ledgers).daemons(daemons))).await?;
            let reading = async |app: &App| web.psql(app.address(), DIRECT, "SELECT current_database()").await;
            Ok([first.administer("postgres", CONNECTED)?, reading(store).await?, reading(desk).await?])
        };
        let authority = format!("/etc/ssl/authorities/{}.rows.pem", shop.project);
        let audit = idle_daemon("audit").user("nobody").env("TRUST", store.select(&db).authority());
        assert_eq!(entering(&[store, desk], Some(audit)).await?, ["desk_db shop_db", "ledger", "ledger"], "two apps read one database");
        assert_eq!(web.exec(&["stat", "-c", "%U %a", &authority])?, "root 644", "a daemon trusts the server by a file of its own");
        assert_eq!(entering(&[desk], None).await?, ["desk_db", "shop_db", "ledger"], "one of them got a database of its own");
        Ok(web.exec(&["test", "!", "-e", &authority]).map(drop)?)
    })
}

// --- [RESTORES]

#[test]
fn queues_commit_with_their_app_and_a_restore_waits_for_a_yes_to_the_jobs_a_partner_got_since_and_orders_one_server_however_often_its_plan_is_applied() -> Outcome {
    at_supplier(managed("managed-restore", ["web"]), async |shop, supplier, internet| {
        let ([web], Supplier { first, .. }, [orders, answers]) = (&shop.machines, supplier, ["orders", "answers"].map(|name| queue(name).keep("3d")));
        let store = storing("web").resources("outgoing", &orders).resources("incoming", receive(&answers));
        let mail = storing("mail").resources("outgoing", &answers).resources("incoming", receive(&orders));
        let till = running("till").resources("outgoing", &answers);
        let servers = [rows([&store]).hosted(offered().admits([RANGE, "runner"])).major(19), instance(ResourceKind::Postgres, "office").serves(&mail)];
        shop.deploy(&shop.backend().apps([&store, &mail, &till]).environments(shop.production().instances(servers))).await?;
        let query = async |statement: &str| web.psql(store.address(), DIRECT, statement).await;
        query("CREATE TABLE kept (word text)").await?;
        for (word, ending) in [("archived", "COMMIT"), ("dropped", "ROLLBACK")] {
            let selling = format!("BEGIN; INSERT INTO kept VALUES ('{word}'); SELECT jobs.send('orders', to_json('{word}'::text)); {ending}");
            web.psql(store.address(), POOLED, &selling).await?;
        }
        web.psql(mail.address(), POOLED, "SELECT jobs.send('answers', to_json('posted'::text))").await?;
        web.psql(till.address(), "$ZIRBANA_OUTGOING_POOL_URL", "SELECT jobs.send('answers', to_json('counted'::text))").await?;
        for (receiver, queue, expected) in [(&mail, "orders", "archived"), (&store, "answers", "counted,posted")] {
            let stored = format!("SELECT string_agg(message #>> '{{}}', ',' ORDER BY message #>> '{{}}') FROM jobs.job WHERE queue = '{queue}'");
            settles(async || web.psql(receiver.address(), DIRECT, &stored).await, expected, queue).await?;
            let leasing = format!("SELECT count(*) FROM jobs.lease('{queue}', ARRAY(SELECT uuidv7() FROM generate_series(1, 10)), 5, '1 min', NULL)");
            assert_eq!(web.psql(receiver.address(), POOLED, &leasing).await?, expected.split(',').count().to_string(), "jobs of {queue} that a worker leases");
        }
        assert_eq!(measured(shop, "queue").await?, ["mail_db", "web_db"].map(str::to_owned).into(), "queues that are measured on the machine and at the supplier");
        let standing = (first.pools(), &sources([web], RANGE) | &[OPERATOR.to_owned()].into());
        shop.converge().await?;
        assert_eq!(
            (first.pools(), first.admitted()),
            standing,
            "another apply leaves the pools of the app and of the sender as they are, and lets in who is declared: the machine, the range and the runner"
        );

        // --- [RESTORE]

        let login = async || query("SELECT session_user").await;
        let (archived, mut lost) = (login().await?, web.inside(store.address(), "printenv ZIRBANA_DB_URL").await?.parse::<Url>()?);
        first.administer("postgres", "CREATE DATABASE discarded OWNER doadmin")?;
        let copy = supplier.back_up(&shop.network).await?;
        first.administer("postgres", "DROP DATABASE discarded")?;
        query("INSERT INTO kept VALUES ('later')").await?;
        shop.rotate(&["app:web/database:db", "--apply"]).text().await?;
        let rotated = login().await?;
        assert_ne!(rotated, archived, "the rotation gave the app another login");
        web.psql(store.address(), POOLED, "SELECT jobs.send('orders', to_json('paid'::text))").await?;
        settles(async || web.psql(mail.address(), DIRECT, "SELECT count(*) FROM jobs.job WHERE queue = 'orders'").await, "2", "jobs of the partner, one of them after the backup").await?;

        let restore = ["backup", "restore", "production", "rows", TAKEN];
        let serving = async || query("SELECT host(inet_server_addr()), string_agg(word, ',' ORDER BY word) FROM kept").await;
        let former = serving().await?;
        internet.written();
        shop.saved(&restore).await?;
        assert_eq!(internet.written(), 0, "a plan changes nothing at the supplier");
        let refused = shop.replay().refused(ExitCode::DataErr).await?;
        assert!(refused.contains("--unsent orders"), "the partner holds a job that the backup never sent: {refused}");
        assert_eq!(serving().await?, former, "no app learns the address of a copy that was refused");
        shop.saved(&[&restore[..], &["--unsent", "orders"]].concat()).await?;
        let restored = shop.replay().recorded::<Restored>().await?;
        let ordered = supplier.servers();
        let again = shop.replay().recorded::<Restored>().await?;
        assert_eq!(supplier.servers(), ordered, "the same plan orders again: {again}");
        let served = [&restored, &again].map(|restored| [&restored.former, &restored.server].map(|server| format!("databases/{}", server.identity.id)));
        assert_eq!(served.each_ref().map(|served| served.iter().collect_vec()), [(); 2].map(|()| ordered.keys().collect_vec()), "the copy that was refused serves once somebody accepts the job");
        let taken = ordered.values().map(|server| server["backup_restore"]["backup_created_at"].as_str()).collect_vec();
        assert_eq!(taken, [None, Some(TAKEN)], "the backup that each server was ordered from");
        assert_eq!(restored.returned_databases, BTreeSet::from(["discarded".to_owned()]), "what the team had deleted since the backup: {restored}");

        assert_eq!(serving().await?, format!("{}|archived", copy.address), "the server the app signs in at, and what it reads there");
        assert_eq!(first.administer("web_db", "SELECT string_agg(word, ',' ORDER BY word) FROM kept")?, "archived,later", "the former server stands with what came after the backup");
        lost.set_host(Some(&copy.address))?;
        let refused = web.psql(store.address(), lost.as_str(), "SELECT 1").await;
        assert_matches!(refused, Err(reason) if reason.to_string().contains("password authentication failed"), "the supplier brought back the password that a rotation had ended");
        assert_eq!(first.administer("postgres", &format!("SELECT rolcanlogin FROM pg_roles WHERE rolname = '{rotated}'"))?, "f", "no login of the app opens the server it has left");
        let recorded = shop.state().await?.served_share("web_db").map(|share| share.endpoint.host.to_string());
        assert_eq!(recorded, Some(copy.address), "a copy that starts later signs in at the server the app was moved to");
        Ok(())
    })
}

// --- [SANITIZED_COPIES]

#[test]
fn a_database_is_sanitized_on_a_copy_that_goes_although_its_leader_stopped_beside_it_and_its_supplier_kept_it_once_also_without_a_machine() -> Outcome {
    const ORIGINAL: &str = "ada@shop.example";
    let systems = Runtime::new()?;
    let (shop, stored) = systems.block_on(async { managed("managed-sanitized", ["web"]).await?.with_shared_state().await?.with_archives().await })?;
    at_supplier(ready(Ok(shop)), async |shop, supplier, internet| {
        let ([web], Supplier { first, .. }, policy) = (&shop.machines, supplier, backups(bucket_of(&stored)));
        shop.write("sanitize/customers.sql", "UPDATE customers SET email = 'somebody';")?;
        let customers = running("web").resources("db", postgres().copies(PostgresCopies::new().sanitize("sanitize")));
        let serving = |production: Environment| shop.backend().apps(&customers).environments(production.instances(rows([&customers])));
        shop.deploy(&serving(shop.production())).await?;
        web.psql(customers.address(), DIRECT, &format!("CREATE TABLE customers AS SELECT '{ORIGINAL}' AS email")).await?;
        let original = supplier.servers();
        let is_named = async || Outcome::Ok(shop.state().await?.record(&"operation/instance:rows".parse()?).is_some());

        // --- [LEADER]

        supplier.back_up(&shop.network).await?;
        shop.install_controller(web).await?;
        shop.deploy(&serving(shop.production().backup(policy.clone().sanitized(BackupSchedule::new("1d", "30d"))))).await?;
        let made = async || Outcome::Ok(shop.answer::<Backups>(&["backup", "list", "production", "--sanitized"]).await?.archives().count());
        shop.until(WITHIN, async || Ok(supplier.servers()), |servers| servers.len() == 2).await?;
        let silent = supplier.turn.lock().await;
        shop.stop_controller(web, || drop(silent)).await?;
        assert_eq!(made().await?, 0, "the leader ended before the copy was archived\n{}", shop.controller_journals());
        web.exec(&["systemctl", "start", &shop.controller_unit()])?;
        let left = async || Outcome::Ok((made().await?, supplier.servers(), is_named().await?));
        shop.until(2 * WITHIN, left, |(made, servers, is_named)| (*made, servers, *is_named) == (1, &original, false)).await?;
        shop.stop_controller(web, || ()).await?;

        // --- [WITHOUT_A_MACHINE]

        let (copy, elsewhere) = (supplier.back_up(&Network::open("bridge")?).await?, cluster("main", kubernetes().egress(RANGE)));
        shop.declare(&serving(environment("production").place(place(&customers).on(&elsewhere)).clusters(elsewhere).backup(policy)))?;
        let engine = format!("unix://{}", engine_socket()?.display());
        let sanitize = async || shop.engine(&["backup", "create", "production", "--sanitized"]).env("DOCKER_HOST", &engine).answered::<CreatedArchives>().await;
        let (exit, kept) = internet.losing_those(deletes_a_server, &Fault::LostRequest.at(0), Loss::Denied, sanitize()).await?;
        assert_eq!((exit, kept.archives.len(), kept.copies.len(), kept.failures.len()), (ExitCode::NoPerm, 1, 0, 1), "the archive counts although its copy stays: {kept:?}");
        assert_eq!((supplier.servers().len(), is_named().await?), (2, true), "the supplier refused to delete the copy, and the state names what is still paid for");
        assert_eq!(copy.admitted(), first.admitted(), "the copy lets in whom its server lets in, and no engine after its work");
        let (exit, made) = sanitize().await?;
        assert_eq!((exit, made.archives.len(), made.copies.len()), (ExitCode::Ok, 1, 1), "the next run ends the former copy, and its own: {made:?}");
        assert_eq!((supplier.servers(), is_named().await?), (original, false), "nothing is left of either copy, at the supplier or in the state");
        assert_eq!([first, &copy].try_map(|server| server.administer("web_db", "SELECT email FROM customers"))?, [ORIGINAL, "somebody"], "rows change on the copy alone");
        Ok(())
    })
}

// --- [LOGINS]

#[test]
fn a_backend_reaches_a_database_at_a_supplier_from_its_own_machine_also_after_a_restore_and_until_its_access_is_revoked() -> Outcome {
    at_supplier(managed("managed-granted", ["web", "desk"]), async |shop, supplier, _| {
        let ([web, desk], Supplier { first, .. }, db) = (&shop.machines, supplier, postgres());
        let [studio, caller] = ["studio", "shop"].map(|name| running(name).resources("db", &db));
        let (borrower, lent) = (shop.beside(desk, "borrower")?, studio.select(&db));
        let production = environment("production").machines(web).instances(rows([&studio])).grants(grant(&lent, borrower.environment()).access(Access::Write));
        shop.deploy(&shop.backend().apps(&studio).environments(production)).await?;
        let sizes = |server: &Host| server.pools().into_values().collect_vec();
        let alone = sizes(first);
        assert_eq!(first.admitted(), sources([web], RANGE), "before anybody asked for the database");

        let borrowing = |[contract]: &[String; 1]| {
            let bound = override_(&caller).resources("db", granted::database(contract));
            borrower.backend().apps(&caller).environments(borrower.production().overrides(bound))
        };
        borrower.obtains(shop, [shop.lends(lent.address()?)], borrowing).await?;
        assert_eq!(first.admitted(), sources([web, desk], RANGE), "the machines of both backends");
        let query = async |url: &str, statement: &str| borrower.docker.psql(caller.address(), url, statement).await;
        let signed_in = async || {
            let [user, pooled] = [query(DIRECT, "SELECT current_user").await?, query(POOLED, "SELECT current_user").await?];
            assert_eq!(user, pooled, "who signs in at the server and at its pooler");
            Outcome::Ok(user)
        };
        let former = signed_in().await?;
        assert_eq!(query(DIRECT, "SELECT host(inet_client_addr())").await?, desk.address().to_string(), "where the app of the other backend calls from");

        let copy = supplier.back_up(&shop.network).await?;
        let restore = ["backup", "restore", "production", "rows", TAKEN];
        let previewed = shop.engine(&restore).text().await?;
        assert!(previewed.contains(&borrower.environment()), "who else the restore concerns: {previewed}");
        shop.engine(&restore).arg("--apply").text().await?;
        let can_login = |server: &Host, user: &str| server.administer("postgres", &format!("SELECT count(*) FROM pg_roles WHERE rolname = '{user}' AND rolcanlogin"));
        assert_eq!(can_login(first, &former)?, "1", "a backend that has not applied since keeps its login at the server it uses");
        borrower.converge().await?;
        let (given, user) = (borrower.docker.inside(caller.address(), "printenv ZIRBANA_DB_URL ZIRBANA_DB_POOL_URL").await?, signed_in().await?);
        assert_eq!(given.matches(&format!("@{}:", copy.address)).count(), 2, "the server and the pool a backend gets after the restore: {given}");
        assert_ne!(user, former, "the former login has its pool at the former server");
        shop.converge().await?;
        assert_eq!([first, &copy].try_map(|server| can_login(server, &former))?, ["0"; 2], "the former login ends on both servers once its backend uses the next one");
        let owner = web.psql(studio.address(), DIRECT, "SELECT current_user").await?;
        assert_ne!(owner, user, "each backend has a login of its own");

        shop.engine(&["grant", "revoke", "production", &lent.address()?, &borrower.environment(), "--apply"]).text().await?;
        let ended = async |when: &str| -> Outcome {
            for url in given.lines() {
                assert_matches!(query(url, "SELECT 1").await, Err(_), "{when}, the login still gets in at {url}");
            }
            assert_eq!((can_login(&copy, &user)?.as_str(), copy.pools().contains_key(&user)), ("0", false), "{when}, the login or its pool stands at the server");
            Ok(())
        };
        ended("after the revocation").await?;
        shop.converge().await?;
        ended("after an apply that still states the grant").await?;
        assert_eq!((copy.admitted(), sizes(&copy)), (sources([web], RANGE), alone), "the server admits the machine of its own backend alone, whose pool has its connections back");
        assert_eq!(web.psql(studio.address(), DIRECT, "SELECT current_user").await?, owner, "the app of the backend that lent the database goes on");
        Ok(())
    })
}

#[test]
fn the_pool_of_a_login_goes_to_its_successor_and_back_although_the_supplier_refuses_once_and_apps_share_its_connections_as_they_come_and_go() -> Outcome {
    at_supplier(managed("managed-pools", ["web"]), async |shop, supplier, internet| {
        let ([web], Supplier { first, account, .. }, [store, desk]) = (&shop.machines, supplier, ["web", "shop"].map(storing));
        let declaring = |apps: &[&App]| shop.backend().apps(apps.iter().copied()).environments(shop.production().instances(rows(apps.iter().copied())));
        let signed_in = async |app: &App| web.psql(app.address(), POOLED, "SELECT session_user").await;
        let refused_once = async |options: &[&str]| -> Outcome {
            let (point, account) = (Fault::LostRequest.at(0), Arc::clone(account));
            let told = internet.losing_those(move |request| grows_a_pool(&account, request), &point, Loss::Denied, shop.rotate(options).refused(ExitCode::NoPerm)).await?;
            Ok(point.is_reached().ok_or_else(|| format!("nobody asked the supplier for a larger pool: {told}"))?)
        };
        shop.deploy(&declaring(&[&store])).await?;
        let (former, alone) = (signed_in(&store).await?, first.pools());
        assert_eq!(alone.keys().collect_vec(), [&former]);

        let (begin, withdraw) = (["app:web/database:db", "--apply"], ["--withdraw", "--apply"]);
        web.killed(&mut shop.rotate(&begin), &Fault::CrashAfter.at(0), creates_a_component).await?;
        assert_eq!((first.pools().len(), &signed_in(&store).await?), (2, &former), "each login has a pool while a program can hold either");
        refused_once(&withdraw).await?;
        shop.rotate(&withdraw).text().await?;
        assert_eq!((&signed_in(&store).await?, &first.pools()), (&former, &alone), "after a rotation that was given up");

        let ended = web.inside(store.address(), "printenv ZIRBANA_DB_URL ZIRBANA_DB_POOL_URL").await?;
        refused_once(&begin).await?;
        shop.rotate(&["--apply"]).text().await?;
        let current = signed_in(&store).await?;
        assert_ne!(current, former);
        let alone = alone.into_values().map(|size| (current.clone(), size)).collect::<BTreeMap<_, _>>();
        assert_eq!(first.pools(), alone, "the pool keeps its size and changes its login");
        assert_eq!(web.psql(store.address(), DIRECT, "SELECT session_user").await?, current);
        for url in ended.lines() {
            assert_matches!(web.psql(store.address(), url, "SELECT 1").await, Err(_), "the former login still gets in at {url}");
        }

        shop.declare(&declaring(&[&store, &desk]))?;
        let refused = shop.engine(&["apply", "production", &desk.address()]).refused(ExitCode::DataErr).await?;
        assert_eq!(first.pools(), alone, "an apply of one app takes nothing from another: {refused}");
        shop.converge().await?;
        let shared = first.pools();
        assert_eq!(shared.keys().cloned().collect::<BTreeSet<_>>(), BTreeSet::from([signed_in(&store).await?, signed_in(&desk).await?]), "each app has a pool of its own");
        assert!(shared.get(&current) < alone.get(&current), "web gives connections to shop: {alone:?}, then {shared:?}");
        shop.deploy(&declaring(&[&store])).await?;
        let left = first.pools();
        assert!(left.len() == 1 && left.get(&current) > shared.get(&current), "web gets the connections of shop back: {shared:?}, then {left:?}");
        assert_eq!(signed_in(&store).await?, current);
        Ok(())
    })
}
