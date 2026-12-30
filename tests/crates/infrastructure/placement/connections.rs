use core::net::{Ipv4Addr, Ipv6Addr};
use core::{assert_matches, num::NonZero};
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use proptest::prelude::{ProptestConfig, prop_assert, prop_assert_eq};
use proptest::property_test;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use url::{Host, Url};
use zirbana::app::App;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::{Address, ProcessReference, Segment};
use zirbana::values::View;
use zirbana::{resource::Request, resource::queue::Role};
use zirbana_placement::connection::{Binding, Bindings, Credential, DatabaseEndpoint, Endpoint, Servers, Serving};
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{Instance, NativeNames, ServicePlacement, resource_name};
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_placement_tests::{Backend, backends, observed, solved};
use zirbana_postgres::connection::{NamedPool, Pool, Tls};
use zirbana_project_tests::decode;
use zirbana_reachability::networks::Attachment;
use zirbana_reachability::paths::{self, Socket, Transport, Trust};
use zirbana_service_manager::supervision::Manager;

use crate::{DB, Failure, app, names::recorded_names, production, sending_database, services::deliveries, target, web_app};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Login {
    server: Option<Address>,
    resource: Address,
    principal: Address,
}

struct ServiceRecords {
    secrets: BTreeMap<Name, Vec<(String, SecretString)>>,
    ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    proxy: Name,
    objects: Endpoint,
    databases: Endpoint,
}

impl ServiceRecords {
    fn new<P>(instances: &[Instance<P>]) -> Result<Self, Failure> {
        let secret = |instance: &Name, login: String| (login.clone(), SecretString::from(format!("{instance}/{login}")));
        let secrets = instances.iter().map(|instance| (instance.name.clone(), logins(instance).map(|(login, _)| secret(&instance.name, login)).collect()));
        let ports = [(5432, 40_001), (6432, 40_002), (6379, 40_003), (8333, 40_004)].into_iter().filter_map(|(inside, published)| Some((NonZero::new(inside)?, NonZero::new(published)?)));
        let objects = Endpoint::Bucket(zirbana_object_storage::Endpoint::cloudflare("https://objects.example"));
        Ok(Self { secrets: secrets.collect(), ports: ports.collect(), proxy: "proxy".parse()?, objects, databases: Endpoint::Database(hosted("databases.example", 5432)) })
    }

    fn servers<P: ServicePlacement>(&self, document: &Document, instances: &[Instance<P>], binding: &paths::Binding<Name>) -> Servers<'_> {
        let services = instances.iter().filter_map(|instance| {
            let is_bucket = instance.category == ServiceKind::Resource(ResourceKind::Bucket);
            let credential = |secret| if is_bucket { Credential::Key { id: secret, secret } } else { Credential::Password(secret) };
            let credentials = self.secrets.get(&instance.name)?.iter().map(|(login, secret)| (login.as_str(), credential(secret))).collect();
            let endpoint = match instance.hosting.provider() {
                Some(_) => Some(if is_bucket { &self.objects } else { &self.databases }.clone()),
                None => Endpoint::new(instance.category, &instance.listener(binding.clone(), Some(&self.proxy), &self.ports, str::to_owned)?.endpoints()),
            };
            Some((instance.name.clone(), Serving { endpoint, credentials }))
        });
        Servers { services: services.collect(), workloads: workloads(document, binding).collect(), .. }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn listening(host: &str, port: u16) -> (Host<String>, NonZero<u16>) { (Host::Domain(host.to_owned()), NonZero::new(port).unwrap_or(NonZero::<u16>::MIN)) }

fn hosted(host: &str, port: u16) -> DatabaseEndpoint {
    let (host, port) = listening(host, port);
    DatabaseEndpoint { host, port, tls: Tls::Require, pool: None }
}

fn workloads<'document>(document: &'document Document, binding: &paths::Binding<Name>) -> impl Iterator<Item = (Address, paths::Endpoint)> + use<'document> {
    let is_local = matches!(binding, paths::Binding::Loopback);
    let processes = document.apps.iter().flat_map(|app| app.processes().map(move |(name, process)| (app, ProcessReference { app: app.id.clone(), process: name.clone() }, process)));
    processes.filter_map(move |(app, reference, process)| {
        let host = if is_local { Host::Ipv4(Ipv4Addr::LOCALHOST) } else { Host::Domain(reference.hostname().to_string()) };
        Some((Address::from(&reference), paths::Endpoint { transport: Transport::Plain, server_name: None, socket: Some(Socket { host, port: app.serving_port(process)? }) }))
    })
}

