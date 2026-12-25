use core::net::Ipv6Addr;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use proptest::prelude::prop_assert_eq;
use proptest::property_test;
use secrecy::{ExposeSecret, SecretString};
use url::Host;
use zirbana::app::App;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::Address;
use zirbana::resource::Request;
use zirbana_placement::PlanError;
use zirbana_placement::connection::{Access, Bindings, Credential, HostedEndpoint, NamedPool, PostgresPool, ServiceEndpoint, Serving, Tls};
use zirbana_placement::placement::Placement;
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement::services::{DeliveryMode, Instance, NativeNames, ServicePlacement};
use zirbana_placement_tests::{Backend, backends, observed, solved};
use zirbana_project_tests::decode;

use crate::{Failure, sending_database};

// --- [TYPES] ---------------------------------------------------------------------------

struct Kept {
    secrets: BTreeMap<Name, Vec<(String, SecretString)>>,
    ports: BTreeMap<NonZero<u16>, NonZero<u16>>,
    objects: HostedEndpoint,
}

impl Kept {
    fn new<P>(instances: &[Instance<P>]) -> Self {
        let secrets = instances.iter().map(|instance| {
            let owned = instance.shares.iter().flat_map(|share| [share.native_name.clone(), format!("{}_read", share.native_name)]);
            let senders = instance.shares.iter().flat_map(|share| share.kind.messages()).filter_map(|message| if let DeliveryMode::Stored { senders, .. } = &message.delivery { Some(senders.keys()) } else { None });
            let senders = senders.flatten().filter_map(|sender| Some(sender.segments().iter().map(|segment| segment.name().map(ToString::to_string)).collect::<Option<Vec<_>>>()?.join("_")));
            (instance.name.clone(), owned.chain(senders).map(|login| (login.clone(), SecretString::from(format!("{}/{login}", instance.name)))).collect())
        });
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

fn hosted(host: &str, port: u16) -> HostedEndpoint {
    HostedEndpoint { host: Host::Domain(host.to_owned()), port: NonZero::new(port).unwrap_or(NonZero::<u16>::MIN), pool: None, reader: None, region: Some("auto".to_owned()), tls: Tls::VerifyFull }
}

fn read(document: &Document, app: &App, instances: &[Instance<impl ServicePlacement>], kept: &BTreeMap<Name, Serving<'_>>, access: Access<'_>) -> Result<BTreeMap<String, String>, Failure> {
    let values = Bindings::new(instances).connect(document, app, kept, access, &BTreeMap::new()).map_err(Failure::Bindings)?;
    Ok(values.into_iter().map(|(variable, value)| (variable.to_string(), value.expose_secret().to_owned())).collect())
}

fn server(Backend { environment, .. }: &Backend, placement: &Placement, service: ResourceKind, app: &App, owner: &str) -> Option<String> {
    let serves = |instance: &&zirbana::hosting::Instance| instance.service == service && instance.serves.as_ref().is_none_or(|served| served.contains(&Address::from(&app.id)));
    let declared = environment.instances.iter().find(serves).map(|instance| instance.id.name().to_string());
    let mut own = placement.resources.instances.iter().filter(|instance| instance.declared.is_none());
    declared.or_else(|| own.find(|instance| instance.shares.iter().map(|share| share.owner.to_string()).eq([owner.to_owned()])).map(|instance| instance.name.to_string()))
}

fn expected(backend: &Backend, placement: &Placement, reader: &App, requested: &str) -> Option<(String, String)> {
    let (name, upper) = (reader.id.name(), requested.to_ascii_uppercase());
    let relational = |home: &App, key: &str, kind: &str, sender: Option<String>| {
        let data = format!("{}_{key}", home.id.name());
        let (instance, login) = (server(backend, placement, ResourceKind::Postgres, home, &format!("{}/{kind}:{key}", home.id))?, sender.unwrap_or_else(|| data.clone()));
        Some((format!("ZIRBANA_{upper}_URL"), format!("postgresql://{login}:{instance}%2F{login}@{instance}:5432/{data}?sslmode=disable")))
    };
    let queued = |home: &App, sender| match sending_database(home) {
        Some(database) => relational(home, database, "database", sender),
        None => relational(home, requested, "queue", sender),
    };
    match requested {
        "audit" | "db" => relational(reader, requested, "database", None),
        "events" => relational(reader, requested, "stream", None),
        "jobs" => queued(reader, None),
        "mail" if sending_database(reader).is_some() => queued(reader, None),
        "mail" => {
            let receiver = backend.document.apps.iter().find(|app| app.resources.values().any(|request| matches!(request, Request::Receive(_))))?;
            queued(receiver, (receiver.id != reader.id).then(|| format!("{name}_mail")))
        }
        "cache" | "sessions" => {
            let (kind, service) = if requested == "cache" { ("cache", ResourceKind::Cache) } else { ("kv", ResourceKind::Kv) };
            let instance = server(backend, placement, service, reader, &format!("{}/{kind}:{requested}", reader.id))?;
            Some((format!("ZIRBANA_{upper}_URL"), format!("redis://{name}_{requested}:{instance}%2F{name}_{requested}@{instance}:6379")))
        }
        "files" | "media" => {
            let (owner, data) = if requested == "files" { (format!("{}/bucket:files", reader.id), format!("{name}-files")) } else { ("bucket:media".to_owned(), "media".to_owned()) };
            Some((format!("ZIRBANA_{upper}_SECRET_ACCESS_KEY"), format!("{}/{data}", server(backend, placement, ResourceKind::Bucket, reader, &owner)?)))
        }
        called => {
            let port = backend.document.apps.iter().position(|app| app.id.name().as_ref() == called)?;
            Some((format!("ZIRBANA_{upper}_URL"), format!("http://{called}.web:{}/", 3000 + port)))
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[property_test]
fn an_app_reads_the_server_and_the_data_that_serve_its_own_requests(#[strategy = backends()] backend: Backend) {
    let Backend { document, environment } = &backend;
    let placement = solved(document, environment, observed(environment))?;
    let instances = &placement.resources.instances;
    let kept = Kept::new(instances);
    let (serving, proxy) = (kept.serving(instances), "proxy".parse::<Name>()?);
    let mut crossed = BTreeMap::<_, BTreeSet<_>>::new();
    for app in &document.apps {
        let got = read(document, app, instances, &serving, Access::Bridge { proxy: Some(&proxy) })?;
        for key in app.resources.keys() {
            let (variable, value) = expected(&backend, &placement, app, key.as_ref()).ok_or(Failure::Missing("server of a request"))?;
            prop_assert_eq!(got.get(&variable), Some(&value), "{} of {}", variable, app.id);
            let reached = instances.iter().filter(|instance| ["/", "%2F"].iter().any(|end| value.contains(&format!("{}{end}", instance.name))) && !value.starts_with("http"));
            for (instance, on) in reached.filter_map(|instance| Some((&instance.name, instance.placed.machine()?))) {
                let runs = placement.processes.iter().filter(|run| run.process.app == app.id).flat_map(|run| run.on.keys());
                runs.filter(|source| *source != on).for_each(|source| _ = crossed.entry([source, on]).or_default().insert(instance));
            }
        }
    }
    prop_assert_eq!(placement.connections(&document.apps), crossed, "instances each machine reaches on another");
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
        ("FILES_ACCESS_KEY_ID", "object-storage-app-shop-files/shop-files"),
        ("FILES_SECRET_ACCESS_KEY", "object-storage-app-shop-files/shop-files"),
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
    assert_eq!(values(0)?, want.into_iter().map(|(variable, value)| (format!("ZIRBANA_{variable}"), value.to_owned())).collect(), "values of the shop");
    let sent = values(2)?.remove("ZIRBANA_MAIL_URL");
    assert_eq!(sent.as_deref(), Some("postgresql://blog_mail:main-app-desk-db%2Fblog_mail@127.0.0.1:40001/desk_db?sslmode=disable"), "a sender without a database has a login of its own at the receiver's");
    Ok(())
}

#[test]
fn a_database_is_reached_where_its_server_answers() -> Result<(), Failure> {
    let (document, instances, kept) = studio()?;
    let shop = document.apps.first().ok_or(Failure::Missing("shop"))?;
    let (server, proxy) = ("main-app-shop-db".parse::<Name>()?, "proxy".parse::<Name>()?);
    let named = NamedPool { host: Host::Domain("pool.example".to_owned()), port: const { NonZero::new(25_061).unwrap() }, database: "shop-pool".to_owned() };
    let pool = PostgresPool::Named(BTreeMap::from([("shop_db".to_owned(), BTreeMap::from([("shop_db".to_owned(), named)]))]));
    let reader = Some((Host::Domain("read.example".to_owned()), const { NonZero::new(25_062).unwrap() }));
    let supplied = HostedEndpoint { pool: Some(pool), reader, ..hosted("write.example", 25_060) };
    let hosts = BTreeMap::from([(server.clone(), Ipv6Addr::new(0xFD00, 0x30, 0, 0, 0, 0, 0, 8).into())]);
    let cases = [
        (None, Access::Bridge { proxy: Some(&proxy) }, ["main-app-shop-db", "5432", "main-app-shop-db:5432/shop_db", "main-app-shop-db-pgbouncer:6432/shop_db", "main-app-shop-db:5432/shop_db", "disable", "false"]),
        (None, Access::Private { proxy: Some(&proxy), hosts: &hosts }, ["fd00:30::8", "40001", "[fd00:30::8]:40001/shop_db", "[fd00:30::8]:40002/shop_db", "[fd00:30::8]:40001/shop_db", "disable", "false"]),
        (Some(&supplied), Access::Loopback, ["write.example", "25060", "write.example:25060/shop_db", "pool.example:25061/shop-pool", "read.example:25062/shop_db", "verify-full", "true"]),
    ];
    for (managed, access, [host, port, direct, pooled, reading, sslmode, tls]) in cases {
        let mut serving = kept.serving(&instances);
        managed.into_iter().zip(serving.get_mut(&server)).for_each(|(managed, serving)| serving.endpoint = ServiceEndpoint::Hosted(managed));
        let values = read(&document, shop, &instances, &serving, access)?;
        let got = ["HOST", "PORT", "URL", "POOL_URL", "READ_URL", "TLS"].map(|property| values.get(&format!("ZIRBANA_DB_{property}")).map(String::as_str));
        let url = |login: &str, at: &str| format!("postgresql://{login}:main-app-shop-db%2F{login}@{at}?sslmode={sslmode}");
        let want = [host.to_owned(), port.to_owned(), url("shop_db", direct), url("shop_db", pooled), url("shop_db_read", reading), tls.to_owned()];
        assert_eq!(got, want.each_ref().map(|value| Some(value.as_str())), "{access:?}");
    }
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
