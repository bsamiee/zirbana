use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeMap;

use rstest::rstest;
use secrecy::{ExposeSecret, SecretString};
use uuid::Uuid;
use zirbana_deployment::observation::telemetry::Instrumentation;
use zirbana_document::catalog::{Member, Property};
use zirbana_document::category::Category;
use zirbana_document::error::{DocumentError, Refusal};
use zirbana_document::host::Os;
use zirbana_document::identity::{Id, Owner};
use zirbana_document::names::Name;
use zirbana_plan::connection::{Access, Connection, Credential, InstancePort, Serving, connected, needed, outputs};
use zirbana_plan::error::PlanError;
use zirbana_plan::resources::resolved;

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

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Plan(#[from] PlanError),
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("a case states no app")]
    Unstated,
    #[error("the local fixture was refused: {0:?}")]
    Local(nonempty_collections::NEVec<Refusal>),
    #[error("the app has unresolved bindings: {0:?}")]
    Bindings(nonempty_collections::NEVec<PlanError>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn loopback(ports: &[(u16, u16)]) -> BTreeMap<NonZero<u16>, NonZero<u16>> { ports.iter().filter_map(|&(container, published)| Some((NonZero::new(container)?, NonZero::new(published)?))).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::prefix(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Prefix { spelling: "shop_cache", password: &held.password } },
    Member::Valkey,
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
    &[(8333, 50003)],
    &[
        (Property::Endpoint, "http://127.0.0.1:50003"),
        (Property::Region, "us-east-1"),
        (Property::Bucket, "shop-files"),
        (Property::AccessKeyId, "q8Lr2VxT"),
        (Property::SecretAccessKey, "e5Tg1NkV"),
        (Property::Tls, "false"),
    ]
)]
#[case::queue(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Queue { name: &held.queue, role: &held.sender, database: &held.home, password: &held.password } },
    Member::Postgres,
    &[(5432, 50001), (6432, 50002)],
    &[(Property::Store, "postgres"), (Property::Url, "postgresql://shop_mailer:q8Lr2VxT@127.0.0.1:50002/billing_db?sslmode=disable"), (Property::Name, "mail"), (Property::Tls, "false")]
)]
#[case::stream(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Stream { spelling: "shop_events", app: &held.app, password: &held.password } },
    Member::Postgres,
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
    let given = outputs(connection(&held), &Name::try_new("main")?, member, &loopback(ports))?.into_iter().map(|(property, value)| (property, value.expose_secret().to_owned())).collect::<Vec<_>>();
    let want = want.iter().map(|&(property, value)| (property, value.to_owned())).collect::<Vec<_>>();
    assert_eq!(given.into_iter().collect::<BTreeMap<_, _>>(), want.into_iter().collect::<BTreeMap<_, _>>(), "{member} at {ports:?}");
    Ok(())
}

#[test]
fn app_connections_keep_peer_endpoints_roles_and_other_apps_credentials_separate() -> Result<(), Failure> {
    let document = decode(
        r#"{"schema":"<version>","backend":"studio","apps":[
        {"id":"app:shop","source":{"node":{"folder":"./shop"}},"needs":{"db":{"postgres":{}}}},
        {"id":"app:billing","source":{"node":{"folder":"./billing"}},"needs":{"db":{"postgres":{}}}}
    ]}"#,
    )?;
    let app = document.apps.iter().find(|app| app.id.name().as_ref() == "shop").ok_or(Failure::Unstated)?;
    let resources = resolved(&document, Os::Linux).map_err(Failure::Local)?;
    let writer = SecretString::from("writer/key");
    let reader = SecretString::from("reader@key");
    let foreign = SecretString::from("billing-key");
    let credentials = BTreeMap::from([("shop_db", Credential::Password(&writer)), ("shop_db_read", Credential::Password(&reader))]);
    let other = BTreeMap::from([("billing_db", Credential::Password(&foreign)), ("billing_db_read", Credential::Password(&foreign))]);
    let (instance, sibling) = (Name::try_new("main-app-shop-db")?, Name::try_new("main-app-billing-db")?);
    let ports = loopback(&[(5432, 40_001), (6432, 40_002)]);
    let billing_ports = loopback(&[(5432, 41_001), (6432, 41_002)]);
    let records = BTreeMap::from([(instance.clone(), Serving { ports: &ports, credentials }), (sibling, Serving { ports: &billing_ports, credentials: other })]);
    let private_hosts = BTreeMap::from([(instance, "fd00:30::8".parse().unwrap())]);
    let cases = [
        (Access::Bridge { proxy: None }, "main-app-shop-db:5432", "main-app-shop-db-pgbouncer:6432", "main-app-shop-db", "5432"),
        (Access::Loopback, "127.0.0.1:40001", "127.0.0.1:40002", "127.0.0.1", "40001"),
        (Access::Private { proxy: None, hosts: &private_hosts }, "[fd00:30::8]:40001", "[fd00:30::8]:40002", "fd00:30::8", "40001"),
    ];
    for (access, direct, pooled, host, port) in cases {
        let values = connected(&document, app, &resources.instances, &records, access).map_err(Failure::Bindings)?;
        let want = BTreeMap::from([
            ("ZIRBANA_DB_HOST", host.to_owned()),
            ("ZIRBANA_DB_PORT", port.to_owned()),
            ("ZIRBANA_DB_USER", "shop_db".to_owned()),
            ("ZIRBANA_DB_PASSWORD", "writer/key".to_owned()),
            ("ZIRBANA_DB_DATABASE", "shop_db".to_owned()),
            ("ZIRBANA_DB_TLS", "false".to_owned()),
            ("ZIRBANA_DB_POOL_URL", format!("postgresql://shop_db:writer%2Fkey@{pooled}/shop_db?sslmode=disable")),
            ("ZIRBANA_DB_READ_URL", format!("postgresql://shop_db_read:reader%40key@{direct}/shop_db?sslmode=disable")),
            ("ZIRBANA_DB_URL", format!("postgresql://shop_db:writer%2Fkey@{direct}/shop_db?sslmode=disable")),
        ]);
        assert_eq!(values.len(), want.len());
        assert_eq!(values.iter().map(|(name, value)| (name.as_ref(), value.expose_secret().to_owned())).collect::<BTreeMap<_, _>>(), want, "{access:?}");
    }
    Ok(())
}