fn on_bridge() -> paths::Binding<Name> { paths::Binding::Bridge { projects: BTreeSet::new() } }

fn read(document: &Document, app: &App, instances: &[Instance<impl ServicePlacement>], servers: &Servers<'_>) -> Result<BTreeMap<String, String>, Failure> {
    let values = Bindings::new(instances).connect(View { document, environment: None }, app, servers).map_err(Failure::Bindings)?;
    Ok(values.into_iter().map(|(variable, value)| (variable.to_string(), value.expose_secret().to_owned())).collect())
}

fn logins<P>(instance: &Instance<P>) -> impl Iterator<Item = (String, Login)> {
    instance.shares.iter().flat_map(move |share| {
        let senders = share.kind.senders().map(|(sender, _)| (resource_name(sender, ServiceKind::Resource(ResourceKind::Postgres)), sender));
        let owned = [share.native_name.clone(), format!("{}_read", share.native_name)].map(|login| (login, &share.owner));
        senders.chain(owned).map(move |(login, holder)| (login, Login { server: instance.declared.as_ref().map(Address::from), resource: share.owner.clone(), principal: holder.clone() }))
    })
}

fn expected_login(Backend { document, environment }: &Backend, reader: &App, key: &Key, request: &Request) -> Result<Login, Failure> {
    let home = match (request.queue_role(), sending_database(reader)) {
        (Some(Role::Sender), None) => document.apps.iter().find(|app| app.resources.values().any(|held| matches!(held, Request::Receive(_)))).ok_or(Failure::Missing("receiver"))?,
        _ => reader,
    };
    let shares = |app: &&App| app.id == home.id || app.resources.values().any(|held| held == request && matches!(held, Request::Bucket(bucket) if bucket.name.is_some()));
    let consumers = document.apps.iter().filter(shares).map(|app| Address::from(&app.id)).collect::<Vec<_>>();
    let is_open = |instance: &&zirbana::hosting::Instance| instance.serves.as_ref().is_none_or(|served| consumers.iter().any(|app| served.contains(app)));
    let server = environment.instances.iter().filter(is_open).find(|instance| ServiceKind::from(instance.service) == ServiceKind::from(request).server());
    let queue = |app: &App| Address::from(&app.id).child(Segment::Queue(key.into()));
    let resource = match (request.queue_role(), sending_database(home)) {
        (Some(_), database) => database.unwrap_or_else(|| queue(home)),
        (None, _) => request.address(&reader.id, key),
    };
    let principal = if home.id == reader.id { resource.clone() } else { queue(reader) };
    Ok(Login { server: server.map(|instance| Address::from(&instance.id)), resource, principal })
}

