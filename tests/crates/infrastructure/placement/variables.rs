use core::assert_matches;
use core::net::Ipv6Addr;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use zirbana::errors::{InvalidValue, Subject};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::reference::{Id, Kind, Owner};
use zirbana::resource::connection::Property;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Access, Bindings, Connection, Credential, HostedEndpoint, NamedPool, PostgresPool, ServiceEndpoint, Serving, Tls, outputs};
use zirbana_placement::resources::{Os, resolved};
use zirbana_placement_tests::{observed, solved};
use zirbana_project_tests::decode;

use crate::{Failure, process};

// --- [TYPES] ---------------------------------------------------------------------------

struct Held {
    password: SecretString,
    secret: SecretString,
    app: Name,
    queue: Owner,
    sender: Owner,
    home: Owner,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn loopback(ports: &[(u16, u16)]) -> BTreeMap<NonZero<u16>, NonZero<u16>> { ports.iter().filter_map(|&(container, published)| Some((NonZero::new(container)?, NonZero::new(published)?))).collect() }

fn named(instance: &Name) -> Subject { Subject::Named { kind: Kind::Instance, name: instance.clone() } }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::prefix(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Prefix { native_name: "shop_cache", password: &held.password } },
    ServiceEngine::Valkey,
    ServiceKind::Cache,
    &[(6379, 50004)],
    &[
        (Property::Host, "127.0.0.1"),
        (Property::Port, "50004"),
        (Property::User, "shop_cache"),
        (Property::Password, "q8Lr2VxT"),
        (Property::Prefix, "shop_cache:"),
        (Property::Url, "redis://shop_cache:q8Lr2VxT@127.0.0.1:50004"),
        (Property::Tls, "false"),
    ]
)]
#[case::bucket(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Bucket { native_name: "shop-files", id: &held.password, secret: &held.secret } },
    ServiceEngine::Seaweedfs,
    ServiceKind::ObjectStorage,
    &[(8333, 50003)],
    &[
        (Property::Endpoint, "http://127.0.0.1:50003"),
        (Property::Region, "us-east-1"),
        (Property::Bucket, "shop-files"),
        (Property::AccessKeyId, "q8Lr2VxT"),
        (Property::SecretAccessKey, "e5Tg1NkV"),
        (Property::ForcePathStyle, "true"),
        (Property::RequestChecksumCalculation, "WHEN_REQUIRED"),
        (Property::Tls, "false"),
    ]
)]
#[case::queue(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Queue { name: &held.queue, role: &held.sender, database: &held.home, password: &held.password } },
    ServiceEngine::Postgres,
    ServiceKind::Queue,
    &[(5432, 50001), (6432, 50002)],
    &[
        (Property::Store, "postgres"),
        (Property::Url, "postgresql://shop_mailer:q8Lr2VxT@127.0.0.1:50001/billing_db?sslmode=disable"),
        (Property::PoolUrl, "postgresql://shop_mailer:q8Lr2VxT@127.0.0.1:50002/billing_db?sslmode=disable"),
        (Property::Name, "mail"),
        (Property::Tls, "false")
    ]
)]
#[case::stream(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Stream { native_name: "shop_events", app: &held.app, password: &held.password } },
    ServiceEngine::Postgres,
    ServiceKind::Stream,
    &[(5432, 50001), (6432, 50002)],
    &[
        (Property::Store, "postgres"),
        (Property::Url, "postgresql://shop_events:q8Lr2VxT@127.0.0.1:50001/shop_events?sslmode=disable"),
        (Property::PoolUrl, "postgresql://shop_events:q8Lr2VxT@127.0.0.1:50002/shop_events?sslmode=disable"),
        (Property::Name, "shop_events"),
        (Property::App, "shop"),
        (Property::Tls, "false"),
    ]
)]
fn each_connection_reaches_its_part_at_the_loopback_port_of_the_unit_it_names(
    #[case] connection: for<'held> fn(&'held Held) -> Connection<'held>,
    #[case] engine: ServiceEngine,
    #[case] category: ServiceKind,
    #[case] ports: &[(u16, u16)],
    #[case] want: &[(Property, &str)],
) -> Result<(), Failure> {
    let (shop, billing) = (Id::try_from(Name::try_new("shop")?)?, Id::try_from(Name::try_new("billing")?)?);
    let held = Held {
        password: SecretString::from("q8Lr2VxT"),
        secret: SecretString::from("e5Tg1NkV"),
        app: shop.name().clone(),
        queue: Owner::Backend { name: Name::try_new("mail")? },
        sender: Owner::App { app: shop, key: "mailer".parse()? },
        home: Owner::App { app: billing, key: "db".parse()? },
    };
    let values = outputs(connection(&held), category, &Name::try_new("main")?, engine, &loopback(ports))?;
    let given = values.iter().map(|(property, value)| (*property, value.expose_secret())).sorted_unstable().collect::<Vec<_>>();
    assert_eq!(given, want.iter().copied().sorted_unstable().collect::<Vec<_>>(), "{engine} at {ports:?}");
    Ok(())
}

