use core::{assert_matches, iter, num::NonZero};
use std::collections::BTreeMap;

use itertools::Itertools;
use proptest::prelude::prop_assert_eq;
use proptest::property_test;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use url::Host;
use zirbana::app::App;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::reference::{Address, Segment};
use zirbana::resource::connection::Property;
use zirbana::{Document, View, literal};
use zirbana_declarations::{Backend, Binding, ExternalEndpoint, ExternalEndpointFields, Process, Unnamed};
use zirbana_declarations::{app, backend, bucket, cache, local, node, override_, postgres, queue, receive, secret, stream};
use zirbana_placement::connection::{self, Bindings, Credential, DatabaseEndpoint, Endpoint, Servers, Serving};
use zirbana_placement::placement::Intent;
use zirbana_placement::services::{Instance, NativeNames, ServicePlacement, Share};
use zirbana_placement::{IssuedValue, PlanError};
use zirbana_placement_tests::backends;
use zirbana_postgres::connection::{NamedPool, Pool};
use zirbana_project_tests::document;
use zirbana_reachability::paths::{self, Login, Transport, Trust};
use zirbana_service_manager::supervision::Manager;

use crate::{Failure, Fleet, program, web};

// --- [TYPES] ---------------------------------------------------------------------------

struct Records(BTreeMap<Name, BTreeMap<String, SecretString>>);

impl Records {
    fn new<P>(instances: &[Instance<P>]) -> Self {
        let logins = |instance: &Instance<P>| instance.shares.iter().flat_map(Share::logins).map(|(_, login)| (login.to_string(), password(&instance.name, &login).into())).collect();
        Self(instances.iter().map(|instance| (instance.name.clone(), logins(instance))).collect())
    }