fn studio() -> Result<(Document, Vec<Instance>, ServiceRecords), Failure> {
    let shop = r#""db":{"postgres":{}},"files":{"bucket":{}},"sessions":{"cache":{}},"events":{"stream":{}},"mail":{"queue":{"name":"mail"}},"desk":{"process":"app:desk/process:web"}"#;
    let apps = [
        web_app("shop", shop, "{}"),
        web_app("desk", r#""db":{"postgres":{}},"mail":{"receive":{"queue":{"name":"mail"}}}"#, r#"{"port":8080}"#),
        web_app("blog", r#""mail":{"queue":{"name":"mail"}}"#, "{}"),
    ];
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(",")))?;
    let instances = Intent::local(&document, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?.resources.instances;
    let records = ServiceRecords::new(&instances)?;
    Ok((document, instances, records))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CREDENTIALS]

#[test]
fn a_database_without_the_requested_outbox_cannot_supply_a_sender() -> Result<(), Failure> {
    let prior = decode(&production(&[app("shop", DB)], ""))?;
    let held = Intent::local(&prior, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?.resources;
    let (document, ..) = studio()?;
    let shop = document.apps.first().ok_or(Failure::Missing("shop"))?;
    let (key, request) = shop.resources.iter().find(|(_, request)| request.queue_role() == Some(Role::Sender)).ok_or(Failure::Missing("queue"))?;
    let queue = request.address(&shop.id, key);
    assert_matches!(Bindings::new(&held.instances).get(View { document: &document, environment: None }, shop, key), Err(PlanError::Unbound { owner }) if owner == queue);
    Ok(())
}

#[test]
fn renamed_direct_sender_keeps_its_rotated_login() -> Result<(), Failure> {
    let (mut document, instances, records) = studio()?;
    let sender = document.apps.last().ok_or(Failure::Missing("blog"))?;
    let key = sender.resources.keys().next().ok_or(Failure::Missing("queue"))?.clone();
    let former = Address::from(&sender.id).child(Segment::Queue((&key).into()));
    let role = resource_name(&former, ServiceKind::Resource(ResourceKind::Postgres));
    let password = SecretString::from("replacement");
    let mut servers = records.servers(&document, &instances, &paths::Binding::Loopback);
    let login = servers.services.values_mut().find_map(|server| server.credentials.get_mut(role.as_str())).ok_or(Failure::Missing("sender login"))?;
    *login = Credential::Login { user: "successor", password: &password };
    let before = read(&document, sender, &instances, &servers)?;
    let blog = document.apps.last_mut().ok_or(Failure::Missing("blog"))?;
    blog.options.aliases.push((&blog.id).into());
    blog.id = "app:journal".parse()?;
    let renames = document.renames(None);
    let native = recorded_names(&instances, |owner| renames.current(owner));
    let after = Intent::local(&document, Manager::LOCAL, &native).map_err(PlanError::Refused)?.resources;
    let journal = document.apps.last().ok_or(Failure::Missing("journal"))?;
    let owner = Address::from(&journal.id).child(Segment::Queue((&key).into()));
    let binding = Bindings::new(&after.instances).get(View { document: &document, environment: None }, journal, &key)?;
    assert_matches!(binding, Some(Binding::Service(bound)) if bound.principal == &owner && bound.login == role);
    assert_eq!(read(&document, journal, &after.instances, &servers)?, before);
    Ok(())
}

#[test]
fn a_request_bound_to_an_endpoint_starts_no_server_and_leaves_its_variables_to_the_program() -> Result<(), Failure> {
    let binding = r#"{"app":"app:shop","resources":{"db":{"endpoint":{"owner":"studio/staging","fields":{"url":{"secret":{"name":"STAGING_DB"}}}}}}}"#;
    let shop = web_app("shop", r#""db":{"postgres":{"structure":"sql"}},"sessions":{"cache":{}}"#, "{}");
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{shop}],"local":{{"overrides":[{binding}]}}}}"#))?;
    let instances = Intent::local(&document, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?.resources.instances;
    let shop = document.apps.first().ok_or(Failure::Missing("shop"))?;
    let records = ServiceRecords::new(&instances)?;
    let connected = read(&document, shop, &instances, &records.servers(&document, &instances, &paths::Binding::Loopback))?;
    let connected = connected.keys().map(|variable| variable.split('_').take(2).collect::<Vec<_>>().join("_")).collect::<BTreeSet<_>>();
    let served = instances.iter().map(|instance| instance.category).collect::<Vec<_>>();
    assert_eq!((served, connected), (vec![ServiceKind::Resource(ResourceKind::Cache)], BTreeSet::from(["ZIRBANA_SESSIONS".to_owned()])));
    let db = shop.resources.keys().next().ok_or(Failure::Missing("db"))?;
    assert_matches!(Bindings::new(&instances).get(View { document: &document, environment: None }, shop, db)?, Some(Binding::Endpoint(endpoint)) if endpoint.owner.to_string() == "studio/staging");
    Ok(())
}

#[property_test]
fn app_credentials_identify_the_expected_resource_and_principal(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    let instances = solved(document, environment, observed(environment))?.resources.instances;
    let records = ServiceRecords::new(&instances)?;
    let servers = records.servers(document, &instances, &on_bridge());
    let secrets = instances.iter().flat_map(|instance| logins(instance).map(move |(login, reached)| (format!("{}/{login}", instance.name), reached)));
    let called = document.apps.iter().flat_map(|app| app.resources.values()).filter_map(Request::try_as_process_ref);
    let called = called.map(|process| (process.hostname().to_string(), Login { server: None, resource: process.into(), principal: process.into() }));
    let holders = secrets.chain(called).collect::<BTreeMap<_, _>>();
    let holder = |value: &str| holders.get(value).or_else(|| holders.get(&Url::parse(value).ok()?.password()?.replace("%2F", "/")));
    let bindings = Bindings::new(&instances);
    for app in &document.apps {
        let values = read(document, app, &instances, &servers)?;
        for (key, need, binding) in bindings.resolve(View { document, environment: Some(environment) }, app) {
            let got = need.fields.iter().filter_map(|field| holder(values.get(&field.variable.to_string())?)).collect::<BTreeSet<_>>();
            let want = expected_login(&backend, app, key, need.request)?;
            let principal = match binding? {
                Binding::Service(bound) => bound.principal,
                Binding::Process(process) => &Address::from(process),
                Binding::Endpoint(_) | Binding::Granted(_) => return Err(Failure::Missing("server of this backend").into()),
            };
            prop_assert_eq!((got, principal), (BTreeSet::from([&want]), &want.principal), "whose credentials {} of {} holds", key, app.id);
        }
    }
    prop_assert!(instances.iter().all(|instance| instance.declared.is_some() || instance.shares.len() < 2), "resources share a server nobody declared: {:?}", instances);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn machine_connections_cover_all_remote_servers(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    let placement = solved(document, environment, observed(environment))?;
    let mut crossed = BTreeMap::<_, BTreeSet<_>>::new();
    for app in &document.apps {
        let used = app.resources.iter().map(|(key, request)| Ok(expected_login(&backend, app, key, request)?.resource)).collect::<Result<BTreeSet<_>, Failure>>()?;
        let servers = placement.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| used.contains(&share.owner)));
        for (server, on) in servers.flat_map(|instance| instance.hosting.machines().map(|on| (&instance.name, on))) {
            let runs = placement.processes.iter().filter(|run| run.process.app == app.id).flat_map(|run| run.on.hosts());
            runs.filter(|source| *source != on).for_each(|source| _ = crossed.entry([source, on]).or_default().insert(server));
        }
    }
    let deliveries = deliveries(&backend);
    let homes = deliveries.iter().filter(|(.., senders)| senders.is_some()).map(|(home, message, _)| (message, home)).collect::<BTreeMap<_, _>>();
    let serving = |owner: &Address| {
        let servers = placement.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| share.owner == *owner));
        servers.flat_map(|instance| instance.hosting.machines().map(move |on| (&instance.name, on))).collect::<Vec<_>>()
    };
    let forwarded = deliveries.iter().filter(|(.., senders)| senders.is_none()).filter_map(|(database, message, _)| Some((serving(database), serving(homes.get(message)?))));
    for ((_, source), (server, on)) in forwarded.flat_map(|(relaying, receiving)| relaying.into_iter().cartesian_product(receiving)).filter(|((_, source), (_, on))| source != on) {
        crossed.entry([source, on]).or_default().insert(server);
    }
    prop_assert_eq!(placement.connections(), crossed);
}

