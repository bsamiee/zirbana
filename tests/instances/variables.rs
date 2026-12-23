use core::assert_matches;
use core::net::Ipv6Addr;
use core::num::NonZero;
use std::collections::BTreeMap;

use itertools::Itertools;
use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana::errors::Refusal;
use zirbana::host::Os;
use zirbana::names::Name;
use zirbana::reference::{Id, Owner};
use zirbana::resource::connection::Property;
use zirbana::service::ServiceKind;
use zirbana_deployment::observation::telemetry::Instrumentation;
use zirbana_placement::PlanError;
use zirbana_placement::catalog::{InstancePort, Member};
use zirbana_placement::connection::{Access, Bindings, Connection, Credential, HostedEndpoint, NamedPool, PostgresPool, ServiceEndpoint, Serving, Tls, outputs};
use zirbana_placement::resources::resolved;

use super::{Failure, observed, process, solved};
use crate::document::decode;

// --- [MODELS] --------------------------------------------------------------------------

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

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::prefix(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Prefix { spelling: "shop_cache", password: &held.password } },
    Member::Valkey,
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
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Bucket { spelling: "shop-files", id: &held.password, secret: &held.secret } },
    Member::Seaweedfs,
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
    Member::Postgres,
    ServiceKind::Queue,
    &[(5432, 50001), (6432, 50002)],
    &[(Property::Store, "postgres"), (Property::Url, "postgresql://shop_mailer:q8Lr2VxT@127.0.0.1:50002/billing_db?sslmode=disable"), (Property::Name, "mail"), (Property::Tls, "false")]
)]
#[case::stream(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Stream { spelling: "shop_events", app: &held.app, password: &held.password } },
    Member::Postgres,
    ServiceKind::Stream,
    &[(5432, 50001), (6432, 50002)],
    &[
        (Property::Store, "postgres"),
        (Property::Url, "postgresql://shop_events:q8Lr2VxT@127.0.0.1:50002/shop_events?sslmode=disable"),
        (Property::Name, "shop_events"),
        (Property::App, "shop"),
        (Property::Tls, "false"),
    ]
)]
fn each_connection_reaches_its_part_at_the_loopback_port_of_the_unit_it_names(
    #[case] connection: for<'held> fn(&'held Held) -> Connection<'held>,
    #[case] member: Member,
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
    let values = outputs(connection(&held), category, &Name::try_new("main")?, member, &loopback(ports))?;
    let given = values.iter().map(|(property, value)| (*property, value.expose_secret())).sorted_unstable().collect::<Vec<_>>();
    assert_eq!(given, want.iter().copied().sorted_unstable().collect::<Vec<_>>(), "{member} at {ports:?}");
    Ok(())
}

#[test]
fn app_connections_keep_peer_endpoints_roles_and_other_apps_credentials_separate() -> Result<(), Failure> {
    let document = decode(
        r#"{"schema":"<version>","backend":"studio","apps":[
        {"id":"app:shop","source":{"node":{"folder":"./shop"}},"needs":{"db":{"postgres":{}},"assets":{"bucket":{}}}},
        {"id":"app:billing","source":{"node":{"folder":"./billing"}},"needs":{"db":{"postgres":{}}}}
    ],"environments":[{
        "id":"environment:production",
        "machines":[{"id":"machine:app","capacity":{"ssh":{"host":"192.0.2.10"}}}],
        "forms":["cloudflare.r2"]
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
        [PlanError::Unlogged { instance: target, spelling }] if target == &sibling && spelling == "billing_db_read"
    ));
    Ok(())
}

#[test]
fn a_process_connection_prefers_its_observed_socket_and_rejects_a_zero_port() -> Result<(), Failure> {
    let document = decode(
        r#"{"schema":"<version>","backend":"studio","apps":[
        {"id":"app:studio","source":{"node":{"folder":"./studio"}},"needs":{"catalog":{"app":"app:catalog","process":"api"}}},
        {"id":"app:catalog","source":{"node":{"folder":"./catalog"}},"processes":{"api":{"port":8080}}}
    ]}"#,
    )?;
    let app = document.apps.first().ok_or(Failure::App)?;
    let target = process("catalog", "api")?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Declaration)?;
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
        Err(faults) if matches!(faults.as_ref().as_slice(), [PlanError::ProcessPort(reference)] if reference == &target)
    );
    Ok(())
}

