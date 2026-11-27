use std::collections::BTreeSet;

use nonempty_collections::{NEVec, nev};
use proptest::array::uniform2;
use proptest::prelude::{ProptestConfig, Strategy as _, any, prop_assert, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::select;
use zirbana_catalog::instance;
use zirbana_resolver::{Instance, Resources, resolved, spelled};
use zirbana_types::{By, Category, Field, Id, Key, Name, Os, Owner, Refusal, Rule, Subject};

use crate::document::{assert_refusals, checked};

// --- [TYPES] ---------------------------------------------------------------------------

type Shape = serde_path_to_error::Error<serde_json::Error>;

#[derive(Debug, Clone, Copy)]
enum Need {
    Bucket,
    Queue,
    Database,
    Cache,
    Kv,
    Stream,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: &[String]) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(",")) }

fn app(name: &str, needs: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}},"needs":{needs}}}"#) }

fn private(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? }) }

fn refused(owner: Owner, field: Field, by: By) -> Refusal { Refusal::Unhonored { subject: Subject::Owner(owner), field, by } }

fn planned(text: &str) -> Result<Result<Resources, NEVec<Refusal>>, Shape> { checked(text).map(|checked| checked.and_then(|document| resolved(&document, Os::Linux))) }

fn kept(text: &str, spell: impl Fn(&Owner, Category) -> String) -> Result<Result<BTreeSet<(String, String)>, NEVec<Refusal>>, Shape> {
    planned(text).map(|planned| {
        planned.map(|Resources { containers: _, daemons: _, instances }| {
            instances.iter().flat_map(|Instance { category, shares, placed }| shares.iter().map(|share| (instance(*category, *placed), spell(&share.owner, *category)))).collect()
        })
    })
}

fn pairs<const N: usize>(pairs: [(&str, &str); N]) -> BTreeSet<(String, String)> { pairs.into_iter().map(|(one, other)| (one.to_owned(), other.to_owned())).collect() }

// --- [SPELLINGS]

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn every_spelling_keeps_its_owners_length_and_parts_owners_unequal_but_for_case(
        category in select(&[Category::RelationalDatabase, Category::ObjectStorage, Category::Cache, Category::KeyValue, Category::Queue, Category::Stream][..]),
        drawn in uniform2((select(&["a", "ab", "a-b", "b", "ab-c"][..]), select(&["c", "bc", "Bc", "b", "BC", "cb"][..]), select(&["ab", "a-b", "abc", "a-bc"][..]), any::<bool>())),
    ) {
        let owner = |(app, key, name, named): (&str, &str, &str, bool)| match (category, named) {
            (Category::Queue, true) => Name::try_new(name).map(|held| Owner::Backend { name: held }),
            (Category::Queue, false)
            | (
                Category::RelationalDatabase
                | Category::ObjectStorage
                | Category::Cache
                | Category::KeyValue
                | Category::Stream
                | Category::Identity
                | Category::Mail
                | Category::ReverseProxy,
                _,
            ) => private(app, key),
        };
        let [one, other] = drawn;
        let (one, other) = (owner(one)?, owner(other)?);
        let (spelling, written) = (spelled(&one, category), one.to_string());
        prop_assert_eq!(spelling.len(), written.len(), "`{}` in `{}`: {}", written, category, spelling);
        prop_assert!(!spelling.contains('.') && !spelling.bytes().any(|byte| byte.is_ascii_uppercase()), "`{}` in `{}`: {}", written, category, spelling);
        let alike = written.to_lowercase() == other.to_string().to_lowercase();
        prop_assert_eq!(spelling == spelled(&other, category), alike, "`{}` and `{}` in `{}`", one, other, category);
    }
}