// --- [ADDRESSES]

#[test]
fn loopback_bindings_supply_all_requested_variables() -> Result<(), Failure> {
    let (document, instances, records) = studio()?;
    let servers = records.servers(&document, &instances, &paths::Binding::Loopback);
    let values = |app: usize| read(&document, document.apps.get(app).ok_or(Failure::Missing("app"))?, &instances, &servers);
    let want = [
        ("DB_HOST", "127.0.0.1"),
        ("DB_PORT", "40001"),
        ("DB_USER", "shop_db"),
        ("DB_PASSWORD", "main-app-shop-db/shop_db"),
        ("DB_DATABASE", "shop_db"),
        ("DB_URL", "postgresql://shop_db:main-app-shop-db%2Fshop_db@127.0.0.1:40001/shop_db?sslmode=disable"),
        ("DB_POOL_URL", "postgresql://shop_db:main-app-shop-db%2Fshop_db@127.0.0.1:40002/shop_db?sslmode=disable"),
        ("DB_READ_URL", "postgresql://shop_db_read:main-app-shop-db%2Fshop_db_read@127.0.0.1:40001/shop_db?sslmode=disable"),
        ("DB_TLS", "false"),
        ("FILES_ENDPOINT", "http://127.0.0.1:40004"),
        ("FILES_REGION", "us-east-1"),
        ("FILES_BUCKET", "shop-files"),
        ("FILES_ACCESS_KEY_ID", "bucket-app-shop-files/shop-files"),
        ("FILES_SECRET_ACCESS_KEY", "bucket-app-shop-files/shop-files"),
        ("FILES_FORCE_PATH_STYLE", "true"),
        ("FILES_REQUEST_CHECKSUM_CALCULATION", "WHEN_REQUIRED"),
        ("FILES_TLS", "false"),
        ("SESSIONS_HOST", "127.0.0.1"),
        ("SESSIONS_PORT", "40003"),
        ("SESSIONS_USER", "shop_sessions"),
        ("SESSIONS_PASSWORD", "cache-app-shop-sessions/shop_sessions"),
        ("SESSIONS_PREFIX", "shop_sessions:"),
        ("SESSIONS_URL", "redis://shop_sessions:cache-app-shop-sessions%2Fshop_sessions@127.0.0.1:40003"),
        ("SESSIONS_TLS", "false"),
        ("EVENTS_STORE", "postgres"),
        ("EVENTS_NAME", "shop_events"),
        ("EVENTS_APP", "shop"),
        ("EVENTS_URL", "postgresql://shop_events:main-app-shop-events%2Fshop_events@127.0.0.1:40001/shop_events?sslmode=disable"),
        ("EVENTS_POOL_URL", "postgresql://shop_events:main-app-shop-events%2Fshop_events@127.0.0.1:40002/shop_events?sslmode=disable"),
        ("EVENTS_TLS", "false"),
        ("MAIL_STORE", "postgres"),
        ("MAIL_NAME", "mail"),
        ("MAIL_URL", "postgresql://shop_db:main-app-shop-db%2Fshop_db@127.0.0.1:40001/shop_db?sslmode=disable"),
        ("MAIL_POOL_URL", "postgresql://shop_db:main-app-shop-db%2Fshop_db@127.0.0.1:40002/shop_db?sslmode=disable"),
        ("MAIL_TLS", "false"),
        ("DESK_HOST", "127.0.0.1"),
        ("DESK_PORT", "8080"),
        ("DESK_URL", "http://127.0.0.1:8080/"),
        ("DESK_TLS", "false"),
    ];
    let want = want.into_iter().map(|(variable, value)| (format!("ZIRBANA_{variable}"), value.to_owned())).collect();
    assert_eq!(values(0)?, want, "values of the shop");
    let sent = values(2)?.remove("ZIRBANA_MAIL_URL");
    assert_eq!(sent.as_deref(), Some("postgresql://blog_mail:main-app-desk-db%2Fblog_mail@127.0.0.1:40001/desk_db?sslmode=disable"), "the blog at the database of the desk");
    Ok(())
}