#[test]
fn app_connections_keep_peer_endpoints_roles_and_other_apps_credentials_separate() -> Result<(), Failure> {
    let document = decode(
        r#"{"schema":"<version>","backend":"studio","apps":[
        {"id":"app:shop","source":{"node":{"folder":"./shop"}},"resources":{"db":{"postgres":{}},"assets":{"bucket":{}}}},
        {"id":"app:billing","source":{"node":{"folder":"./billing"}},"resources":{"db":{"postgres":{}}}}
    ],"environments":[{
        "id":"environment:production",
        "machines":[{"id":"machine:app","capacity":{"ssh":{"host":"192.0.2.10"}}}],
        "hosted":["cloudflare.r2"]
    }]}"#,
    )?;
    let (shop, billing) = (document.apps.first().ok_or(Failure::App)?, document.apps.get(1).ok_or(Failure::App)?);
    let environment = document.environments.first().ok_or(Failure::Environment)?;
    let placement = solved(&document, environment, observed(environment))?;
    let bindings = Bindings::new(&placement.resources.instances);
    let writer = SecretString::from("writer/key");
    let reader = SecretString::from("reader@key");
    let foreign = SecretString::from("billing-key");
    let object_id = SecretString::from("object-id");
    let object_key = SecretString::from("object-key");
    let (instance, sibling) = (Name::try_new("main-app-shop-db")?, Name::try_new("main-app-billing-db")?);
    let bucket = Name::try_new("object-storage-app-shop-assets")?;
    let ports = loopback(&[(5432, 40_001), (6432, 40_002)]);
    let billing_ports = loopback(&[(5432, 41_001), (6432, 41_002)]);
    let private_hosts = BTreeMap::from([(instance.clone(), Ipv6Addr::new(0xFD00, 0x30, 0, 0, 0, 0, 0, 8).into())]);
    let hosted = HostedEndpoint {
        host: url::Host::Domain("write.postgres.example".to_owned()),
        port: const { NonZero::new(15432).unwrap() },
        pool: Some(PostgresPool::Named(BTreeMap::from([(
            "shop_db".to_owned(),
            BTreeMap::from([(
                "shop_db".to_owned(),
                NamedPool { host: url::Host::Domain("pool.postgres.example".to_owned()), port: const { NonZero::new(16432).unwrap() }, database: "shop-pool".to_owned() },
            )]),
        )]))),
        reader: Some((url::Host::Domain("read.postgres.example".to_owned()), const { NonZero::new(25432).unwrap() })),
        region: None,
        tls: Tls::VerifyFull,
    };
    let objects = HostedEndpoint {
        host: url::Host::Domain("account.r2.example".to_owned()),
        port: const { NonZero::new(443).unwrap() },
        pool: None,
        reader: None,
        region: Some("auto".to_owned()),
        tls: Tls::Require,
    };
    let mut records = BTreeMap::from([
        (
            sibling.clone(),
            Serving {
                endpoint: ServiceEndpoint::Machine(&billing_ports),
                credentials: BTreeMap::from([("billing_db", Credential::Password(&foreign)), ("shop_db_read", Credential::Password(&foreign))]),
            },
        ),
        (bucket, Serving { endpoint: ServiceEndpoint::Hosted(&objects), credentials: BTreeMap::from([("shop-assets", Credential::Key { id: &object_id, secret: &object_key })]) }),
        (
            instance.clone(),
            Serving {
                endpoint: ServiceEndpoint::Machine(&ports),
                credentials: BTreeMap::from([("shop_db", Credential::Password(&writer)), ("shop_db_read", Credential::Password(&reader)), ("billing_db_read", Credential::Password(&reader))]),
            },
        ),
    ]);
    let machine = ServiceEndpoint::Machine(&ports);
    let cases = [
        (machine, Access::Bridge { proxy: None }, "main-app-shop-db", "5432", "main-app-shop-db:5432", "main-app-shop-db-pgbouncer:6432/shop_db", "main-app-shop-db:5432", "disable", "false"),
        (machine, Access::Loopback, "127.0.0.1", "40001", "127.0.0.1:40001", "127.0.0.1:40002/shop_db", "127.0.0.1:40001", "disable", "false"),
        (machine, Access::Private { proxy: None, hosts: &private_hosts }, "fd00:30::8", "40001", "[fd00:30::8]:40001", "[fd00:30::8]:40002/shop_db", "[fd00:30::8]:40001", "disable", "false"),
        (
            ServiceEndpoint::Hosted(&hosted),
            Access::Loopback,
            "write.postgres.example",
            "15432",
            "write.postgres.example:15432",
            "pool.postgres.example:16432/shop-pool",
            "read.postgres.example:25432",
            "verify-full",
            "true",
        ),
    ];
    for (endpoint, access, host, port, direct, pooled, reader_address, sslmode, tls) in cases {
        records.get_mut(&instance).ok_or(Failure::Missing("shop database record"))?.endpoint = endpoint;
        let values = bindings.connect(&document, shop, &records, access, &BTreeMap::new()).map_err(Failure::Bindings)?;
        let want = [
            ("ZIRBANA_ASSETS_ENDPOINT", "https://account.r2.example".to_owned()),
            ("ZIRBANA_ASSETS_REGION", "auto".to_owned()),
            ("ZIRBANA_ASSETS_BUCKET", "shop-assets".to_owned()),
            ("ZIRBANA_ASSETS_ACCESS_KEY_ID", "object-id".to_owned()),
            ("ZIRBANA_ASSETS_SECRET_ACCESS_KEY", "object-key".to_owned()),
            ("ZIRBANA_ASSETS_TLS", "true".to_owned()),
            ("ZIRBANA_ASSETS_FORCE_PATH_STYLE", "true".to_owned()),
            ("ZIRBANA_ASSETS_REQUEST_CHECKSUM_CALCULATION", "WHEN_REQUIRED".to_owned()),
            ("ZIRBANA_DB_HOST", host.to_owned()),
            ("ZIRBANA_DB_PORT", port.to_owned()),
            ("ZIRBANA_DB_USER", "shop_db".to_owned()),
            ("ZIRBANA_DB_PASSWORD", "writer/key".to_owned()),
            ("ZIRBANA_DB_DATABASE", "shop_db".to_owned()),
            ("ZIRBANA_DB_TLS", tls.to_owned()),
            ("ZIRBANA_DB_POOL_URL", format!("postgresql://shop_db:writer%2Fkey@{pooled}?sslmode={sslmode}")),
            ("ZIRBANA_DB_READ_URL", format!("postgresql://shop_db_read:reader%40key@{reader_address}/shop_db?sslmode={sslmode}")),
            ("ZIRBANA_DB_URL", format!("postgresql://shop_db:writer%2Fkey@{direct}/shop_db?sslmode={sslmode}")),
        ];
        let got = values.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())).counts();
        assert_eq!(got, want.iter().map(|(name, value)| (*name, value.as_str())).counts(), "{access:?}");
    }
    let billing = bindings.connect(&document, billing, &records, Access::Loopback, &BTreeMap::new());
    assert_matches!(billing, Err(refusals) if matches!(
        refusals.as_ref().as_slice(),
        [PlanError::Unconnected { subject, reason }] if **subject == named(&sibling) && reason.contains("billing_db_read")
    ));
    Ok(())
}

