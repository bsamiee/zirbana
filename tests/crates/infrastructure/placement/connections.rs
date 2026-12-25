use core::net::Ipv6Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use proptest::prelude::{ProptestConfig, prop_assert, prop_assert_eq};
use proptest::property_test;
use secrecy::{ExposeSecret, SecretString};
use url::{Host, Url};
use zirbana::app::App;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::{Key, Name};
use zirbana::project::Document;
use zirbana::reference::Address;
use zirbana::resource::Request;
use zirbana::resource::queue::Role;
use zirbana_placement::PlanError;
use zirbana_placement::connection::{Access, Bindings, Credential, HostedEndpoint, NamedPool, PostgresPool, ServiceEndpoint, Serving, Tls};
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::{DeliveryMode, Instance, NativeNames, ServicePlacement, resource_name};
use zirbana_placement_tests::{Backend, backends, observed, solved};
use zirbana_project_tests::decode;

use crate::{Failure, app, production, sending_database};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Reached {
    server: Option<Address>,
    resource: Address,
    login: Address,
}

struct Kept {
    secrets: BTreeMap<Name, Vec<(String, SecretString)>>,
    ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    objects: HostedEndpoint,
}

impl Kept {
    fn new<P>(instances: &[Instance<P>]) -> Self {
        let secret = |instance: &Name, login: String| (login.clone(), SecretString::from(format!("{instance}/{login}")));
        let secrets = instances.iter().map(|instance| (instance.name.clone(), logins(instance).into_iter().map(|(login, _)| secret(&instance.name, login)).collect()));
        let ports = [(5432, 40_001), (6432, 40_002), (6379, 40_003), (8333, 40_004)].into_iter().filter_map(|(inside, published)| Some((NonZero::new(inside)?, NonZero::new(published)?)));
        Self { secrets: secrets.collect(), ports: ports.collect(), objects: hosted("objects.example", 443) }
    }