#[rstest]
#[case::nobody_else(&[], Some(&[][..]))]
#[case::all_in_one_mesh(&[&[("one.mesh", false), ("one.plain", true)][..], &[("two.mesh", false)]], Some(&[("one.mesh", false), ("two.mesh", false)][..]))]
#[case::one_outside_the_mesh(&[&[("one.mesh", false), ("one.mesh", true)][..], &[("two.plain", true)]], Some(&[("one.mesh", true), ("two.plain", true)][..]))]
#[case::one_without_a_certificate(&[&[("one.mesh", false)][..], &[("two.plain", true)]], None)]
fn servers_are_dialed_alike_with_tls_to_all_or_to_none(#[case] offered: &[&[(&str, bool)]], #[case] want: Option<&[(&str, bool)]>) {
    let endpoint = |&(host, is_encrypted): &(&str, bool)| DatabaseEndpoint { tls: if is_encrypted { Tls::Authority("ours".to_owned()) } else { Tls::Disabled }, ..hosted(host, 5_432) };
    let alike = DatabaseEndpoint::alike(offered.iter().map(|server| server.iter().map(endpoint).collect()).collect());
    let dialed = alike.map(|servers| servers.into_iter().map(|DatabaseEndpoint { host, tls, .. }| (host.to_string(), tls != Tls::Disabled)).collect::<Vec<_>>());
    assert_eq!(dialed, want.map(|want| want.iter().map(|&(host, is_encrypted)| (host.to_owned(), is_encrypted)).collect()), "{offered:?}");
}