#[test]
fn a_process_connection_prefers_its_observed_socket_and_rejects_a_zero_port() -> Result<(), Failure> {
    let document = decode(
        r#"{"schema":"<version>","backend":"studio","apps":[
        {"id":"app:studio","source":{"node":{"folder":"./studio"}},"resources":{"catalog":{"app":"app:catalog","process":"api"}}},
        {"id":"app:catalog","source":{"node":{"folder":"./catalog"}},"processes":{"api":{"port":8080}}}
    ]}"#,
    )?;
    let app = document.apps.first().ok_or(Failure::App)?;
    let target = process("catalog", "api")?;
    let resources = resolved(&document, Os::Linux).map_err(PlanError::Refused)?;
    let bindings = Bindings::new(&resources.instances);
    let access = Access::Bridge { proxy: None };
    let observed_host = Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 7);
    for (processes, host, port, url) in [
        (BTreeMap::new(), "catalog.api", "8080", "http://catalog.api:8080/"),
        (BTreeMap::from([(target.clone(), (observed_host, 37_001).into())]), "2001:db8::7", "37001", "http://[2001:db8::7]:37001/"),
    ] {
        let values = bindings.connect(&document, app, &BTreeMap::new(), access, &processes).map_err(Failure::Bindings)?;
        let got = values.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())).counts();
        let want = [("ZIRBANA_CATALOG_HOST", host), ("ZIRBANA_CATALOG_PORT", port), ("ZIRBANA_CATALOG_URL", url)].into_iter().counts();
        assert_eq!(got, want, "{processes:?}");
    }
    let missing_port = BTreeMap::from([(target.clone(), (observed_host, 0).into())]);
    assert_matches!(
        bindings.connect(&document, app, &BTreeMap::new(), access, &missing_port),
        Err(faults) if matches!(faults.as_ref().as_slice(), [PlanError::Unconnected { subject, .. }] if **subject == Subject::Process(target))
    );
    Ok(())
}