    fn servers<P>(&self, instances: &[Instance<P>], endpoint: impl Fn(&Instance<P>) -> Option<Endpoint>) -> Servers<'_> {
        let services = instances.iter().filter_map(|instance| {
            let is_bucket = instance.category == ServiceKind::Resource(ResourceKind::Bucket);
            let credential = |user, secret| if is_bucket { Credential::Key { id: secret, secret } } else { Credential::Login(Login { user, password: secret }) };
            let credentials = self.0.get(&instance.name)?.iter().map(|(login, secret)| (login.as_str(), credential(login.as_str(), secret))).collect();
            Some((instance.name.clone(), Serving { endpoint: endpoint(instance), credentials }))
        });
        let workloads = ["api", "blog", "desk", "shop"].map(|app| (web(app), reached(Transport::Plain, "127.0.0.1", port(8_080))));
        Servers { services: services.collect(), workloads: workloads.into(), .. }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn read<P: ServicePlacement>(view: &View<'_>, app: &App, instances: &[Instance<P>], servers: &Servers<'_>) -> Result<BTreeMap<String, String>, Failure> {
    let values = Bindings::new(instances).connect(view, app, servers).map_err(Failure::Bindings)?;
    Ok(values.into_iter().map(|(variable, value)| (variable.to_string(), value.expose_secret().to_owned())).collect())
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn port(number: u16) -> NonZero<u16> { NonZero::new(number).unwrap_or(NonZero::<u16>::MIN) }
fn named(host: &str) -> Host<String> { Host::Domain(host.to_owned()) }
fn password(server: &Name, login: &str) -> String { format!("{server}.{login}.") }
fn reached(transport: Transport, host: &str, port: NonZero<u16>) -> paths::Endpoint { paths::Endpoint { transport, host: Some(named(host)), port: Some(port), .. } }

fn on_loopback<P: ServicePlacement>(instance: &Instance<P>) -> Option<Endpoint> {
    let ports = BTreeMap::from([(5_432, 40_001), (6_432, 40_002), (6_379, 40_003), (8_333, 40_004)].map(|(inside, published)| (port(inside), port(published))));
    let hosted = || Endpoint::Bucket(zirbana_object_storage::Endpoint::new("https://objects.example", zirbana_object_storage::Endpoint::AUTOMATIC_REGION));
    let listener = instance.listener(paths::Binding::<Name>::Loopback, None, &ports, None, str::to_owned);
    listener.map_or_else(|| Some(hosted()), |listener| Endpoint::new(instance.category, &listener.endpoints))
}

fn database(host: &str) -> DatabaseEndpoint { DatabaseEndpoint { host: named(host), port: port(5_432), tls: Transport::Plain, pool: None } }

fn supplied() -> Pool {
    let pool = NamedPool { host: named("pool.example"), port: port(25_061), database: "shop-pool".to_owned() };
    Pool::Named([("shop_db".to_owned(), [("shop_db".to_owned(), pool)].into())].into())
}

fn trading() -> Result<(Document, Vec<Instance>), Failure> {
    let desk = program("desk", Process::new().port(8_080)).resources("db", postgres()).resources("mail", receive(queue("mail")));
    let shop = app("shop", node("shop")).resources("db", postgres()).resources("files", bucket(Unnamed)).resources("sessions", cache()).resources("events", stream());
    let shop = shop.resources("mail", queue("mail")).resources("desk", &desk);
    here(&backend("studio").apps([shop, desk, app("blog", node("blog")).resources("mail", queue("mail"))]))
}

fn here(declared: &Backend) -> Result<(Document, Vec<Instance>), Failure> {
    let document = document(declared)?;
    let instances = Intent::local(&document, Manager::LOCAL, &NativeNames::default()).map_err(PlanError::Refused)?.resources.instances;
    Ok((document, instances))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [VARIABLES]

#[test]
fn an_app_reads_each_connection_from_its_variables() -> Result<(), Failure> {
    let (document, instances) = trading()?;
    let (view, records) = (&View::local(&document), Records::new(&instances));
    let servers = records.servers(&instances, on_loopback);
    let [shop, _, blog] = document.apps.as_slice() else { return Err(Failure::Missing("app")) };
    let want = "
        DB_HOST=127.0.0.1 DB_PORT=40001 DB_USER=shop_db DB_PASSWORD=main-app-shop-db.shop_db. DB_DATABASE=shop_db DB_TLS=false
        DB_URL=postgresql://shop_db:main-app-shop-db.shop_db.@127.0.0.1:40001/shop_db?sslmode=disable
        DB_POOL_URL=postgresql://shop_db:main-app-shop-db.shop_db.@127.0.0.1:40002/shop_db~tx?sslmode=disable
        DB_READ_URL=postgresql://shop_db_read:main-app-shop-db.shop_db_read.@127.0.0.1:40002/shop_db~ro?sslmode=disable
        FILES_ENDPOINT=http://127.0.0.1:40004 FILES_REGION=us-east-1 FILES_BUCKET=shop-files FILES_FORCE_PATH_STYLE=true FILES_REQUEST_CHECKSUM_CALCULATION=WHEN_REQUIRED FILES_TLS=false
        FILES_ACCESS_KEY_ID=bucket-app-shop-files.shop-files. FILES_SECRET_ACCESS_KEY=bucket-app-shop-files.shop-files.
        SESSIONS_HOST=127.0.0.1 SESSIONS_PORT=40003 SESSIONS_USER=shop_sessions SESSIONS_PASSWORD=cache-app-shop-sessions.shop_sessions. SESSIONS_PREFIX=shop_sessions: SESSIONS_TLS=false
        SESSIONS_URL=redis://shop_sessions:cache-app-shop-sessions.shop_sessions.@127.0.0.1:40003
        EVENTS_STORE=postgres EVENTS_NAME=shop_events EVENTS_APP=shop EVENTS_TLS=false
        EVENTS_URL=postgresql://shop_events:main-app-shop-events.shop_events.@127.0.0.1:40001/shop_events?sslmode=disable
        EVENTS_POOL_URL=postgresql://shop_events:main-app-shop-events.shop_events.@127.0.0.1:40002/shop_events~tx?sslmode=disable
        MAIL_STORE=postgres MAIL_NAME=mail MAIL_TLS=false
        MAIL_URL=postgresql://shop_db:main-app-shop-db.shop_db.@127.0.0.1:40001/shop_db?sslmode=disable
        MAIL_POOL_URL=postgresql://shop_db:main-app-shop-db.shop_db.@127.0.0.1:40002/shop_db~tx?sslmode=disable
        DESK_HOST=127.0.0.1 DESK_PORT=8080 DESK_URL=http://127.0.0.1:8080/ DESK_TLS=false
    ";
    let want = want.split_whitespace().filter_map(|variable| variable.split_once('=')).map(|(name, value)| (format!("ZIRBANA_{name}"), value.to_owned()));
    assert_eq!(read(view, shop, &instances, &servers)?, want.collect());
    let sending = read(view, blog, &instances, &servers)?.remove("ZIRBANA_MAIL_URL");
    assert_eq!(sending.as_deref(), Some("postgresql://blog_mail:main-app-desk-db.blog_mail.@127.0.0.1:40001/desk_db?sslmode=disable"), "a sender without a database signs in at the receiver");
    Ok(())
}

#[property_test]
fn an_app_receives_no_login_but_those_of_its_requests(#[strategy = backends()] backend: zirbana_placement_tests::Backend) {
    let fleet = Fleet::from(backend);
    let instances = fleet.placed()?.intent.resources.instances;
    let records = Records::new(&instances);
    let servers = records.servers(&instances, on_loopback);
    let logins = instances.iter().flat_map(|instance| instance.shares.iter().flat_map(move |share| share.logins().map(move |(owner, login)| (password(&instance.name, &login), owner)))).collect_vec();
    for app in &fleet.document.apps {
        let values = read(&fleet.view(), app, &instances, &servers)?;
        let is_own = |owner: &Address| Address::from(&app.id).contains(owner) || app.connections().any(|connection| connection.address() == *owner);
        let holds = |secret: &str| values.values().any(|value| value.contains(secret));
        let foreign = logins.iter().filter(|(secret, owner)| holds(secret) && !is_own(owner)).collect_vec();
        prop_assert_eq!(foreign, Vec::<&(String, &Address)>::new(), "in the variables of {}", app.id);
    }
}

#[test]
fn a_request_that_an_endpoint_satisfies_starts_no_server_and_gets_no_variables() -> Result<(), Failure> {
    let shop = app("shop", node("shop")).resources("db", postgres()).resources("sessions", cache());
    let staging = ExternalEndpoint::new(ExternalEndpointFields::new().url(secret("STAGING_DB")), "studio/staging");
    let (document, instances) = here(&backend("studio").local(local().overrides(override_(&shop).resources("db", Binding::endpoint(staging)))).apps(shop))?;
    let (view, records, shop) = (&View::local(&document), Records::new(&instances), document.apps.first().ok_or(Failure::Missing("app"))?);
    let variables = read(view, shop, &instances, &records.servers(&instances, on_loopback))?;
    assert_eq!(instances.iter().map(|instance| instance.category).collect_vec(), [ServiceKind::Resource(ResourceKind::Cache)]);
    assert_eq!(variables.keys().filter(|variable| !variable.starts_with("ZIRBANA_SESSIONS_")).collect_vec(), Vec::<&String>::new());
    let bound = Bindings::new(&instances).get(view, shop.connection(&literal!(Key, "db")).ok_or(Failure::Missing("resource"))?)?;
    assert_matches!(bound, connection::Binding::Endpoint(endpoint) if endpoint.owner.to_string() == "studio/staging");
    Ok(())
}

#[test]
fn a_database_that_was_deployed_without_an_outbox_supplies_no_sender() -> Result<(), Failure> {
    let (_, earlier) = here(&backend("studio").apps(app("shop", node("shop")).resources("db", postgres())))?;
    let (document, _) = trading()?;
    let shop = document.apps.first().ok_or(Failure::Missing("app"))?;
    let bound = Bindings::new(&earlier).get(&View::local(&document), shop.connection(&literal!(Key, "mail")).ok_or(Failure::Missing("resource"))?);
    assert_matches!(bound, Err(PlanError::Unbound { owner }) if owner.to_string() == "queue:mail");
    Ok(())
}

// --- [ENDPOINTS]

#[rstest]
#[case::of_a_router(
    DatabaseEndpoint { pool: Some(Pool::Routed), ..database("main.example") }, "shop_db", ["main.example:5432/shop_db", "main.example:5432/shop_db~tx", "main.example:5432/shop_db~ro"]
)]
#[case::of_a_pooler_beside_the_server(
    DatabaseEndpoint { pool: Some(Pool::Shared { host: named("main-pgbouncer.example"), port: port(6_432) }), ..database("main.example") }, "shop_db",
    ["main.example:5432/shop_db", "main-pgbouncer.example:6432/shop_db~tx", "main-pgbouncer.example:6432/shop_db~ro"]
)]
#[case::of_the_pool_that_a_supplier_has_for_its_login(
    DatabaseEndpoint { pool: Some(supplied()), ..database("main.example") }, "shop_db", ["main.example:5432/shop_db", "pool.example:25061/shop-pool", "main.example:5432/shop_db"]
)]
#[case::under_the_login_that_a_rotation_made(database("main.example"), "successor", ["main.example:5432/shop_db"; 3])]
fn a_program_gets_the_urls(#[case] endpoint: DatabaseEndpoint, #[case] user: &str, #[case] want: [&str; 3]) -> Result<(), Failure> {
    let hush = SecretString::from("hush");
    let credentials = BTreeMap::from([("shop_db", Credential::Login(Login { user, password: &hush })), ("shop_db_read", Credential::Login(Login { user: "shop_db_read", password: &hush }))]);
    let serving = Serving { endpoint: Some(Endpoint::Database(endpoint)), credentials };
    let values = serving.values(&literal!(Name, "main"), ("shop_db", "shop_db"), "", [Property::Url, Property::PoolUrl, Property::ReadUrl])?;
    let want = iter::zip([(Property::Url, user), (Property::PoolUrl, user), (Property::ReadUrl, "shop_db_read")], want);
    let want = want.map(|((property, user), address)| (property, format!("postgresql://{user}:hush@{address}?sslmode=disable")));
    assert_eq!(values.into_iter().map(|(property, value)| (property, value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>(), want.collect());
    Ok(())
}

#[rstest]
#[case::its_login(Some(database("main.example")), &[], Property::Url, &[IssuedValue::Login])]
#[case::its_endpoint(None, &["shop_db"], Property::Url, &[IssuedValue::Endpoint])]
#[case::both(None, &[], Property::Url, &[IssuedValue::Endpoint, IssuedValue::Login])]
#[case::the_pool_of_the_login(Some(DatabaseEndpoint { pool: Some(Pool::Named(BTreeMap::new())), ..database("main.example") }), &["shop_db"], Property::PoolUrl, &[IssuedValue::Endpoint])]
fn a_connection_waits_until_its_server_has_issued(#[case] endpoint: Option<DatabaseEndpoint>, #[case] logins: &[&str], #[case] property: Property, #[case] want: &[IssuedValue]) {
    let hush = SecretString::from("hush");
    let credentials = logins.iter().map(|&user| (user, Credential::Login(Login { user, password: &hush }))).collect();
    let serving = Serving { endpoint: endpoint.map(Endpoint::Database), credentials };
    let answer = serving.values(&literal!(Name, "main"), ("shop_db", "shop_db"), "/authorities/", [property]);
    assert_matches!(answer, Err(PlanError::Unissued { producer, values }) if producer == Address::from(Segment::Instance(literal!(Name, "main"))) && values.iter().eq(want));
}

#[test]
fn a_program_gets_one_file_for_the_certificates_that_its_environment_shares() -> Result<(), Failure> {
    let (document, instances) = trading()?;
    let (records, app) = (Records::new(&instances), document.apps.first().ok_or(Failure::Missing("app"))?);
    let certified = |certificate: &str| reached(Transport::Tls(Trust::Authority(certificate.to_owned())), "secure.example", port(443));
    let servers = records.servers(&instances, |instance| {
        let certificate = if instance.category == ServiceKind::Resource(ResourceKind::Cache) { "shared" } else { instance.name.as_ref() };
        Endpoint::new(instance.category, &[(instance.hosting.to_string(), certified(certificate))].into())
    });
    let servers = Servers { bundle: Some("shared".to_owned()), workloads: [(web("desk"), certified("shared"))].into(), ..servers };
    let variables = read(&View::local(&document), app, &instances, &servers)?;
    let files = ["DB", "FILES", "SESSIONS", "DESK"].map(|request| variables.get(&format!("ZIRBANA_{request}_AUTHORITY")).map(String::as_str));
    let [database, bucket, shared] = ["main-app-shop-db.pem", "bucket-app-shop-files.pem", "environment.crt"].map(|file| format!("/etc/ssl/authorities/{file}"));
    assert_eq!(files, [&database, &bucket, &shared, &shared].map(|file| Some(file.as_str())));
    let verified = variables.get("ZIRBANA_DB_URL").and_then(|url| url.split_once('?')).map(|(_, parameters)| parameters.to_owned());
    assert_eq!(verified, Some(format!("sslmode=verify-full&sslrootcert={database}")));
    let certificates = servers.certificates();
    assert_eq!([database, bucket, shared].map(|file| certificates.get(&file).map(String::as_str)), ["main-app-shop-db", "bucket-app-shop-files", "shared"].map(Some));
    Ok(())
}

#[rstest]
#[case::nobody_else(&[], Some(&[][..]))]
#[case::all_in_one_mesh(&[&[("one.mesh", false), ("one.plain", true)][..], &[("two.mesh", false)]], Some(&[("one.mesh", false), ("two.mesh", false)][..]))]
#[case::one_outside_the_mesh(&[&[("one.mesh", false), ("one.mesh", true)][..], &[("two.plain", true)]], Some(&[("one.mesh", true), ("two.plain", true)][..]))]
#[case::one_without_a_certificate(&[&[("one.mesh", false)][..], &[("two.plain", true)]], None)]
fn servers_are_dialed_alike_with_tls_to_all_or_to_none(#[case] offered: &[&[(&str, bool)]], #[case] want: Option<&[(&str, bool)]>) {
    let endpoint = |&(host, is_encrypted): &(&str, bool)| DatabaseEndpoint { tls: if is_encrypted { Transport::Tls(Trust::Authority("ours".to_owned())) } else { Transport::Plain }, ..database(host) };
    let alike = DatabaseEndpoint::alike(offered.iter().map(|server| server.iter().map(endpoint).collect()).collect());
    let dialed = alike.map(|servers| servers.into_iter().map(|DatabaseEndpoint { host, tls, .. }| (host.to_string(), tls != Transport::Plain)).collect_vec());
    assert_eq!(dialed, want.map(|want| want.iter().map(|&(host, is_encrypted)| (host.to_owned(), is_encrypted)).collect_vec()));
}