#[test]
fn database_urls_and_certificates_follow_the_endpoint() -> Result<(), Failure> {
    let (document, instances, records) = studio()?;
    let shop = document.apps.first().ok_or(Failure::Missing("shop"))?;
    let server = "main-app-shop-db".parse::<Name>()?;
    let (host, port) = listening("pool.example", 25_061);
    let named = NamedPool { host, port, database: "shop-pool".to_owned() };
    let pool = Pool::Named(BTreeMap::from([("shop_db".to_owned(), BTreeMap::from([("shop_db".to_owned(), named)]))]));
    let encrypted = DatabaseEndpoint { pool: Some(pool), ..hosted("write.example", 25_060) };
    let verified = DatabaseEndpoint { tls: Tls::Authority("its certificate".to_owned()), ..encrypted.clone() };
    let (address, (_, plain)) = (Host::<String>::Ipv4([203, 0, 113, 5].into()), listening("sql.example", 5_432));
    let addressed = DatabaseEndpoint { host: address, port: plain, pool: None, tls: Tls::Server("its certificate".to_owned()) };
    let routed = DatabaseEndpoint { tls: Tls::Disabled, pool: Some(Pool::Routed), ..hosted("main-app-shop-db-router-pgbouncer", 6_432) };
    let trusted = BTreeMap::from([("/etc/ssl/authorities/main-app-shop-db.pem".to_owned(), "its certificate".to_owned())]);
    let address = Attachment { range: "fd00:30::/64".parse().map_err(|_| Failure::Missing("range"))?, address: Some(Ipv6Addr::new(0xFD00, 0x30, 0, 0, 0, 0, 0, 8).into()) };
    let on_address = paths::Binding::Address { address, admits: None };
    let bridge = ["main-app-shop-db", "5432", "main-app-shop-db:5432/shop_db", "main-app-shop-db-pgbouncer:6432/shop_db", "main-app-shop-db:5432/shop_db", "disable", "false"];
    let private = ["fd00:30::8", "40001", "[fd00:30::8]:40001/shop_db", "[fd00:30::8]:40002/shop_db", "[fd00:30::8]:40001/shop_db", "disable", "false"];
    let supplier = |sslmode| ["write.example", "25060", "write.example:25060/shop_db", "pool.example:25061/shop-pool", "write.example:25060/shop_db", sslmode, "true"];
    let unnamed =
        ["203.0.113.5", "5432", "203.0.113.5:5432/shop_db", "203.0.113.5:5432/shop_db", "203.0.113.5:5432/shop_db", "verify-ca&sslrootcert=/etc/ssl/authorities/main-app-shop-db.pem", "true"];
    let entrance = "main-app-shop-db-router-pgbouncer";
    let ways = ["shop_db", "shop_db~tx", "shop_db~ro"].map(|database| format!("{entrance}:6432/{database}"));
    let [session, transaction, reading] = ways.each_ref().map(String::as_str);
    let cases = [
        (None, on_bridge(), bridge, BTreeMap::new()),
        (Some(routed), on_bridge(), [entrance, "6432", session, transaction, reading, "disable", "false"], BTreeMap::new()),
        (None, on_address, private, BTreeMap::new()),
        (Some(encrypted), paths::Binding::Loopback, supplier("require"), BTreeMap::new()),
        (Some(verified), paths::Binding::Loopback, supplier("verify-full&sslrootcert=/etc/ssl/authorities/main-app-shop-db.pem"), trusted.clone()),
        (Some(addressed), paths::Binding::Loopback, unnamed, trusted),
    ];
    for (managed, binding, [at, listens, direct, pooled, reading, sslmode, tls], files) in cases {
        let mut servers = records.servers(&document, &instances, &binding);
        managed.into_iter().zip(servers.services.get_mut(&server)).for_each(|(managed, serving)| serving.endpoint = Some(Endpoint::Database(managed)));
        let values = read(&document, shop, &instances, &servers)?;
        let got = ["HOST", "PORT", "URL", "POOL_URL", "READ_URL", "TLS"].map(|property| values.get(&format!("ZIRBANA_DB_{property}")).map(String::as_str));
        let url = |login: &str, reached: &str| format!("postgresql://{login}:main-app-shop-db%2F{login}@{reached}?sslmode={sslmode}");
        let want = [at.to_owned(), listens.to_owned(), url("shop_db", direct), url("shop_db", pooled), url("shop_db_read", reading), tls.to_owned()];
        assert_eq!(got, want.each_ref().map(|value| Some(value.as_str())), "{binding:?}");
        assert_eq!(values.get("ZIRBANA_DB_AUTHORITY"), files.keys().next(), "file of the authority beside {sslmode}");
        assert_eq!(servers.certificates(), files, "certificates beside {sslmode}");
    }
    Ok(())
}

