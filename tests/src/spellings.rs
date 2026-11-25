//! Spellings and refusals (slice S2 of `docs/research/phase-06-plan.md`): the name each derived instance takes, the spelling each share takes
//! inside its member, and each spelling or extension a member refuses at planning.
//!
//! Written ahead from decisions 270, 271, 274, and 446 to 448, and changed where decision 92 as amended refuses `--` in every name at check, so
//! a spelling holds none, `-s3alias` alone stays a member's refusal, and decision 560 takes pgmq's 47 off a queue.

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

/// What a shape refusal of a document's text is.
type Shape = serde_path_to_error::Error<serde_json::Error>;

/// A document of backend `studio` whose `apps` holds these apps, with `<version>` where the schema stands.
fn document(apps: &[String]) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(",")) }

/// One app of this name on a bare node source, stating these `needs`.
fn app(name: &str, needs: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}},"needs":{needs}}}"#) }

/// Identity of an unnamed request: its app and its key.
fn private(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? }) }

/// Identity of a named request, which belongs to the backend.
fn backend(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }

/// A field of this owner refused by this word.
fn refused(owner: Owner, field: Field, by: By) -> Refusal { Refusal::Unhonored { subject: Subject::Owner(owner), field, by } }

/// What planning a document's text in `local` gives, or every refusal of its check or of its resolving.
fn planned(text: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, Shape> { checked(text).map(|checked| checked.and_then(|document| resolved(&document, system))) }

/// Each share planning in `local` keeps, as the name of its instance (decision 270) and `spell` of the share.
fn kept(text: &str, system: Os, spell: impl Fn(&Owner, &ShareKind, Category) -> String) -> Result<Result<BTreeSet<(String, String)>, NEVec<Refusal>>, Shape> {
    planned(text, system).map(|planned| {
        planned.map(|Resources { containers: _, daemons: _, instances }| {
            instances.iter().flat_map(|Instance { category, shares, placed }| shares.iter().map(|share| (instance(*category, *placed), spell(&share.owner, &share.kind, *category)))).collect()
        })
    })
}

/// Each share planning in `local` keeps, as the name of its instance and the text of its owner.
fn held(text: &str, system: Os) -> Result<Result<BTreeSet<(String, String)>, NEVec<Refusal>>, Shape> { kept(text, system, |owner, _, _| owner.to_string()) }

/// Each share planning in `local` keeps, as the name of its instance and its spelling in its category, a queue's on PostgreSQL's instance in
/// the queue's own.
fn spellings(text: &str, system: Os) -> Result<Result<BTreeSet<(String, String)>, NEVec<Refusal>>, Shape> {
    kept(text, system, |owner, kind, category| {
        let category = match kind {
            ShareKind::Queue => Category::Queue,
            ShareKind::Database { extensions: _, structure: _ } | ShareKind::Bucket | ShareKind::Prefix | ShareKind::Stream | ShareKind::Project => category,
        };
        spelled(owner, category)
    })
}

/// Pairs of literals as `held` and `spellings` give them.
fn pairs<const N: usize>(pairs: [(&str, &str); N]) -> BTreeSet<(String, String)> { pairs.into_iter().map(|(one, other)| (one.to_owned(), other.to_owned())).collect() }

// --- [SPELLINGS]

/// Decision 271: inside every member a share's spelling is its owner text in lower case with `.` written `_`, and `-` in a bucket, its own two
/// examples first; a named queue's text holds no `.` and keeps its hyphens.
#[rstest]
#[case::database_of_the_decisions_example(|| private("portfolio", "uploadQueue"), Category::RelationalDatabase, "portfolio_uploadqueue")]
#[case::private_queue(|| private("portfolio", "uploadQueue"), Category::Queue, "portfolio_uploadqueue")]
#[case::bucket_of_the_decisions_example(|| private("portfolio", "files"), Category::ObjectStorage, "portfolio-files")]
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

/// Decision 270: a derived instance is named by its member's word, and Valkey's, which serves two categories, with its category's.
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

    /// Decisions 120, 271, and 272: every spelling keeps the length of its owner's text, which a member's limit measures, holds no upper case and
    /// no `.`, and two owners of one category take one spelling exactly where their texts are equal but for case, which a check refuses first.
    #[test]
    fn every_spelling_keeps_its_owners_length_and_parts_owners_unequal_but_for_case(
        category in select(&[Category::RelationalDatabase, Category::ObjectStorage, Category::Cache, Category::KeyValue, Category::Queue, Category::Stream][..]),
        // Apps and keys whose texts meet once `.` is dropped or case is kept, and named queues that meet them once `.` is dropped or written `-`.
        drawn in uniform2((select(&["a", "ab", "a-b", "b", "ab-c"][..]), select(&["c", "bc", "Bc", "b", "BC", "cb"][..]), select(&["ab", "a-b", "abc", "a-bc"][..]), any::<bool>())),
    ) {
        // A queue alone takes a named request's owner (SHAPE 03.3).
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

/// Decisions 109 and 270 over the bare golden: one database derives PostgreSQL's instance, named by its member's word, its share spelled under
/// decision 271.
#[rstest]
fn bare_golden_derives_the_instance_postgres_holding_its_spelled_database(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Shape> {
    assert_eq!(spellings(include_str!("../fixtures/needs-bare/document.json"), system)?, Ok(pairs([("postgres", "portfolio_db")])), "on {system:?}");
    Ok(())
}

/// Decisions 109, 270, 271, 484, and 572 over the full golden: each instance is named by its member's word, Valkey's with its category's since it
/// serves two, a stream on PostgreSQL's, and each share is spelled inside it, a named queue one app sends to and another receives once.
#[rstest]
fn full_golden_names_each_instance_and_spells_each_share_inside_it(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Shape> {
    let want = pairs([
        ("postgres", "photo-desk_maindb"),
        ("postgres", "ingest2_db"),
        ("postgres", "photo-desk_uploadqueue"),
        ("postgres", "uploads-in"),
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

/// Decisions 274 and 446: a bucket's spelling that ends `-s3alias` alone is refused, so one that comes nearest is kept, and `s3alias` in any other
/// category's spelling, whose `.` is `_`, is kept.
#[rstest]
#[case::bucket_ending_one_short("x", r#"{"s3alia":{"bucket":{}}}"#, &[("seaweedfs", "x.s3alia")])]
#[case::bucket_ending_past_it("x", r#"{"s3aliasx":{"bucket":{}}}"#, &[("seaweedfs", "x.s3aliasx")])]
#[case::bucket_opening_with_it("s3alias", r#"{"files":{"bucket":{}}}"#, &[("seaweedfs", "s3alias.files")])]
#[case::bucket_of_an_app_ending_with_it("x-s3alias", r#"{"files":{"bucket":{}}}"#, &[("seaweedfs", "x-s3alias.files")])]
#[case::database_ending_with_it("x", r#"{"s3alias":{"postgres":{}}}"#, &[("postgres", "x.s3alias")])]
#[case::cache_ending_with_it("x", r#"{"S3alias":"cache"}"#, &[("valkey-cache", "x.S3alias")])]
#[case::database_of_an_app_ending_with_it("x-s3alias", r#"{"db":{"postgres":{}}}"#, &[("postgres", "x-s3alias.db")])]
#[case::named_queue_ending_with_it("portfolio", r#"{"inbox":{"receive":{"queue":{"queue":{"name":"x-s3alias"}}}}}"#, &[("postgres", "x-s3alias")])]
#[case::hyphens_apart_in_every_share(
    "photo-desk-2",
    r#"{"db":{"postgres":{}},"files":{"bucket":{}},"cache":"cache","state":"kv","events":{"stream":{}},"jobs":"queue"}"#,
    &[
        ("postgres", "photo-desk-2.db"),
        ("postgres", "photo-desk-2.jobs"),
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

/// Decision 364 as amended by decision 443: a database creates any extension of the member's image, every name its list holds at once, pgmq
/// among none of them (decision 560).
#[test]
fn database_creating_every_extension_the_members_image_holds_is_kept() -> Result<(), Box<dyn Error>> {
    // Every name `pg_available_extension_versions` gives in the member's image, one per line, as trial 12 wrote it (decision 443 as amended).
    let listed = include_str!("../../crates/catalog/src/postgres.extensions").lines().collect::<BTreeSet<_>>();
    assert_eq!((listed.len(), listed.contains("pgmq"), listed.contains("pg_partman")), (54, false, true), "trial 12's 55 names, pgmq gone and pg_partman kept");
    let text = document(&[app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":{}}}}}}}"#, serde_json::to_string(&listed)?))]);
    let created = planned(&text, Os::Linux)?.map(|Resources { containers: _, daemons: _, instances }| {
        instances
            .into_iter()
            .flat_map(|Instance { category: _, shares, placed: _ }| shares)
            .flat_map(|share| match share.kind {
                ShareKind::Database { extensions, structure: _ } => extensions,
                ShareKind::Bucket | ShareKind::Prefix | ShareKind::Queue | ShareKind::Stream | ShareKind::Project => BTreeSet::new(),
            })
            .collect::<BTreeSet<_>>()
    });
    assert_eq!(created, Ok(listed.into_iter().map(str::to_owned).collect()), "each listed extension");
    Ok(())
}

/// decision 560: a queue's name is a value of the work schema's job table, which nothing cuts, so pgmq's 47 is gone from a
/// private queue and a named one, where a named queue's request, whose role takes its owner text, still holds 63 (decision 273).
#[rstest]
#[case::private_queue_past_47("portfolio", &format!(r#"{{"{}":"queue"}}"#, "q".repeat(80)), "postgres", &format!("portfolio.{}", "q".repeat(80)))]
#[case::named_queue_of_63("portfolio", &format!(r#"{{"inbox":{{"receive":{{"queue":{{"queue":{{"name":"{}"}}}}}}}}}}"#, "u".repeat(63)), "postgres", &"u".repeat(63))]
fn queue_past_pgmqs_limit_is_kept(#[case] name: &str, #[case] needs: &str, #[case] instance: &str, #[case] owner: &str) -> Result<(), Shape> {
    assert_eq!(held(&document(&[app(name, needs)]), Os::Linux)?, Ok(pairs([(instance, owner)])), "app `{name}`, needs: {needs}");
    Ok(())
}

// --- [REFUSED]

/// Decisions 274 and 447: a bucket whose spelling ends `-s3alias`, which SeaweedFS 4.55 refuses (`weed/s3api/s3bucket/s3api_bucket.go:41-43`),
/// is refused at planning by its owner, whatever the case of its key.
#[rstest]
#[case::key_of_the_word("x", r#"{"s3alias":{"bucket":{}}}"#, || private("x", "s3alias"))]
#[case::key_in_another_case("photo-desk", r#"{"S3Alias":{"bucket":{}}}"#, || private("photo-desk", "S3Alias"))]
#[case::beside_a_bucket_kept("x", r#"{"s3alias":{"bucket":{}},"files":{"bucket":{}}}"#, || private("x", "s3alias"))]
fn bucket_spelling_its_member_refuses_is_refused_by_its_owner(#[case] name: &str, #[case] needs: &str, #[case] owner: fn() -> Result<Owner, Refusal>) -> Result<(), Box<dyn Error>> {
    assert_eq!(held(&document(&[app(name, needs)]), Os::Linux)?, Err(nev![refused(owner()?, Field::Name, By::Spelling)]), "app `{name}`, needs: {needs}");
    Ok(())
}

/// Decisions 364 and 448: an extension outside the member's image list is refused by name, beside `vector`, which it holds and keeps.
#[rstest]
#[case::name_pg_available_extensions_gives_and_no_database_creates("postgis-3")]
#[case::name_the_image_holds_in_another_case("Vector")]
#[case::underscore_where_the_image_holds_a_hyphen("uuid_ossp")]
#[case::empty("")]
#[case::pgdg_builds_it_for_19_and_no_image_holds_it("pg_cron")]
#[case::the_queue_extension_the_image_no_longer_holds("pgmq")]
fn extension_the_members_image_does_not_hold_is_refused_by_name(#[case] extension: &str) -> Result<(), Box<dyn Error>> {
    let text = document(&[app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":["vector",{}]}}}}}}"#, serde_json::to_string(extension)?))]);
    let want = refused(private("portfolio", "db")?, Field::Extension(extension.to_owned()), By::Postgres);
    assert_eq!(held(&text, Os::Linux)?, Err(nev![want]), "extension {extension:?}");
    Ok(())
}

/// Decision 387: every refusal of every request is reported at once, a spelling, an extension, and a limit each by its owner, and each other share
/// of a refused app kept from refusal.
#[rstest]
fn every_spelling_extension_and_limit_refusal_is_reported_at_once(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Refusal> {
    let long = "d".repeat(51);
    let lab = app("lab", r#"{"s3alias":{"bucket":{}},"jobs":"queue","db":{"postgres":{"extensions":["pg_cron","vector"]}},"cache":"cache"}"#);
    let resize = app("resize", &format!(r#"{{"inbox":{{"receive":{{"queue":{{"queue":{{"name":"uploads"}}}}}}}},"{long}":{{"postgres":{{"extensions":["postgis-3"]}}}}}}"#));
    let ingest = app("ingest", r#"{"uploads":{"queue":{"name":"uploads"}}}"#);
    let want = [
        refused(private("lab", "s3alias")?, Field::Name, By::Spelling),
        refused(private("lab", "db")?, Field::Extension("pg_cron".to_owned()), By::Postgres),
        refused(private("resize", &long)?, Field::Name, By::Limit(57)),
        refused(private("resize", &long)?, Field::Extension("postgis-3".to_owned()), By::Postgres),
    ];
    assert_refusals(&document(&[lab, resize, ingest]), |text| planned(text, system), &want, &format!("on {system:?}"));
    Ok(())
}

/// Decision 274 refuses at planning wherever a share takes its member's spelling: a self-hosted environment places a bucket on SeaweedFS, so it is
/// refused there as in `local`.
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

/// A request a generated app states, each placed by decisions 109, 484, and 572.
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

    /// Decisions 271, 274, and 446: a request is refused by its spelling exactly where it is a bucket whose spelling ends `-s3alias`, an app's name
    /// and its key written in any case, and every other request of any app and key is kept on its instance.
    #[test]
    fn every_request_is_refused_by_its_spelling_exactly_where_its_member_refuses_it(
        name in prop_oneof!["[a-z]{1,3}", "[a-z]{1,3}-s3alia[s]?", "[a-z]-[s3]{1,2}alias"].prop_filter("app `pg` is refused at check (decision 365)", |name| name != "pg"),
        key in prop_oneof!["[sS]3[aA]lias", "[sS]3[aA]lia", "[a-z]{1,4}", "[sS]3[aA]lias[a-z]"]
            .prop_filter("a key every language's file spells (decision 104)", |key| Key::try_new(key.as_str()).is_ok()),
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
        // The rule restated over the owner's text, apart from `spelled`: a bucket's `.` is `-`, and case folds.
        let refusing = matches!(need, Need::Bucket) && format!("{name}-{key}").to_ascii_lowercase().ends_with("-s3alias");
        let want = if refusing { Err(nev![refused(owner, Field::Name, By::Spelling)]) } else { Ok(pairs([(instance, owner.to_string().as_str())])) };
        prop_assert_eq!(held(&document(&[app(&name, &needs)]), Os::Linux)?, want, "app `{}`, needs: {}", name, needs);
    }
}

// --- [SENTENCES]

/// Decisions 387, 447, and 448: a refused extension names the member's image, which PGDG's builds for 19 make true of `pg_cron` where "PostgreSQL
/// cannot install" was false, and a refused spelling names its member.
#[rstest]
#[case::extension_the_image_does_not_hold(
    || Ok(refused(private("portfolio", "db")?, Field::Extension("pg_cron".to_owned()), By::Postgres)),
    "`portfolio.db` holds `pg_cron` in `extensions`, which the member's image does not hold"
)]
#[case::spelling_its_member_refuses(|| Ok(refused(private("x", "s3alias")?, Field::Name, By::Spelling)), "`x.s3alias` holds a name, which its member refuses as a spelling")]
fn refusal_by_the_members_image_or_spelling_prints_one_sentence(#[case] refusal: fn() -> Result<Refusal, Refusal>, #[case] want: &str) -> Result<(), Refusal> {
    assert_eq!(refusal()?.to_string(), want, "decision 387: each relation names its subjects");
    Ok(())
}