#[rstest]
#[case::pooler_alone_missing(&[(5432, 50001)], &[const { NonZero::new(6432).unwrap() }])]
#[case::both_units_missing(&[], &[const { NonZero::new(5432).unwrap() }, const { NonZero::new(6432).unwrap() }])]
fn connection_whose_record_holds_no_loopback_port_for_a_unit_is_refused_naming_every_missing_port(#[case] kept: &[(u16, u16)], #[case] missing: &[NonZero<u16>]) -> Result<(), Refusal> {
    let (password, instance) = (SecretString::from("q8Lr2VxT"), Name::try_new("main")?);
    let unported = outputs(Connection::Database { spelling: "shop_db", password: &password, reader: &password }, ServiceKind::RelationalDatabase, &instance, Member::Postgres, &loopback(kept));
    let want = missing.iter().map(|&port| InstancePort { instance: instance.clone(), port }).collect::<Vec<_>>();
    assert_matches!(&unported, Err(PlanError::Unported { ports }) if ports.iter().eq(&want), "a database whose record keeps {kept:?}");
    Ok(())
}

#[test]
fn only_an_app_that_reaches_the_bucket_needs_its_proxy() -> Result<(), Failure> {
    let document = decode(
        r#"{"schema":"<version>","backend":"studio","apps":[
        {"id":"app:shop","source":{"node":{"folder":"./shop"}},"needs":{"files":{"bucket":{}}}},
        {"id":"app:blog","source":{"node":{"folder":"./blog"}},"needs":{"cache":"cache"}}
    ]}"#,
    )?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Declaration)?;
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

#[rstest]
#[case::node(r#"{"node":{"folder":"./apps/portfolio"}}"#, Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")))]
#[case::python(r#"{"python":{"folder":"./apps/portfolio"}}"#, Some(("OTEL_PYTHON_LOG_CORRELATION", "true")))]
#[case::rust(r#"{"rust":{"folder":"./apps/portfolio"}}"#, None)]
fn telemetry_preserves_runtime_configuration_and_release_identity(#[case] source: &str, #[case] runtime: Option<(&str, &str)>) -> Result<(), Failure> {
    let document = decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","telemetry":{{
            "endpoint":"https://collector.example.net/otlp","protocol":"grpc",
            "metrics":{{"endpoint":"https://prometheus.example.net/api/v1/otlp/v1/metrics","protocol":"http/protobuf"}},
            "logs":{{"endpoint":"https://logs.example.net:4317"}}
        }},"apps":[{{"id":"app:portfolio","source":{source}}}]}}"#
    ))?;
    let app = document.apps.first().ok_or(Failure::App)?;
    let instrumentation =
        Instrumentation { namespace: document.backend.as_ref(), environment: "local", service: app.id.name().as_ref(), instance: "portfolio.4242", revision: None, process: None, settings: None };
    let local = instrumentation.variables(&app.source).into_iter().collect::<BTreeMap<_, _>>();
    let expected = [
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
        ("OTEL_SERVICE_NAME", "portfolio"),
        ("OTEL_RESOURCE_ATTRIBUTES", "service.namespace=studio,deployment.environment.name=local,service.instance.id=portfolio.4242"),
    ]
    .into_iter()
    .chain(runtime)
    .map(|(key, value)| (key, value.to_owned()))
    .collect::<BTreeMap<_, _>>();
    assert_eq!(local, expected);

    let revision = "a6497525-b98e-4637-9ef6-b6b5c6882ddd";
    let deployment =
        Instrumentation { environment: "review, blue=25%", revision: Some(Uuid::parse_str(revision)?), process: Some("portfolio.web"), settings: document.telemetry.as_ref(), ..instrumentation };
    let given = deployment.variables(&app.source);
    let (attributes, variables): (Vec<_>, Vec<_>) = given.iter().partition(|(name, _)| *name == "OTEL_RESOURCE_ATTRIBUTES");
    let expected_variables = [
        ("OTEL_SERVICE_NAME", "portfolio"),
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example.net/otlp"),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
        ("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT", "https://prometheus.example.net/api/v1/otlp/v1/metrics"),
        ("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL", "http/protobuf"),
        ("OTEL_EXPORTER_OTLP_LOGS_ENDPOINT", "https://logs.example.net:4317/"),
    ]
    .into_iter()
    .chain(runtime)
    .counts();
    assert_eq!(variables.into_iter().map(|(name, value)| (*name, value.as_str())).counts(), expected_variables);
    assert_eq!(
        attributes.into_iter().flat_map(|(_, value)| value.split(',')).counts(),
        [
            "service.namespace=studio",
            "deployment.environment.name=review%2C%20blue%3D25%25",
            "service.instance.id=portfolio.4242",
            "zirbana.application=portfolio.web",
            &format!("service.version={revision}"),
            &format!("deployment.id={revision}"),
        ]
        .into_iter()
        .counts()
    );
    Ok(())
}
