use core::error::Error;
use core::iter;
use core::num::NonZero;
use std::collections::BTreeMap;

use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::Member;
use zirbana_document::DocumentError;
use zirbana_planner::variables::{outputs, telemetry};
use zirbana_types::{Category, Generated, Name};

use crate::document::decode;

const ONE: &str = "q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP";

const KEY: &str = "Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf";

fn kept(ports: &[(u16, u16)]) -> BTreeMap<NonZero<u16>, NonZero<u16>> { ports.iter().filter_map(|(container, loopback)| Some((NonZero::new(*container)?, NonZero::new(*loopback)?))).collect() }

fn secrets(named: &[(Generated, &str)]) -> BTreeMap<Generated, SecretString> { named.iter().map(|(word, text)| (*word, SecretString::from(*text))).collect() }

fn exposed(category: Category, member: Member, spelling: &str, ports: &BTreeMap<NonZero<u16>, NonZero<u16>>, held: &BTreeMap<Generated, SecretString>) -> Option<Vec<(String, String)>> {
    outputs(category, member, spelling, ports, held).map(|outputs| outputs.into_iter().map(|(property, value)| (property.to_string(), value.expose_secret().to_owned())).collect())
}

fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> { expected.iter().map(|(property, value)| ((*property).to_owned(), (*value).to_owned())).collect() }

#[test]
fn database_share_gives_its_role_its_database_and_both_urls_at_the_servers_and_the_poolers_loopback_ports() {
    let outputs = exposed(Category::RelationalDatabase, Member::Postgres, "portfolio_db", &kept(&[(5432, 50001), (6432, 50002)]), &secrets(&[(Generated::Password, ONE)]));
    let expected = pairs(&[
        ("HOST", "127.0.0.1"),
        ("PORT", "50001"),
        ("USER", "portfolio_db"),
        ("PASSWORD", ONE),
        ("DATABASE", "portfolio_db"),
        ("URL", &format!("postgresql://portfolio_db:{ONE}@127.0.0.1:50001/portfolio_db?sslmode=disable")),
        ("POOL_URL", &format!("postgresql://portfolio_db:{ONE}@127.0.0.1:50002/portfolio_db?sslmode=disable")),
        ("READ_URL", &format!("postgresql://portfolio_db:{ONE}@127.0.0.1:50001/portfolio_db?sslmode=disable&options=-c%20default_transaction_read_only%3Don")),
        ("TLS", "false"),
    ]);
    let why = concat!("the runtime role and its database, `URL` at the server's port, `POOL_URL` at PgBouncer's, and `READ_URL` ", "read-only at the server's, each naming its TLS",);
    assert_eq!(outputs, Some(expected), "{why}");
}

#[test]
fn bucket_share_gives_an_http_endpoint_us_east_1_and_its_two_keys() {
    const SECRET: &str = "e5Tg1NkV8wHq4YbC7zRm0XdL2fAs9PjU";
    let outputs = exposed(Category::ObjectStorage, Member::Seaweedfs, "portfolio-files", &kept(&[(8333, 50003)]), &secrets(&[(Generated::AccessKeyId, KEY), (Generated::SecretAccessKey, SECRET)]));
    let expected = pairs(&[("ENDPOINT", "http://127.0.0.1:50003"), ("REGION", "us-east-1"), ("BUCKET", "portfolio-files"), ("ACCESS_KEY_ID", KEY), ("SECRET_ACCESS_KEY", SECRET), ("TLS", "false")]);
    assert_eq!(outputs, Some(expected), "`http://<host>:<port>`, `us-east-1`, the share's own key, and no TLS");
}

#[rstest]
#[case::cache(Category::Cache)]
#[case::kept_data(Category::KeyValue)]
fn valkey_share_gives_its_user_its_prefix_and_a_redis_url(#[case] category: Category) {
    let outputs = exposed(category, Member::Valkey, "portfolio_cache", &kept(&[(6379, 50004)]), &secrets(&[(Generated::Password, ONE)]));
    let expected = pairs(&[
        ("HOST", "127.0.0.1"),
        ("PORT", "50004"),
        ("USER", "portfolio_cache"),
        ("PASSWORD", ONE),
        ("PREFIX", "portfolio_cache:"),
        ("URL", &format!("redis://portfolio_cache:{ONE}@127.0.0.1:50004")),
        ("TLS", "false"),
    ]);
    assert_eq!(outputs, Some(expected), "the ACL user of its spelling, the prefix `n:` its rules hold, `redis://`, and no TLS");
}

#[rstest]
#[case::no_pooler_port(Category::RelationalDatabase, Member::Postgres, &[(5432, 50001)], &[(Generated::Password, ONE)])]
#[case::no_password(Category::RelationalDatabase, Member::Postgres, &[(5432, 50001), (6432, 50002)], &[(Generated::AccessKeyId, ONE)])]
#[case::no_secret_key(Category::ObjectStorage, Member::Seaweedfs, &[(8333, 50003)], &[(Generated::AccessKeyId, KEY)])]
#[case::no_valkey_port(Category::Cache, Member::Valkey, &[(5432, 50001)], &[(Generated::Password, ONE)])]
#[case::queue_whose_share_nothing_makes(Category::Queue, Member::Postgres, &[(5432, 50001), (6432, 50002)], &[(Generated::Password, ONE)])]
#[case::identity_whose_share_nothing_makes(Category::Identity, Member::Zitadel, &[(8080, 50005)], &[(Generated::Password, ONE)])]
#[case::member_of_another_category(Category::Cache, Member::Postgres, &[(5432, 50001), (6432, 50002)], &[(Generated::Password, ONE)])]
fn share_whose_record_lacks_a_value_it_gives_gives_none(#[case] category: Category, #[case] member: Member, #[case] ports: &[(u16, u16)], #[case] held: &[(Generated, &str)]) {
    assert_eq!(exposed(category, member, "portfolio_db", &kept(ports), &secrets(held)), None, "a value is read from the record alone");
}

fn telemetry_of(backend: &Name, source: &str) -> Result<BTreeMap<String, String>, DocumentError> {
    let document = decode(&format!(r#"{{"schema":"<version>","backend":"{backend}","apps":[{{"id":"app:portfolio","source":{source}}}]}}"#))?;
    Ok(document.apps.iter().flat_map(|app| telemetry(backend, app, "portfolio.4242")).map(|(name, value)| (name.to_owned(), value)).collect())
}

#[rstest]
#[case::node(r#"{"node":{"folder":"./apps/portfolio"}}"#, Some(("OTEL_NODE_RESOURCE_DETECTORS", "env,host,os,process")))]
#[case::python(r#"{"python":{"folder":"./apps/portfolio"}}"#, Some(("OTEL_PYTHON_LOG_CORRELATION", "true")))]
#[case::dotnet(r#"{"dotnet":{"project":"./apps/Portfolio/Portfolio.csproj"}}"#, None)]
#[case::rust(r#"{"rust":{"folder":"./apps/portfolio"}}"#, None)]
fn process_of_an_app_takes_opentelemetrys_own_variables_and_its_bases_own(#[case] source: &str, #[case] based: Option<(&str, &str)>) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(telemetry_of(&Name::try_new("studio")?, source)?, expected, "the standard names, a node app's resource detectors, and a python app's log correlation");
    Ok(())
}