    fn serving<P: ServicePlacement>(&self, instances: &[Instance<P>]) -> BTreeMap<Name, Serving<'_>> {
        let serving = instances.iter().filter_map(|instance| {
            let credential = |secret| if instance.category == ServiceKind::Resource(ResourceKind::Bucket) { Credential::Key { id: secret, secret } } else { Credential::Password(secret) };
            let credentials = self.secrets.get(&instance.name)?.iter().map(|(login, secret)| (login.as_str(), credential(secret))).collect();
            let endpoint = if instance.placed.engine().is_some() { ServiceEndpoint::Machine(&self.ports) } else { ServiceEndpoint::Hosted(&self.objects) };
            Some((instance.name.clone(), Serving { endpoint, credentials }))
        });
        serving.collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn listening(host: &str, port: u16) -> (Host<String>, NonZero<u16>) { (Host::Domain(host.to_owned()), NonZero::new(port).unwrap_or(NonZero::<u16>::MIN)) }

fn hosted(host: &str, port: u16) -> HostedEndpoint {
    let (host, port) = listening(host, port);
    HostedEndpoint { host, port, pool: None, reader: None, region: Some("auto".to_owned()), tls: Tls::Require }
}

fn read(document: &Document, app: &App, instances: &[Instance<impl ServicePlacement>], kept: &BTreeMap<Name, Serving<'_>>, access: Access<'_>) -> Result<BTreeMap<String, String>, Failure> {
    let values = Bindings::new(instances).connect(document, app, kept, access, &BTreeMap::new()).map_err(Failure::Bindings)?;
    Ok(values.into_iter().map(|(variable, value)| (variable.to_string(), value.expose_secret().to_owned())).collect())
}

fn logins<P>(instance: &Instance<P>) -> Vec<(String, Reached)> {
    let logins = instance.shares.iter().flat_map(|share| {
        let senders = share.kind.messages().filter_map(|message| if let DeliveryMode::Stored { senders, .. } = &message.delivery { Some(senders.keys()) } else { None });
        let senders = senders.flatten().map(|sender| (resource_name(sender, ServiceKind::Resource(ResourceKind::Postgres)), sender));
        let owned = [share.native_name.clone(), format!("{}_read", share.native_name)].map(|login| (login, &share.owner));
        senders.chain(owned).map(move |(login, holder)| (login, Reached { server: instance.declared.as_ref().map(Address::from), resource: share.owner.clone(), login: holder.clone() }))
    });
    logins.collect()
}

fn reached(Backend { document, environment }: &Backend, reader: &App, key: &Key, request: &Request) -> Result<Reached, Failure> {
    let home = match (request.queue_role(), sending_database(reader)) {
        (Some(Role::Sender), None) => document.apps.iter().find(|app| app.resources.values().any(|held| matches!(held, Request::Receive(_)))).ok_or(Failure::Missing("receiver"))?,
        _ => reader,
    };
    let shares = |app: &&App| app.id == home.id || app.resources.values().any(|held| held == request && matches!(held, Request::Bucket(bucket) if bucket.name.is_some()));
    let consumers = document.apps.iter().filter(shares).map(|app| Address::from(&app.id)).collect::<Vec<_>>();
    let is_open = |instance: &&zirbana::hosting::Instance| instance.serves.as_ref().is_none_or(|served| consumers.iter().any(|app| served.contains(app)));
    let server = environment.instances.iter().filter(is_open).find(|instance| ServiceKind::from(instance.service) == ServiceKind::from(request).server());
    let queue = |app: &App| format!("{}/queue:{key}", app.id).parse::<Address>();
    let resource = match (request.queue_role(), sending_database(home)) {
        (Some(_), Some(database)) => format!("{}/database:{database}", home.id).parse()?,
        (Some(_), None) => queue(home)?,
        (None, _) => request.address(&reader.id, key),
    };
    let login = if home.id == reader.id { resource.clone() } else { queue(reader)? };
    Ok(Reached { server: server.map(|instance| Address::from(&instance.id)), resource, login })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_app_is_let_in_as_itself_to_its_own_data_at_the_server_that_serves_it(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    let instances = solved(document, environment, observed(environment))?.resources.instances;
    let kept = Kept::new(&instances);
    let (serving, proxy) = (kept.serving(&instances), "proxy".parse::<Name>()?);
    let secrets = instances.iter().flat_map(|instance| logins(instance).into_iter().map(move |(login, reached)| (format!("{}/{login}", instance.name), reached)));
    let called = document.apps.iter().flat_map(|app| app.resources.values()).filter_map(|request| if let Request::Process(called) = request { Some(called) } else { None });
    let called = called.map(|process| (process.hostname().to_string(), Reached { server: None, resource: process.into(), login: process.into() }));
    let holders = secrets.chain(called).collect::<BTreeMap<_, _>>();
    let holder = |value: &str| holders.get(value).or_else(|| holders.get(&Url::parse(value).ok()?.password()?.replace("%2F", "/")));
    for app in &document.apps {
        let values = read(document, app, &instances, &serving, Access::Bridge { proxy: Some(&proxy) })?;
        for (key, need) in app.connections() {
            let got = need.fields.iter().filter_map(|field| holder(values.get(&field.variable.to_string())?)).collect::<BTreeSet<_>>();
            let want = reached(&backend, app, key, need.request)?;
            prop_assert_eq!(got, BTreeSet::from([&want]), "whose credentials {} of {} holds", key, app.id);
        }
    }
    prop_assert!(instances.iter().all(|instance| instance.declared.is_some() || instance.shares.len() < 2), "resources share a server nobody declared: {:?}", instances);
}

#[property_test(config = ProptestConfig::with_cases(64))]
fn a_machine_connects_to_every_server_its_apps_use_on_another_machine(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    let placement = solved(document, environment, observed(environment))?;
    let mut crossed = BTreeMap::<_, BTreeSet<_>>::new();
    for app in &document.apps {
        let used = app.resources.iter().map(|(key, request)| Ok(reached(&backend, app, key, request)?.resource)).collect::<Result<BTreeSet<_>, Failure>>()?;
        let servers = placement.resources.instances.iter().filter(|instance| instance.shares.iter().any(|share| used.contains(&share.owner)));
        for (server, on) in servers.filter_map(|instance| Some((&instance.name, instance.placed.machine()?))) {
            let runs = placement.processes.iter().filter(|run| run.process.app == app.id).flat_map(|run| run.on.keys());
            runs.filter(|source| *source != on).for_each(|source| _ = crossed.entry([source, on]).or_default().insert(server));
        }
    }
    prop_assert_eq!(placement.connections(&document.apps), crossed);
}

// --- [ADDRESSES]

fn studio() -> Result<(Document, Vec<Instance>, Kept), Failure> {
    let app = |name: &str, process: &str, resources: &str| format!(r#"{{"id":"app:{name}","source":{{"node":{{"path":"{name}"}}}},"processes":{{"web":{process}}},"resources":{resources}}}"#);
    let apps = [
        app("shop", "{}", r#"{"db":{"postgres":{}},"files":{"bucket":{}},"sessions":{"cache":{}},"events":{"stream":{}},"mail":{"queue":{"name":"mail"}},"desk":{"process":"app:desk/process:web"}}"#),
        app("desk", r#"{"port":8080}"#, r#"{"db":{"postgres":{}},"mail":{"receive":{"queue":{"name":"mail"}}}}"#),
        app("blog", "{}", r#"{"mail":{"queue":{"name":"mail"}}}"#),
    ];
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(",")))?;
    let instances = resolved(&document, Os::Linux, &NativeNames::default()).map_err(PlanError::Refused)?.instances;
    let kept = Kept::new(&instances);
    Ok((document, instances, kept))
}

#[test]
fn a_program_on_this_computer_reads_every_value_of_its_requests() -> Result<(), Failure> {
    let (document, instances, kept) = studio()?;
    let serving = kept.serving(&instances);
    let values = |app: usize| read(&document, document.apps.get(app).ok_or(Failure::Missing("app"))?, &instances, &serving, Access::Loopback);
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
    ];
    let want = want.into_iter().map(|(variable, value)| (format!("ZIRBANA_{variable}"), value.to_owned())).collect();
    assert_eq!(values(0)?, want, "values of the shop");
    let sent = values(2)?.remove("ZIRBANA_MAIL_URL");
    assert_eq!(sent.as_deref(), Some("postgresql://blog_mail:main-app-desk-db%2Fblog_mail@127.0.0.1:40001/desk_db?sslmode=disable"), "the blog at the database of the desk");
    Ok(())
}

#[test]
fn a_database_is_reached_where_its_server_answers() -> Result<(), Failure> {
    let (document, instances, kept) = studio()?;
    let shop = document.apps.first().ok_or(Failure::Missing("shop"))?;
    let (server, proxy) = ("main-app-shop-db".parse::<Name>()?, "proxy".parse::<Name>()?);
    let (host, port) = listening("pool.example", 25_061);
    let named = NamedPool { host, port, database: "shop-pool".to_owned() };
    let pool = PostgresPool::Named(BTreeMap::from([("shop_db".to_owned(), BTreeMap::from([("shop_db".to_owned(), named)]))]));
    let encrypted = HostedEndpoint { pool: Some(pool), reader: Some(listening("read.example", 25_062)), ..hosted("write.example", 25_060) };
    let verified = HostedEndpoint { tls: Tls::Verified { authority: "its certificate".to_owned() }, ..encrypted.clone() };
    let (address, (_, plain)) = (Host::<String>::Ipv4([203, 0, 113, 5].into()), listening("sql.example", 5_432));
    let addressed = HostedEndpoint { host: address.clone(), port: plain, pool: Some(PostgresPool::Shared { host: address, port: plain }), reader: None, ..verified.clone() };
    let trusted = BTreeMap::from([("/etc/ssl/main-app-shop-db.pem".to_owned(), "its certificate".to_owned())]);
    let hosts = BTreeMap::from([(server.clone(), Ipv6Addr::new(0xFD00, 0x30, 0, 0, 0, 0, 0, 8).into())]);
    let bridge = ["main-app-shop-db", "5432", "main-app-shop-db:5432/shop_db", "main-app-shop-db-pgbouncer:6432/shop_db", "main-app-shop-db:5432/shop_db", "disable", "false"];
    let private = ["fd00:30::8", "40001", "[fd00:30::8]:40001/shop_db", "[fd00:30::8]:40002/shop_db", "[fd00:30::8]:40001/shop_db", "disable", "false"];
    let supplier = ["write.example", "25060", "write.example:25060/shop_db", "pool.example:25061/shop-pool", "read.example:25062/shop_db"];
    let supplier = |sslmode| supplier.into_iter().chain([sslmode, "true"]).collect_array().ok_or(Failure::Missing("supplier"));
    let unnamed = ["203.0.113.5", "5432", "203.0.113.5:5432/shop_db", "203.0.113.5:5432/shop_db", "203.0.113.5:5432/shop_db", "verify-ca&sslrootcert=/etc/ssl/main-app-shop-db.pem", "true"];
    let cases = [
        (None, Access::Bridge { proxy: Some(&proxy) }, bridge, BTreeMap::new()),
        (None, Access::Private { proxy: Some(&proxy), hosts: &hosts }, private, BTreeMap::new()),
        (Some(&encrypted), Access::Loopback, supplier("require")?, BTreeMap::new()),
        (Some(&verified), Access::Loopback, supplier("verify-full&sslrootcert=/etc/ssl/main-app-shop-db.pem")?, trusted.clone()),
        (Some(&addressed), Access::Loopback, unnamed, trusted),
    ];
    for (managed, access, [at, listens, direct, pooled, reading, sslmode, tls], files) in cases {
        let mut serving = kept.serving(&instances);
        managed.into_iter().zip(serving.get_mut(&server)).for_each(|(managed, serving)| serving.endpoint = ServiceEndpoint::Hosted(managed));
        let values = read(&document, shop, &instances, &serving, access)?;
        let got = ["HOST", "PORT", "URL", "POOL_URL", "READ_URL", "TLS"].map(|property| values.get(&format!("ZIRBANA_DB_{property}")).map(String::as_str));
        let url = |login: &str, reached: &str| format!("postgresql://{login}:main-app-shop-db%2F{login}@{reached}?sslmode={sslmode}");
        let want = [at.to_owned(), listens.to_owned(), url("shop_db", direct), url("shop_db", pooled), url("shop_db_read", reading), tls.to_owned()];
        assert_eq!(got, want.each_ref().map(|value| Some(value.as_str())), "{access:?}");
        assert_eq!(Bindings::new(&instances).authorities(shop, &serving), files, "certificates beside {sslmode}");
    }
    Ok(())
}

#[test]
fn an_adopted_name_reaches_its_server_as_it_is() -> Result<(), Failure> {
    let overrides = r#","overrides":[{"app":"app:shop","resources":{"db":{"adopt":"sales%20eu"}}}]"#;
    let document = decode(&production(&[app("shop", r#""db":{"postgres":{}}"#)], overrides))?;
    let environment = document.environments.first().ok_or(Failure::Missing("environment"))?;
    let instances = solved(&document, environment, observed(environment))?.resources.instances;
    let shop = document.apps.first().ok_or(Failure::Missing("app"))?;
    let values = read(&document, shop, &instances, &Kept::new(&instances).serving(&instances), Access::Bridge { proxy: None })?;
    let want = "postgresql://sales%2520eu:main-app-shop-db%2Fsales%2520eu@main-app-shop-db:5432/sales%2520eu?sslmode=disable";
    assert_eq!(values.get("ZIRBANA_DB_URL").map(String::as_str), Some(want));
    Ok(())
}

#[test]
fn a_server_without_a_record_is_named_and_lends_no_other_login() -> Result<(), Failure> {
    let (document, instances, kept) = studio()?;
    let blog = document.apps.last().ok_or(Failure::Missing("blog"))?;
    let server = "main-app-desk-db".parse::<Name>()?;
    let refused = |serving: &BTreeMap<Name, Serving<'_>>| match read(&document, blog, &instances, serving, Access::Loopback) {
        Err(Failure::Bindings(refusals)) => Ok(refusals.iter().map(|refusal| if let PlanError::Unconnected { subject, .. } = refusal { Some(subject.to_string()) } else { None }).collect::<Vec<_>>()),
        read => read.map(|_| Vec::new()),
    };
    let mut serving = kept.serving(&instances);
    serving.get_mut(&server).into_iter().for_each(|held| _ = held.credentials.remove("blog_mail"));
    let without_login = refused(&serving)?;
    serving.remove(&server);
    let named = vec![Some(format!("`instance:{server}`"))];
    assert_eq!((without_login, refused(&serving)?), (named.clone(), named), "the server of the queue the blog sends to");
    Ok(())
}
