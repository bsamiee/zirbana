use core::error::Error;
use std::collections::BTreeSet;

use nonempty_collections::{NEVec, nev};
use proptest::array::uniform2;
use proptest::prelude::{ProptestConfig, Strategy as _, any, prop_assert, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::select;
use rstest::rstest;
use zirbana_catalog::{Category, instance};
use zirbana_resolver::{Instance, Resources, ShareKind, placed, resolved, spelled};
use zirbana_types::{By, Field, Id, Key, Name, Os, Owner, Refusal, Subject};

use crate::document::{assert_refusals, checked};

type Shape = serde_path_to_error::Error<serde_json::Error>;

fn document(apps: &[String]) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(",")) }

fn app(name: &str, needs: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}},"needs":{needs}}}"#) }

fn private(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? }) }

fn backend(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }

fn refused(owner: Owner, field: Field, by: By) -> Refusal { Refusal::Unhonored { subject: Subject::Owner(owner), field, by } }

fn planned(text: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, Shape> { checked(text).map(|checked| checked.and_then(|document| resolved(&document, system))) }

fn kept(text: &str, system: Os, spell: impl Fn(&Owner, Category) -> String) -> Result<Result<BTreeSet<(String, String)>, NEVec<Refusal>>, Shape> {
    planned(text, system).map(|planned| {
        planned.map(|Resources { containers: _, daemons: _, instances }| {
            instances.iter().flat_map(|Instance { category, shares, placed }| shares.iter().map(|share| (instance(*category, *placed), spell(&share.owner, *category)))).collect()
        })
    })
}

fn held(text: &str, system: Os) -> Result<Result<BTreeSet<(String, String)>, NEVec<Refusal>>, Shape> { kept(text, system, |owner, _| owner.to_string()) }

fn spellings(text: &str, system: Os) -> Result<Result<BTreeSet<(String, String)>, NEVec<Refusal>>, Shape> { kept(text, system, spelled) }

fn pairs<const N: usize>(pairs: [(&str, &str); N]) -> BTreeSet<(String, String)> { pairs.into_iter().map(|(one, other)| (one.to_owned(), other.to_owned())).collect() }

// --- [SPELLINGS]

#[rstest]
#[case::database_under_a_key_holding_upper_case(|| private("portfolio", "uploadQueue"), Category::RelationalDatabase, "portfolio_uploadqueue")]
#[case::private_queue(|| private("portfolio", "uploadQueue"), Category::Queue, "portfolio_uploadqueue")]
#[case::bucket_under_a_key_of_lower_case(|| private("portfolio", "files"), Category::ObjectStorage, "portfolio-files")]
#[case::bucket_of_an_app_holding_a_hyphen_under_a_key_holding_upper_case_and_a_digit(|| private("photo-desk", "Files2"), Category::ObjectStorage, "photo-desk-files2")]
#[case::shortest_bucket(|| private("a", "b"), Category::ObjectStorage, "a-b")]
#[case::cache_of_an_app_holding_a_hyphen(|| private("photo-desk", "sessionCache"), Category::Cache, "photo-desk_sessioncache")]
#[case::kept_key_value_data(|| private("portfolio", "loginState"), Category::KeyValue, "portfolio_loginstate")]
#[case::stream_under_a_key_opening_in_upper_case(|| private("portfolio", "OrderEvents"), Category::Stream, "portfolio_orderevents")]
#[case::database_under_a_key_all_upper_case(|| private("a", "DB"), Category::RelationalDatabase, "a_db")]
#[case::cache_of_an_app_and_a_key_holding_digits(|| private("app2", "k9"), Category::Cache, "app2_k9")]
#[case::named_queue(|| backend("uploads"), Category::Queue, "uploads")]
#[case::named_queue_holding_a_hyphen(|| backend("uploads-in"), Category::Queue, "uploads-in")]
fn share_is_spelled_as_its_owner_text_in_lower_case_with_the_dot_its_category_writes(
    #[case] owner: fn() -> Result<Owner, Refusal>,
    #[case] category: Category,
    #[case] want: &str,
) -> Result<(), Refusal> {
    let owner = owner()?;
    assert_eq!(spelled(&owner, category), want, "`{owner}` in category `{category}`");
    Ok(())
}

#[rstest]
#[case::postgres(Category::RelationalDatabase, zirbana_catalog::Member::Postgres, "postgres")]
#[case::queue_on_postgres(Category::Queue, zirbana_catalog::Member::Postgres, "postgres")]
#[case::seaweedfs(Category::ObjectStorage, zirbana_catalog::Member::Seaweedfs, "seaweedfs")]
#[case::rustfs_in_place_of_seaweedfs(Category::ObjectStorage, zirbana_catalog::Member::Rustfs, "rustfs")]
#[case::valkey_cache(Category::Cache, zirbana_catalog::Member::Valkey, "valkey-cache")]
#[case::valkey_kept_data(Category::KeyValue, zirbana_catalog::Member::Valkey, "valkey-key-value")]
fn derived_instance_is_named_by_its_member_and_where_it_serves_several_its_category(#[case] category: Category, #[case] member: zirbana_catalog::Member, #[case] want: &str) {
    assert_eq!(instance(category, member), want, "{member} serving {category}");
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn every_spelling_keeps_its_owners_length_and_parts_owners_unequal_but_for_case(
        category in select(&[Category::RelationalDatabase, Category::ObjectStorage, Category::Cache, Category::KeyValue, Category::Queue, Category::Stream][..]),
        drawn in uniform2((select(&["a", "ab", "a-b", "b", "ab-c"][..]), select(&["c", "bc", "Bc", "b", "BC", "cb"][..]), select(&["ab", "a-b", "abc", "a-bc"][..]), any::<bool>())),
    ) {
        let owner = |(app, key, name, named): (&str, &str, &str, bool)| match (category, named) {
            (Category::Queue, true) => backend(name),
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

// --- [GOLDEN]

#[rstest]
fn bare_golden_derives_the_instance_postgres_holding_its_spelled_database(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Shape> {
    assert_eq!(spellings(include_str!("../fixtures/needs-bare/document.json"), system)?, Ok(pairs([("postgres", "portfolio_db")])), "on {system:?}");
    Ok(())
}

#[rstest]
fn full_golden_names_each_instance_and_spells_each_share_inside_it(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Shape> {
    let want = pairs([
        ("postgres", "photo-desk_maindb"),
        ("postgres", "ingest2_db"),
        ("seaweedfs", "photo-desk-files"),
        ("seaweedfs", "ingest2-thumbs"),
        ("valkey-cache", "photo-desk_sessioncache"),
        ("valkey-key-value", "photo-desk_loginstate"),
        ("postgres", "photo-desk_orderevents"),
    ]);
    assert_eq!(spellings(include_str!("../fixtures/spellings-full/document.json"), system)?, Ok(want), "on {system:?}");
    Ok(())
}

// --- [ACCEPTED]

#[rstest]
#[case::bucket_ending_one_short("x", r#"{"s3alia":{"bucket":{}}}"#, &[("seaweedfs", "x.s3alia")])]
#[case::bucket_ending_past_it("x", r#"{"s3aliasx":{"bucket":{}}}"#, &[("seaweedfs", "x.s3aliasx")])]
#[case::bucket_opening_with_it("s3alias", r#"{"files":{"bucket":{}}}"#, &[("seaweedfs", "s3alias.files")])]
#[case::bucket_of_an_app_ending_with_it("x-s3alias", r#"{"files":{"bucket":{}}}"#, &[("seaweedfs", "x-s3alias.files")])]
#[case::database_ending_with_it("x", r#"{"s3alias":{"postgres":{}}}"#, &[("postgres", "x.s3alias")])]
#[case::cache_ending_with_it("x", r#"{"S3alias":"cache"}"#, &[("valkey-cache", "x.S3alias")])]
#[case::database_of_an_app_ending_with_it("x-s3alias", r#"{"db":{"postgres":{}}}"#, &[("postgres", "x-s3alias.db")])]
#[case::named_queue_ending_with_it("portfolio", r#"{"inbox":{"receive":{"queue":{"queue":{"name":"x-s3alias"}}}}}"#, &[("postgres", "portfolio.inbox")])]
#[case::hyphens_apart_in_every_share(
    "photo-desk-2",
    r#"{"db":{"postgres":{}},"files":{"bucket":{}},"cache":"cache","state":"kv","events":{"stream":{}},"jobs":"queue"}"#,
    &[
        ("postgres", "photo-desk-2.db"),
        ("seaweedfs", "photo-desk-2.files"),
        ("valkey-cache", "photo-desk-2.cache"),
        ("valkey-key-value", "photo-desk-2.state"),
        ("postgres", "photo-desk-2.events"),
    ]
)]
fn spelling_its_member_takes_is_kept(#[case] name: &str, #[case] needs: &str, #[case] want: &[(&str, &str)]) -> Result<(), Shape> {
    let want = want.iter().map(|(instance, owner)| ((*instance).to_owned(), (*owner).to_owned())).collect();
    assert_eq!(held(&document(&[app(name, needs)]), Os::Linux)?, Ok(want), "app `{name}`, needs: {needs}");
    Ok(())
}

#[test]
fn database_creating_every_extension_the_members_image_holds_is_kept() -> Result<(), Box<dyn Error>> {
    let listed = include_str!("../../crates/catalog/src/postgres.extensions").lines().collect::<BTreeSet<_>>();
    assert_eq!((listed.len(), listed.contains("pgmq"), listed.contains("pg_partman")), (54, false, true), "54 names, pgmq gone and pg_partman kept");
    let text = document(&[app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":{}}}}}}}"#, serde_json::to_string(&listed)?))]);
    let created = planned(&text, Os::Linux)?.map(|Resources { containers: _, daemons: _, instances }| {
        instances
            .into_iter()
            .flat_map(|Instance { category: _, shares, placed: _ }| shares)
            .flat_map(|share| match share.kind {
                ShareKind::Database { extensions, structure: _, work: _, senders: _ } => extensions,
                ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project => BTreeSet::new(),
            })
            .collect::<BTreeSet<_>>()
    });
    assert_eq!(created, Ok(listed.into_iter().map(str::to_owned).collect()), "each listed extension");
    Ok(())
}

#[rstest]
#[case::private_queue_past_47("portfolio", &format!(r#"{{"db":{{"postgres":{{}}}},"{}":"queue"}}"#, "q".repeat(80)), "postgres", "portfolio.db")]
#[case::named_queue_of_63("portfolio", &format!(r#"{{"inbox":{{"receive":{{"queue":{{"queue":{{"name":"{}"}}}}}}}}}}"#, "u".repeat(63)), "postgres", "portfolio.inbox")]
fn queue_past_pgmqs_limit_is_kept(#[case] name: &str, #[case] needs: &str, #[case] instance: &str, #[case] owner: &str) -> Result<(), Shape> {
    assert_eq!(held(&document(&[app(name, needs)]), Os::Linux)?, Ok(pairs([(instance, owner)])), "app `{name}`, needs: {needs}");
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::key_of_the_word("x", r#"{"s3alias":{"bucket":{}}}"#, || private("x", "s3alias"))]
#[case::key_in_another_case("photo-desk", r#"{"S3Alias":{"bucket":{}}}"#, || private("photo-desk", "S3Alias"))]
#[case::beside_a_bucket_kept("x", r#"{"s3alias":{"bucket":{}},"files":{"bucket":{}}}"#, || private("x", "s3alias"))]
fn bucket_spelling_its_member_refuses_is_refused_by_its_owner(#[case] name: &str, #[case] needs: &str, #[case] owner: fn() -> Result<Owner, Refusal>) -> Result<(), Box<dyn Error>> {
    assert_eq!(held(&document(&[app(name, needs)]), Os::Linux)?, Err(nev![refused(owner()?, Field::Name, By::Spelling)]), "app `{name}`, needs: {needs}");
    Ok(())
}

#[rstest]
#[case::name_pg_available_extensions_gives_and_no_database_creates("postgis-3")]
#[case::name_the_image_holds_in_another_case("Vector")]
#[case::underscore_where_the_image_holds_a_hyphen("uuid_ossp")]
#[case::empty("")]
#[case::pgdg_builds_it_for_19_and_no_image_holds_it("pg_cron")]
#[case::the_queue_extension_the_image_no_longer_holds("pgmq")]
fn extension_the_members_image_does_not_hold_is_refused_by_name(#[case] extension: &str) -> Result<(), Box<dyn Error>> {
    let text = document(&[app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":["vector",{}]}}}}}}"#, serde_json::to_string(extension)?))]);
    let want = refused(private("portfolio", "db")?, Field::Entry(Box::new(("extensions", extension.to_owned()))), By::Member("postgres"));
    assert_eq!(held(&text, Os::Linux)?, Err(nev![want]), "extension {extension:?}");
    Ok(())
}

#[rstest]
fn every_spelling_extension_and_limit_refusal_is_reported_at_once(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Refusal> {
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
    assert_refusals(&document(&[lab, resize, ingest]), |text| planned(text, system), &want, &format!("on {system:?}"));
    Ok(())
}

#[test]
fn bucket_spelling_its_member_refuses_is_refused_in_a_self_hosted_environment() -> Result<(), Box<dyn Error>> {
    let text = r#"{"schema":"<version>","backend":"studio",
        "network":"tailscale.tailnet","forms":["backblaze.b2"],
        "apps":[{"id":"app:lab","source":{"node":{"folder":"./apps/lab"}},"needs":{"s3alias":{"bucket":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}}],
        "environments":[{"id":"environment:production","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","user":"deploy"}}}],
                         "place":[{"thing":"bucket","on":"machine:web"}]}]}"#;
    let document = checked(text)?.map_err(|refusals| refusals.first().clone())?;
    let environment = document.environments.first().ok_or("one environment")?;
    assert_eq!(placed(&document, environment).err().map(Vec::from), Some(vec![refused(private("lab", "s3alias")?, Field::Name, By::Spelling)]), "environment `production`");
    Ok(())
}

#[derive(Debug, Clone, Copy)]
enum Need {
    Bucket,
    Queue,
    Database,
    Cache,
    Kv,
    Stream,
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn every_request_is_refused_by_its_spelling_exactly_where_its_member_refuses_it(
        name in prop_oneof!["[a-z]{1,3}", "[a-z]{1,3}-s3alia[s]?", "[a-z]-[s3]{1,2}alias"].prop_filter("app `pg` is refused at check", |name| name != "pg"),
        key in prop_oneof!["[sS]3[aA]lias", "[sS]3[aA]lia", "[a-z]{1,4}", "[sS]3[aA]lias[a-z]"]
            .prop_filter("a key every language's file spells", |key| Key::try_new(key.as_str()).is_ok()),
        need in select(&[Need::Bucket, Need::Queue, Need::Database, Need::Cache, Need::Kv, Need::Stream][..]),
    ) {
        let (needs, instance) = match need {
            Need::Bucket => (format!(r#"{{"{key}":{{"bucket":{{}}}}}}"#), "seaweedfs"),
            Need::Queue => (format!(r#"{{"{key}":"queue"}}"#), "postgres"),
            Need::Database => (format!(r#"{{"{key}":{{"postgres":{{}}}}}}"#), "postgres"),
            Need::Cache => (format!(r#"{{"{key}":"cache"}}"#), "valkey-cache"),
            Need::Kv => (format!(r#"{{"{key}":"kv"}}"#), "valkey-key-value"),
            Need::Stream => (format!(r#"{{"{key}":{{"stream":{{}}}}}}"#), "postgres"),
        };
        let owner = private(&name, &key)?;
        let refusing = matches!(need, Need::Bucket) && format!("{name}-{key}").to_ascii_lowercase().ends_with("-s3alias");
        let want = if refusing { Err(nev![refused(owner, Field::Name, By::Spelling)]) } else { Ok(pairs([(instance, owner.to_string().as_str())])) };
        prop_assert_eq!(held(&document(&[app(&name, &needs)]), Os::Linux)?, want, "app `{}`, needs: {}", name, needs);
    }
}

// --- [SENTENCES]

#[rstest]
#[case::extension_the_image_does_not_hold(
    || Ok(refused(private("portfolio", "db")?, Field::Entry(Box::new(("extensions", "pg_cron".to_owned()))), By::Member("postgres"))),
    "`portfolio.db` holds `pg_cron` in `extensions`, which `postgres` does not hold"
)]
#[case::spelling_its_member_refuses(|| Ok(refused(private("x", "s3alias")?, Field::Name, By::Spelling)), "`x.s3alias` holds a name, which its member refuses as a spelling")]
fn refusal_by_the_members_image_or_spelling_prints_one_sentence(#[case] refusal: fn() -> Result<Refusal, Refusal>, #[case] want: &str) -> Result<(), Refusal> {
    assert_eq!(refusal()?.to_string(), want, "each relation names its subjects");
    Ok(())
}