#[rstest]
#[case::both_units_missing(&[], "5432, 6432")]
fn connection_whose_record_holds_no_loopback_port_for_a_unit_is_refused_naming_every_missing_port(#[case] kept: &[(u16, u16)], #[case] missing: &str) -> Result<(), InvalidValue> {
    let (password, instance) = (SecretString::from("q8Lr2VxT"), Name::try_new("main")?);
    let unported =
        outputs(Connection::Database { native_name: "shop_db", password: &password, reader: &password }, ServiceKind::RelationalDatabase, &instance, ServiceEngine::Postgres, &loopback(kept));
    assert_matches!(&unported, Err(PlanError::Unconnected { subject, reason }) if **subject == named(&instance) && reason.ends_with(missing), "a database whose record keeps {kept:?}");
    Ok(())
}

#[test]
fn only_an_app_that_reaches_the_bucket_needs_its_proxy() -> Result<(), Failure> {
    let document = decode(
        r#"{"schema":"<version>","backend":"studio","apps":[
        {"id":"app:shop","source":{"node":{"folder":"./shop"}},"resources":{"files":{"bucket":{}}}},
        {"id":"app:blog","source":{"node":{"folder":"./blog"}},"resources":{"cache":"cache"}}
    ]}"#,
    )?;
    let resources = resolved(&document, Os::Linux).map_err(PlanError::Refused)?;
    let bindings = Bindings::new(&resources.instances);
    let scopes = document
        .apps
        .iter()
        .map(|app| {
            let categories = bindings.needed(app).into_iter().map(|instance| instance.category).collect::<Vec<_>>();
            (app.id.name().as_ref(), categories)
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(scopes, BTreeMap::from([("blog", vec![ServiceKind::Cache]), ("shop", vec![ServiceKind::ObjectStorage, ServiceKind::ReverseProxy]),]));
    Ok(())
}