#[test]
fn full_fixture_names_each_instance_and_spells_each_share_inside_it() -> Result<(), Shape> {
    let want = pairs([
        ("postgres", "photo-desk_maindb"),
        ("postgres", "ingest2_db"),
        ("seaweedfs", "photo-desk-files"),
        ("seaweedfs", "ingest2-thumbs"),
        ("valkey-cache", "photo-desk_sessioncache"),
        ("valkey-key-value", "photo-desk_loginstate"),
        ("postgres", "photo-desk_orderevents"),
    ]);
    assert_eq!(kept(include_str!("../fixtures/definitions/spellings-full/document.json"), spelled)?, Ok(want), "each share of the full fixture, in the member that holds it");
    Ok(())
}

// --- [REFUSALS]

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn every_request_is_refused_by_its_spelling_exactly_where_its_member_refuses_it(
        name in prop_oneof!["[a-z]{1,3}", "[a-z]{1,3}-s3alia[s]?", "[a-z]-[s3]{1,2}alias"].prop_filter("app `pg` is refused at check", |name| name != "pg"),
        key in prop_oneof!["[sS]3[aA]lias", "[sS]3[aA]lia", "[a-z]{1,4}", "[sS]3[aA]lias[a-z]"]
            .prop_filter("a key every language's file spells", |key| !matches!(Key::try_new(key.as_str()), Err(Refusal::Value { rule: Rule::Key, found: _ }))),
        need in select(&[Need::Bucket, Need::Queue, Need::Database, Need::Cache, Need::Kv, Need::Stream][..]),
    ) {
        let (needs, member) = match need {
            Need::Bucket => (format!(r#"{{"{key}":{{"bucket":{{}}}}}}"#), "seaweedfs"),
            Need::Queue => (format!(r#"{{"{key}":"queue"}}"#), "postgres"),
            Need::Database => (format!(r#"{{"{key}":{{"postgres":{{}}}}}}"#), "postgres"),
            Need::Cache => (format!(r#"{{"{key}":"cache"}}"#), "valkey-cache"),
            Need::Kv => (format!(r#"{{"{key}":"kv"}}"#), "valkey-key-value"),
            Need::Stream => (format!(r#"{{"{key}":{{"stream":{{}}}}}}"#), "postgres"),
        };
        let owner = private(&name, &key)?;
        let refusing = matches!(need, Need::Bucket) && format!("{name}-{key}").to_ascii_lowercase().ends_with("-s3alias");
        let want = if refusing { Err(nev![refused(owner, Field::Name, By::Spelling)]) } else { Ok(pairs([(member, owner.to_string().as_str())])) };
        prop_assert_eq!(kept(&document(&[app(&name, &needs)]), |stated, _| stated.to_string())?, want, "app `{}`, needs: {}", name, needs);
    }
}

#[test]
fn every_spelling_extension_and_limit_refusal_is_reported_at_once() -> Result<(), Refusal> {
    let long = "d".repeat(51);
    let lab = app("lab", r#"{"s3alias":{"bucket":{}},"jobs":"queue","db":{"postgres":{"extensions":["pg_cron","vector"]}},"cache":"cache"}"#);
    let resize = app("resize", &format!(r#"{{"inbox":{{"receive":{{"queue":{{"queue":{{"name":"uploads"}}}}}}}},"{long}":{{"postgres":{{"extensions":["postgis-3"]}}}}}}"#));
    let ingest = app("ingest", r#"{"uploads":{"queue":{"name":"uploads"}}}"#);
    let want = [
        refused(private("lab", "s3alias")?, Field::Name, By::Spelling),
        refused(private("lab", "db")?, Field::Entry(Box::new(("extensions", "pg_cron".to_owned()))), By::Member("postgres")),
        refused(private("resize", &long)?, Field::Name, By::Limit(57)),
        refused(private("resize", &long)?, Field::Entry(Box::new(("extensions", "postgis-3".to_owned()))), By::Member("postgres")),
    ];
    assert_refusals(&document(&[lab, resize, ingest]), planned, &want, "a bucket's spelling, an extension the image lacks, and a database past 57, at once");
    Ok(())
}
