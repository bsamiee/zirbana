use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::BTreeMap;

use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Member, Property, interface};
use zirbana_document::DocumentError;
use zirbana_planner::PlanError;
use zirbana_planner::variables::{Connection, local_telemetry, needed, outputs};
use zirbana_resolver::{Instance, Share, ShareKind};
use zirbana_types::{Category, Id, Name, Owner, Refusal};

use crate::document::decode;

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

#[test]
fn each_connection_gives_every_property_of_its_category_in_its_order() -> Result<(), Failure> {
    let (password, secret, app, instance) = (SecretString::from("q8Lr2VxT"), SecretString::from("e5Tg1NkV"), Name::try_new("shop")?, Name::try_new("main")?);
    let (postgres, valkey, seaweedfs) = (loopback(&[(5432, 50001), (6432, 50002)]), loopback(&[(6379, 50004)]), loopback(&[(8333, 50003)]));
    let prefix = Connection::Prefix { spelling: "shop_cache", password: &password };
    let connections = [
        (Category::RelationalDatabase, Connection::Database { spelling: "shop_db", password: &password }, Member::Postgres, &postgres),
        (Category::Cache, prefix, Member::Valkey, &valkey),
        (Category::KeyValue, prefix, Member::Valkey, &valkey),
        (Category::ObjectStorage, Connection::Bucket { spelling: "shop-files", id: &password, secret: &secret }, Member::Seaweedfs, &seaweedfs),
        (Category::Queue, Connection::Queue { name: "shop_jobs", role: "shop_db", database: "shop_db", password: &password }, Member::Postgres, &postgres),
        (Category::Stream, Connection::Stream { spelling: "shop_events", app: &app, password: &password }, Member::Postgres, &postgres),
    ];
    for (category, connection, member, ports) in connections {
        let given = outputs(connection, &instance, member, ports)?.into_iter().map(|(property, _)| property).collect::<Vec<_>>();
        assert_eq!(given, interface(category).properties, "{category} gives its interface's list, ending in `TLS`");
    }
    Ok(())
}

#[test]
fn each_connection_reaches_its_part_at_the_loopback_port_of_the_unit_it_names() -> Result<(), Failure> {
    let (password, secret, app, instance) = (SecretString::from("q8Lr2VxT"), SecretString::from("e5Tg1NkV"), Name::try_new("shop")?, Name::try_new("main")?);
    let (postgres, valkey, seaweedfs) = (loopback(&[(5432, 50001), (6432, 50002)]), loopback(&[(6379, 50004)]), loopback(&[(8333, 50003)]));
    let cases = [
        (
            Connection::Database { spelling: "shop_db", password: &password },
            Member::Postgres,
            &postgres,
            vec![
                (Property::Host, "127.0.0.1"),
                (Property::Port, "50001"),
                (Property::User, "shop_db"),
                (Property::Password, "q8Lr2VxT"),
                (Property::Database, "shop_db"),
                (Property::Url, "postgresql://shop_db:q8Lr2VxT@127.0.0.1:50001/shop_db?sslmode=disable"),
                (Property::PoolUrl, "postgresql://shop_db:q8Lr2VxT@127.0.0.1:50002/shop_db?sslmode=disable"),
                (Property::ReadUrl, "postgresql://shop_db:q8Lr2VxT@127.0.0.1:50001/shop_db?sslmode=disable&options=-c%20default_transaction_read_only%3Don"),
                (Property::Tls, "false"),
            ],
        ),
        (
            Connection::Prefix { spelling: "shop_cache", password: &password },
            Member::Valkey,
            &valkey,
            vec![
                (Property::Host, "127.0.0.1"),
                (Property::Port, "50004"),
                (Property::User, "shop_cache"),
                (Property::Password, "q8Lr2VxT"),
                (Property::Prefix, "shop_cache:"),
                (Property::Url, "redis://shop_cache:q8Lr2VxT@127.0.0.1:50004"),
                (Property::Tls, "false"),
            ],
        ),
        (
            Connection::Bucket { spelling: "shop-files", id: &password, secret: &secret },
            Member::Seaweedfs,
            &seaweedfs,
            vec![
                (Property::Endpoint, "http://127.0.0.1:50003"),
                (Property::Region, "us-east-1"),
                (Property::Bucket, "shop-files"),
                (Property::AccessKeyId, "q8Lr2VxT"),
                (Property::SecretAccessKey, "e5Tg1NkV"),
                (Property::Tls, "false"),
            ],
        ),
        (
            Connection::Queue { name: "mail", role: "shop_mailer", database: "billing_db", password: &password },
            Member::Postgres,
            &postgres,
            vec![(Property::Store, "postgres"), (Property::Url, "postgresql://shop_mailer:q8Lr2VxT@127.0.0.1:50002/billing_db?sslmode=disable"), (Property::Name, "mail"), (Property::Tls, "false")],
        ),
        (
            Connection::Stream { spelling: "shop_events", app: &app, password: &password },
            Member::Postgres,
            &postgres,
            vec![
                (Property::Store, "postgres"),
                (Property::Url, "postgresql://shop_events:q8Lr2VxT@127.0.0.1:50002/shop_events?sslmode=disable"),
                (Property::Name, "shop_events"),
                (Property::App, "shop"),
                (Property::Tls, "false"),
            ],
        ),
    ];
    for (connection, member, ports, expected) in cases {
        let given = outputs(connection, &instance, member, ports)?.into_iter().map(|(property, value)| (property, value.expose_secret().to_owned())).collect::<Vec<_>>();
        let expected = expected.into_iter().map(|(property, value)| (property, value.to_owned())).collect::<Vec<_>>();
        assert_eq!(given, expected, "{member}: a host process reads `127.0.0.1`, a URL at the unit its category names, and no TLS");
    }
    Ok(())
}

#[rstest]
#[case::pooler_alone_missing(&[(5432, 50001)], &[6432])]
#[case::both_units_missing(&[], &[5432, 6432])]
fn connection_whose_record_holds_no_loopback_port_for_a_unit_is_refused_naming_every_missing_port(#[case] kept: &[(u16, u16)], #[case] missing: &[u16]) -> Result<(), Refusal> {
    let (password, instance) = (SecretString::from("q8Lr2VxT"), Name::try_new("main")?);
    let unported = outputs(Connection::Database { spelling: "shop_db", password: &password }, &instance, Member::Postgres, &loopback(kept));
    let want = missing.iter().map(|port| (instance.clone(), *port)).collect::<Vec<_>>();
    assert_matches!(&unported, Err(PlanError::Unported { ports }) if ports.iter().map(|(container, port)| (container.clone(), port.get())).eq(want.iter().cloned()), "a database whose record keeps {kept:?}");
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