#[rstest]
#[case::pooler_alone_missing(&[(5432, 50001)], &[const { NonZero::new(6432).unwrap() }])]
#[case::both_units_missing(&[], &[const { NonZero::new(5432).unwrap() }, const { NonZero::new(6432).unwrap() }])]
fn connection_whose_record_holds_no_loopback_port_for_a_unit_is_refused_naming_every_missing_port(#[case] kept: &[(u16, u16)], #[case] missing: &[NonZero<u16>]) -> Result<(), Refusal> {
    let (password, instance) = (SecretString::from("q8Lr2VxT"), Name::try_new("main")?);
    let unported = outputs(Connection::Database { spelling: "shop_db", password: &password, reader: &password }, &instance, Member::Postgres, &loopback(kept));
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
    let resources = resolved(&document, Os::Linux).map_err(Failure::Local)?;
    let scopes = document
        .apps
        .iter()
        .map(|app| {
            let categories = needed(app, resources.instances.iter().collect()).into_iter().map(|instance| instance.category).collect::<Vec<_>>();
            (app.id.name().as_ref(), categories)
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(scopes, BTreeMap::from([("blog", vec![Category::Cache]), ("shop", vec![Category::ObjectStorage, Category::ReverseProxy]),]));
    Ok(())
}

#[rstest]
#[case::node(r#"{"node":{"folder":"./apps/portfolio"}}"#, Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")))]
#[case::python(r#"{"python":{"folder":"./apps/portfolio"}}"#, Some(("OTEL_PYTHON_LOG_CORRELATION", "true")))]
#[case::rust(r#"{"rust":{"folder":"./apps/portfolio"}}"#, None)]
fn telemetry_preserves_runtime_configuration_and_release_identity(#[case] source: &str, #[case] runtime: Option<(&str, &str)>) -> Result<(), Failure> {
    let document = decode(&format!(
        r#"{{"schema":"<version>","backend":"studio","telemetry":{{"endpoint":"https://collector.example.net/otlp","protocol":"grpc","metrics":{{"endpoint":"https://prometheus.example.net/api/v1/otlp/v1/metrics","protocol":"http/protobuf"}}}},"apps":[{{"id":"app:portfolio","source":{source}}}]}}"#
    ))?;
    let app = document.apps.first().ok_or(Failure::Unstated)?;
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
    let deployment = Instrumentation {
        environment: "review, blue=25%",
        revision: Some(Uuid::parse_str(revision).unwrap()),
        process: Some("portfolio.web"),
        settings: document.telemetry.as_ref(),
        ..instrumentation
    };
    let given = deployment.variables(&app.source).into_iter().collect::<BTreeMap<_, _>>();
    assert_eq!(given.get("OTEL_EXPORTER_OTLP_ENDPOINT").map(String::as_str), Some("https://collector.example.net/otlp"));
    assert_eq!(given.get("OTEL_EXPORTER_OTLP_PROTOCOL").map(String::as_str), Some("grpc"));
    assert_eq!(given.get("OTEL_EXPORTER_OTLP_METRICS_ENDPOINT").map(String::as_str), Some("https://prometheus.example.net/api/v1/otlp/v1/metrics"));
    assert_eq!(given.get("OTEL_EXPORTER_OTLP_METRICS_PROTOCOL").map(String::as_str), Some("http/protobuf"));
    assert!(!given.contains_key("OTEL_EXPORTER_OTLP_TRACES_ENDPOINT"));
    let attributes = given.get("OTEL_RESOURCE_ATTRIBUTES").expect("application resource attributes");
    assert_eq!(
        attributes.split(',').collect::<std::collections::BTreeSet<_>>(),
        std::collections::BTreeSet::from([
            "service.namespace=studio",
            "deployment.environment.name=review%2C%20blue%3D25%25",
            "service.instance.id=portfolio.4242",
            "zirbana.application=portfolio.web",
            &format!("service.version={revision}"),
            &format!("deployment.id={revision}"),
        ])
    );
    Ok(())
}
