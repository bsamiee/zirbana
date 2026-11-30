use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::BTreeMap;

use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_document::{Category, DocumentError, Id, Member, Name, Owner, Property, Refusal};
use zirbana_plan::{Connection, Instance, InstancePort, PlanError, Share, ShareKind, needed, outputs};
use zirbana_planner::variables::local_telemetry;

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
    Document(DocumentError),
    #[error("a case states no app")]
    Unstated,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn loopback(ports: &[(u16, u16)]) -> BTreeMap<NonZero<u16>, NonZero<u16>> { ports.iter().filter_map(|(container, published)| Some((NonZero::new(*container)?, NonZero::new(*published)?))).collect() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::database(
    for<'held> |held: &'held Held| -> Connection<'held> { Connection::Database { spelling: "shop_db", password: &held.password } },
    Member::Postgres,
    &[(5432, 50001), (6432, 50002)],
    &[
        (Property::Host, "127.0.0.1"),
        (Property::Port, "50001"),
        (Property::User, "shop_db"),
        (Property::Password, "q8Lr2VxT"),
        (Property::Database, "shop_db"),
        (Property::Url, "postgresql://shop_db:q8Lr2VxT@127.0.0.1:50001/shop_db?sslmode=disable"),
        (Property::PoolUrl, "postgresql://shop_db:q8Lr2VxT@127.0.0.1:50002/shop_db?sslmode=disable"),
        (Property::ReadUrl, "postgresql://shop_db:q8Lr2VxT@127.0.0.1:50001/shop_db?sslmode=disable&options=-c%20default_transaction_read_only%3Don"),
        (Property::Tls, "false"),
    ]
)]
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
    let want = want.iter().map(|(property, value)| (*property, (*value).to_owned())).collect::<Vec<_>>();
    assert_eq!(given, want, "{member} at {ports:?}: a host process reads `127.0.0.1`, a URL at the unit its category names, and no TLS");
    Ok(())
}

#[rstest]
#[case::pooler_alone_missing(&[(5432, 50001)], &[const { NonZero::new(6432).unwrap() }])]
#[case::both_units_missing(&[], &[const { NonZero::new(5432).unwrap() }, const { NonZero::new(6432).unwrap() }])]
fn connection_whose_record_holds_no_loopback_port_for_a_unit_is_refused_naming_every_missing_port(#[case] kept: &[(u16, u16)], #[case] missing: &[NonZero<u16>]) -> Result<(), Refusal> {
    let (password, instance) = (SecretString::from("q8Lr2VxT"), Name::try_new("main")?);
    let unported = outputs(Connection::Database { spelling: "shop_db", password: &password }, &instance, Member::Postgres, &loopback(kept));
    let want = missing.iter().map(|port| InstancePort { instance: instance.clone(), port: *port }).collect::<Vec<_>>();
    assert_matches!(&unported, Err(PlanError::Unported { ports }) if ports.iter().eq(&want), "a database whose record keeps {kept:?}");
    Ok(())
}

#[test]
fn app_needs_the_reverse_proxy_beside_an_instance_it_reaches_behind_it() -> Result<(), Failure> {
    let document =
        decode(r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:shop","source":{"node":{"folder":"./apps/shop"}},"needs":{"files":{"bucket":{}}}}]}"#).map_err(Failure::Document)?;
    let app = document.apps.first().ok_or(Failure::Unstated)?;
    let share = |owner: Owner, kind| Share { spelling: "shop-files".to_owned(), owner, kind, replicas: 1 };
    let own = Owner::App { app: app.id.clone(), key: "files".parse()? };
    let other = Owner::App { app: Id::try_from(Name::try_new("blog")?)?, key: "cache".parse()? };
    let instances = vec![
        Instance { category: Category::ObjectStorage, shares: vec![share(own, ShareKind::Bucket { lock: false })], placed: Member::Seaweedfs },
        Instance { category: Category::Cache, shares: vec![share(other, ShareKind::Prefix)], placed: Member::Valkey },
        Instance { category: Category::ReverseProxy, shares: Vec::new(), placed: Member::Traefik },
    ];
    let got = needed(app, instances).into_iter().map(|instance| instance.category).collect::<Vec<_>>();
    assert_eq!(got, vec![Category::ObjectStorage, Category::ReverseProxy], "`shop` holds a bucket of object storage, which sits behind the proxy, and no cache");
    Ok(())
}

#[test]
fn app_reaching_no_instance_behind_the_proxy_needs_no_proxy() -> Result<(), Failure> {
    let document = decode(r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:shop","source":{"node":{"folder":"./apps/shop"}},"needs":{"cache":"cache"}}]}"#).map_err(Failure::Document)?;
    let app = document.apps.first().ok_or(Failure::Unstated)?;
    let own = Owner::App { app: app.id.clone(), key: "cache".parse()? };
    let instances = vec![
        Instance { category: Category::Cache, shares: vec![Share { spelling: "shop_cache".to_owned(), owner: own, kind: ShareKind::Prefix, replicas: 1 }], placed: Member::Valkey },
        Instance { category: Category::ReverseProxy, shares: Vec::new(), placed: Member::Traefik },
    ];
    let got = needed(app, instances).into_iter().map(|instance| instance.category).collect::<Vec<_>>();
    assert_eq!(got, vec![Category::Cache], "`shop` holds a cache alone");
    Ok(())
}

#[rstest]
#[case::node(r#"{"node":{"folder":"./apps/portfolio"}}"#, Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")))]
#[case::python(r#"{"python":{"folder":"./apps/portfolio"}}"#, Some(("OTEL_PYTHON_LOG_CORRELATION", "true")))]
#[case::rust(r#"{"rust":{"folder":"./apps/portfolio"}}"#, None)]
fn local_process_takes_opentelemetrys_own_variables_and_its_bases_own(#[case] source: &str, #[case] based: Option<(&str, &str)>) -> Result<(), DocumentError> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"studio","apps":[{{"id":"app:portfolio","source":{source}}}]}}"#))?;
    let given = document.apps.iter().flat_map(|app| local_telemetry(&document.backend, app, 4242)).map(|(name, value)| (name.to_owned(), value)).collect::<BTreeMap<_, _>>();
    let common = [
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "http/protobuf"),
        ("OTEL_LOGS_EXPORTER", "none"),
        ("OTEL_ATTRIBUTE_VALUE_LENGTH_LIMIT", "32768"),
        ("OTEL_SPAN_ATTRIBUTE_COUNT_LIMIT", "64"),
        ("OTEL_SPAN_EVENT_COUNT_LIMIT", "16"),
        ("OTEL_EVENT_ATTRIBUTE_COUNT_LIMIT", "16"),
        ("OTEL_SERVICE_NAME", "portfolio"),
        ("OTEL_RESOURCE_ATTRIBUTES", "service.namespace=studio,deployment.environment.name=local,service.instance.id=portfolio.4242"),
    ];
    let expected = iter::chain(common, based).map(|(name, value)| (name.to_owned(), value.to_owned())).collect::<BTreeMap<_, _>>();
    assert_eq!(given, expected, "the standard names, `local` as the environment, `<app>.<process>` as the instance, and the base's own");
    Ok(())
}