#[test]
fn a_login_without_its_pool_waits_for_the_server() -> Result<(), Failure> {
    let (document, instances, records) = studio()?;
    let shop = document.apps.first().ok_or(Failure::Missing("shop"))?;
    let mut servers = records.servers(&document, &instances, &paths::Binding::Loopback);
    let unpooled = DatabaseEndpoint { pool: Some(Pool::Named(BTreeMap::new())), ..hosted("write.example", 25_060) };
    servers.services.get_mut(&"main-app-shop-db".parse::<Name>()?).into_iter().for_each(|serving| serving.endpoint = Some(Endpoint::Database(unpooled.clone())));
    let Err(Failure::Bindings(refused)) = read(&document, shop, &instances, &servers) else { return Err(Failure::Missing("refusal")) };
    let refused = refused.into_iter().collect::<Vec<_>>();
    assert_matches!(refused.as_slice(), [PlanError::Unissued { values, .. }] if values.iter().eq([&IssuedValue::Endpoint]));
    Ok(())
}

#[test]
fn servers_behind_a_certificate_come_with_the_file_that_proves_them_and_share_that_of_the_environment() -> Result<(), Failure> {
    let (document, instances, records) = studio()?;
    let shop = document.apps.first().ok_or(Failure::Missing("shop"))?;
    let (host, port) = listening("secure.example", 443);
    let certified = |trust| paths::Endpoint { transport: Transport::Tls(trust), server_name: None, socket: Some(Socket { host: host.clone(), port }) };
    let is_shared = |instance: &Instance<_>| instance.category == ServiceKind::Resource(ResourceKind::Cache);
    let mut servers = Servers { bundle: Some("desk".to_owned()), ..records.servers(&document, &instances, &paths::Binding::Loopback) };
    for instance in &instances {
        let certificate = if is_shared(instance) { "desk".to_owned() } else { instance.name.to_string() };
        let reached = BTreeMap::from([(instance.hosting.to_string(), certified(Trust::Authority(certificate)))]);
        servers.services.get_mut(&instance.name).into_iter().for_each(|serving| serving.endpoint = Endpoint::new(instance.category, &reached));
    }
    servers.workloads.values_mut().for_each(|endpoint| *endpoint = certified(Trust::Authority("desk".to_owned())));
    let values = read(&document, shop, &instances, &servers)?;
    let got = ["DB_TLS", "DB_AUTHORITY", "FILES_ENDPOINT", "FILES_AUTHORITY", "SESSIONS_URL", "SESSIONS_AUTHORITY", "DESK_URL", "DESK_AUTHORITY"];
    let got = got.map(|variable| values.get(&format!("ZIRBANA_{variable}")).map(String::as_str));
    let want = [
        "true",
        "/etc/ssl/authorities/main-app-shop-db.pem",
        "https://secure.example",
        "/etc/ssl/authorities/bucket-app-shop-files.pem",
        "rediss://shop_sessions:cache-app-shop-sessions%2Fshop_sessions@secure.example:443",
        "/etc/ssl/authorities/environment.crt",
        "https://secure.example/",
        "/etc/ssl/authorities/environment.crt",
    ];
    assert_eq!(got, want.map(Some));
    let files = instances
        .iter()
        .filter(|instance| !is_shared(instance) && instance.category != ServiceKind::ReverseProxy)
        .map(|instance| (format!("/etc/ssl/authorities/{}.pem", instance.name), instance.name.to_string()));
    assert_eq!(servers.certificates(), files.chain([("/etc/ssl/authorities/environment.crt".to_owned(), "desk".to_owned())]).collect());
    Ok(())
}

