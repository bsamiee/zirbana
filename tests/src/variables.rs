//! What a process `exec` runs on this computer receives beside its settings: each output of a share its app requests, at `127.0.0.1` and the
//! loopback port the store keeps, from the share's secrets in the store's record, and OpenTelemetry's own variables.
//!
//! Written ahead of its code from decisions 279, 285, 287, 331, 333, 334, 360, and 580 of `DESIGN.md` section 16, its section 05, and slice S11
//! of `research/phase-06-plan.md`: every value is typed here by hand from those lines, never read back from the code.

use core::error::Error;
use core::iter;
use std::collections::BTreeMap;

use rstest::rstest;
use secrecy::{ExposeSecret as _, SecretString};
use zirbana_catalog::{Category, Member};
use zirbana_document::DocumentError;
use zirbana_planner::variables::{outputs, telemetry};
use zirbana_types::Name;

use crate::document::golden;

/// A share's password written by hand, 32 letters and digits as decision 286 draws it.
const ONE: &str = "q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP";

/// A bucket share's access key id, 32 letters and digits.
const KEY: &str = "Wn4Bt7Qe2RaK9vXc0LsM6hDy3JpZ8uGf";

/// The loopback ports a record keeps for an instance, by container port.
fn kept(ports: &[(u16, u16)]) -> BTreeMap<u16, u16> { ports.iter().copied().collect() }

/// A share's secrets as a record keeps them, by name.
fn secrets(named: &[(&str, &str)]) -> BTreeMap<String, SecretString> { named.iter().map(|(name, text)| ((*name).to_owned(), SecretString::from(*text))).collect() }

/// Each output of a share by its property's word, with its text exposed, or none where `outputs` gives none.
fn exposed(category: Category, member: Member, spelling: &str, ports: &BTreeMap<u16, u16>, held: &BTreeMap<String, SecretString>) -> Option<Vec<(String, String)>> {
    outputs(category, member, spelling, ports, held).map(|outputs| outputs.into_iter().map(|(property, value)| (property.to_string(), value.expose_secret().to_owned())).collect())
}

/// The pairs of words a case expects, owned.
fn pairs(expected: &[(&str, &str)]) -> Vec<(String, String)> { expected.iter().map(|(property, value)| ((*property).to_owned(), (*value).to_owned())).collect() }

#[test]
fn database_share_gives_its_role_its_database_and_both_urls_at_the_servers_and_the_poolers_loopback_ports() {
    let outputs = exposed(Category::RelationalDatabase, Member::Postgres, "portfolio_db", &kept(&[(5432, 50001), (6432, 50002)]), &secrets(&[("portfolio_db", ONE), ("portfolio_db_owner", KEY)]));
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
    let why = concat!(
        "decisions 287, 331, and 628: the runtime role and its database, `URL` at the server's port, `POOL_URL` at PgBouncer's, and `READ_URL` ",
        "read-only at the server's, each naming its TLS, the migrator's password nowhere",
    );
    assert_eq!(outputs, Some(expected), "{why}");
}

#[test]
fn bucket_share_gives_an_http_endpoint_us_east_1_and_its_two_keys() {
    /// Its secret access key, 32 letters and digits.
    const SECRET: &str = "e5Tg1NkV8wHq4YbC7zRm0XdL2fAs9PjU";
    let outputs = exposed(Category::ObjectStorage, Member::Seaweedfs, "portfolio-files", &kept(&[(8333, 50003)]), &secrets(&[("access-key-id", KEY), ("secret-access-key", SECRET)]));
    let expected = pairs(&[("ENDPOINT", "http://127.0.0.1:50003"), ("REGION", "us-east-1"), ("BUCKET", "portfolio-files"), ("ACCESS_KEY_ID", KEY), ("SECRET_ACCESS_KEY", SECRET), ("TLS", "false")]);
    assert_eq!(outputs, Some(expected), "decisions 333, 334, and 628: `http://<host>:<port>`, `us-east-1`, the share's own key, and no TLS");
}

#[rstest]
#[case::cache(Category::Cache)]
#[case::kept_data(Category::KeyValue)]
fn valkey_share_gives_its_user_its_prefix_and_a_redis_url(#[case] category: Category) {
    let outputs = exposed(category, Member::Valkey, "portfolio_cache", &kept(&[(6379, 50004)]), &secrets(&[("portfolio_cache", ONE)]));
    let expected = pairs(&[
        ("HOST", "127.0.0.1"),
        ("PORT", "50004"),
        ("USER", "portfolio_cache"),
        ("PASSWORD", ONE),
        ("PREFIX", "portfolio_cache:"),
        ("URL", &format!("redis://portfolio_cache:{ONE}@127.0.0.1:50004")),
        ("TLS", "false"),
    ]);
    assert_eq!(outputs, Some(expected), "decisions 279, 287, 333, and 628: the ACL user of its spelling, the prefix `n:` its rules hold, `redis://`, and no TLS");
}

#[rstest]
#[case::no_pooler_port(Category::RelationalDatabase, Member::Postgres, &[(5432, 50001)], &[("portfolio_db", ONE)])]
#[case::no_password(Category::RelationalDatabase, Member::Postgres, &[(5432, 50001), (6432, 50002)], &[("portfolio_db_owner", ONE)])]
#[case::no_secret_key(Category::ObjectStorage, Member::Seaweedfs, &[(8333, 50003)], &[("access-key-id", KEY)])]
#[case::no_valkey_port(Category::Cache, Member::Valkey, &[(5432, 50001)], &[("portfolio_db", ONE)])]
#[case::queue_whose_share_no_slice_makes(Category::Queue, Member::Postgres, &[(5432, 50001), (6432, 50002)], &[("portfolio_db", ONE)])]
#[case::identity_whose_share_no_slice_makes(Category::Identity, Member::Zitadel, &[(8080, 50005)], &[("portfolio_db", ONE)])]
#[case::member_of_another_category(Category::Cache, Member::Postgres, &[(5432, 50001), (6432, 50002)], &[("portfolio_db", ONE)])]
fn share_whose_record_lacks_a_value_it_gives_gives_none(#[case] category: Category, #[case] member: Member, #[case] ports: &[(u16, u16)], #[case] held: &[(&str, &str)]) {
    assert_eq!(exposed(category, member, "portfolio_db", &kept(ports), &secrets(held)), None, "decision 360: a value is read from the record alone");
}

/// OpenTelemetry's variables of the one app of a document whose app states this source, as `exec` sets them for that app.
fn telemetry_of(backend: &Name, source: &str) -> Result<BTreeMap<String, String>, DocumentError> {
    let document = golden(&format!(r#"{{"schema":"<version>","backend":"{backend}","apps":[{{"id":"app:portfolio","source":{source}}}]}}"#))?;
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
    assert_eq!(telemetry_of(&Name::try_new("studio")?, source)?, expected, "decision 580: the standard names, a node app's resource detectors, and a python app's log correlation");
    Ok(())
}