#[test]
fn database_urls_preserve_adopted_names() -> Result<(), Failure> {
    let overrides = r#","overrides":[{"app":"app:shop","resources":{"db":{"adopt":"sales%20eu"}}}]"#;
    let document = decode(&production(&[app("shop", DB)], overrides))?;
    let environment = target(&document)?;
    let instances = solved(&document, environment, observed(environment))?.resources.instances;
    let shop = document.apps.first().ok_or(Failure::Missing("app"))?;
    let records = ServiceRecords::new(&instances)?;
    let values = read(&document, shop, &instances, &records.servers(&document, &instances, &on_bridge()))?;
    let want = "postgresql://sales%2520eu:main-app-shop-db%2Fsales%2520eu@main-app-shop-db:5432/sales%2520eu?sslmode=disable";
    assert_eq!(values.get("ZIRBANA_DB_URL").map(String::as_str), Some(want));
    Ok(())
}

#[test]
fn a_connection_names_the_values_its_server_has_yet_to_issue() -> Result<(), Failure> {
    let (document, instances, records) = studio()?;
    let blog = document.apps.last().ok_or(Failure::Missing("blog"))?;
    let server = "main-app-desk-db".parse::<Name>()?;
    let instance = Address::from(Segment::Instance(server.clone()));
    let unissued = |servers: &Servers<'_>| match read(&document, blog, &instances, servers) {
        Err(Failure::Bindings(refusals)) =>
            Ok(refusals.iter().filter_map(|refusal| if let PlanError::Unissued { producer, values } = refusal { Some((producer.clone(), values.clone())) } else { None }).collect::<Vec<_>>()),
        read => read.map(|_| Vec::new()),
    };
    let [local, bridged] = [paths::Binding::Loopback, on_bridge()].map(|binding| {
        let mut servers = records.servers(&document, &instances, &binding);
        servers.services.get_mut(&server).into_iter().for_each(|serving| _ = serving.credentials.remove("blog_mail"));
        servers
    });
    let mut unknown = records.servers(&document, &instances, &paths::Binding::Loopback);
    unknown.services.remove(&server);
    let (login, both) = (BTreeSet::from([IssuedValue::Login]), BTreeSet::from([IssuedValue::Endpoint, IssuedValue::Login]));
    let expected = [login.clone(), both, login].map(|values| vec![(instance.clone(), values)]);
    assert_eq!([unissued(&local)?, unissued(&unknown)?, unissued(&bridged)?], expected, "a container knows the endpoint of its server by name");
    Ok(())
}
