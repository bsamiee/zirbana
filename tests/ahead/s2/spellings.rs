//! Spellings and refusals (slice S2 of `docs/research/phase-06-plan.md`): the name each derived instance takes, the spelling each share takes
//! inside its member, and each spelling or extension a member refuses at planning, written before the slice's code from its decisions alone.
//!
//! Interface these tests are written against:
//! - `zirbana_resolver::spelled(owner: &Owner, category: Category) -> String`: the one function of decision 446, an owner's text in lower case
//!   with `.` written as the character its category's data states (decision 271)
//! - `zirbana_resolver::Instance { name: Name, category: Category, shares: Vec<Share>, placed: P }`: a derived instance's name of decision 270
//! - `zirbana_types::By::Spelling`: the word of decision 447 for a spelling its member refuses, printed as `SPELLING` below
//! - `zirbana_types::By::Postgres`: reworded under decision 448 for an extension the member's image does not hold
//! - `resolved` and `placed` refusing each spelling of decision 274 and each extension outside `crates/catalog/src/postgres.extensions` of decision
//!   364, beside every other refusal of a document
//!
//! Constants left to the code: `KEY_VALUE`, the instance name of `kv()`, and `SPELLING`, the sentence of `By::Spelling`. Paths below read as this
//! file reads them once it sits at `tests/src/spellings.rs` and its golden at `tests/fixtures/spellings-full/document.json`.

use core::error::Error;
use std::collections::BTreeSet;

use nonempty_collections::{NEVec, nev};
use proptest::prelude::{Just, ProptestConfig, Strategy, prop_assert, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::select;
use rstest::rstest;
use zirbana_catalog::Category;
use zirbana_resolver::{Instance, Os, Resources, ShareKind, placed, resolved, spelled};
use zirbana_types::{By, Field, Id, Key, Name, Owner, Refusal, Subject};

use crate::document::{assert_refusals, checked};

/// Name of the instance `kv()` derives: Valkey's word with its category's, as `Category` writes it, since Valkey serves a cache, kept key-value
/// data, and a stream (decisions 270 and 484); no decision spells it.
const KEY_VALUE: &str = "valkey-key-value";

/// Sentence of a named queue refused by its spelling, in the words of gap 04.2 row 02 of the plan (decision 447); no decision spells it.
const SPELLING: &str = "`up--loads` holds a name, a spelling its member refuses";

/// Every name `pg_available_extension_versions` gives in the member's image, one per line, as trial 12 wrote it (decision 443 as amended).
const EXTENSIONS: &str = include_str!("../../crates/catalog/src/postgres.extensions");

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

/// Each share planning in `local` keeps, as the name of its instance and the text of its owner.
fn held(text: &str, system: Os) -> Result<Result<BTreeSet<(String, String)>, NEVec<Refusal>>, Shape> {
    planned(text, system).map(|planned| {
        planned.map(|Resources { containers: _, daemons: _, instances }| {
            instances.iter().flat_map(|Instance { name, category: _, shares, placed: _ }| shares.iter().map(move |share| (name.to_string(), share.owner.to_string()))).collect()
        })
    })
}

/// Each share planning in `local` keeps, as the name of its instance and its spelling in its category, a queue's on PostgreSQL's instance in
/// the queue's own.
fn spellings(text: &str, system: Os) -> Result<Result<BTreeSet<(String, String)>, NEVec<Refusal>>, Shape> {
    planned(text, system).map(|planned| {
        planned.map(|Resources { containers: _, daemons: _, instances }| {
            instances
                .iter()
                .flat_map(|Instance { name, category, shares, placed: _ }| {
                    shares.iter().map(move |share| {
                        let category = match share.kind {
                            ShareKind::Queue => Category::Queue,
                            ShareKind::Database { extensions: _, structure: _ } | ShareKind::Bucket | ShareKind::Prefix | ShareKind::Stream => *category,
                        };
                        (name.to_string(), spelled(&share.owner, category))
                    })
                })
                .collect()
        })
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

/// Apps and keys whose texts meet once `.` is dropped or case is kept, and named queues that meet them once `.` is dropped or written `-`.
const APPS: [&str; 5] = ["a", "ab", "a-b", "b", "ab-c"];
const KEYS: [&str; 6] = ["c", "bc", "Bc", "b", "BC", "cb"];
const NAMED: [&str; 4] = ["ab", "a-b", "abc", "a-bc"];
const CATEGORIES: [Category; 6] = [Category::RelationalDatabase, Category::ObjectStorage, Category::Cache, Category::KeyValue, Category::Queue, Category::Stream];

/// An unnamed request's owner of one of `APPS` and one of `KEYS`.
fn unnamed() -> impl Strategy<Value = Owner> + Clone { (select(&APPS[..]), select(&KEYS[..])).prop_filter_map("an app and a key of their rules", |(app, key)| private(app, key).ok()) }

/// A category beside two owners a request of it can hold: a named request's among them for a queue alone, the one category whose requests take a
/// name (SHAPE 03.3).
fn owners() -> impl Strategy<Value = (Category, Owner, Owner)> {
    select(&CATEGORIES[..]).prop_flat_map(|category| {
        let named = select(&NAMED[..]).prop_filter_map("a name of its rule", |name| backend(name).ok());
        let owner = match category {
            Category::Queue => prop_oneof![unnamed(), named].boxed(),
            Category::RelationalDatabase | Category::ObjectStorage | Category::Cache | Category::KeyValue | Category::Stream => unnamed().boxed(),
        };
        (Just(category), owner.clone(), owner)
    })
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

    /// Decisions 120, 271, and 272: every spelling keeps the length of its owner's text, which a member's limit measures, holds no upper case and
    /// no `.`, and two owners of one category take one spelling exactly where their texts are equal but for case, which a check refuses first.
    #[test]
    fn every_spelling_keeps_its_owners_length_and_parts_owners_unequal_but_for_case((category, one, other) in owners()) {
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

/// Decisions 109, 270, 271, and 484 over the full golden: each instance is named by its member's word, Valkey's with its category's since it
/// serves three, and each share is spelled inside it, a named queue two apps pass once.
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
        (KEY_VALUE, "photo-desk_loginstate"),
        ("valkey-stream", "photo-desk_orderevents"),
    ]);
    assert_eq!(spellings(include_str!("../fixtures/spellings-full/document.json"), system)?, Ok(want), "on {system:?}");
    Ok(())
}

// --- [ACCEPTED]

/// Decision 274 refuses `--` in a queue's spelling and `xn--` opening a bucket's alone: one hyphen, hyphens apart, `xn--` inside a bucket or
/// opening any other share, and `--` in any share but a queue, a named queue's request role among them, are kept.
#[rstest]
#[case::named_queue_holding_one_hyphen("portfolio", r#"{"inbox":{"queue":{"name":"up-loads"}}}"#, &[("postgres", "up-loads")])]
#[case::named_queue_holding_hyphens_apart("portfolio", r#"{"inbox":{"queue":{"name":"a-b-c"}}}"#, &[("postgres", "a-b-c")])]
#[case::private_queue_of_an_app_holding_one_hyphen("photo-desk", r#"{"jobs":"queue"}"#, &[("postgres", "photo-desk.jobs")])]
#[case::request_role_of_an_app_holding_two_hyphens("photo--desk", r#"{"inbox":{"queue":{"name":"uploads"}}}"#, &[("postgres", "uploads")])]
#[case::database_holding_two_hyphens("photo--desk", r#"{"db":{"postgres":{}}}"#, &[("postgres", "photo--desk.db")])]
#[case::bucket_holding_two_hyphens_inside("photo--desk", r#"{"files":{"bucket":{}}}"#, &[("seaweedfs", "photo--desk.files")])]
#[case::cache_kept_data_and_stream_holding_two_hyphens(
    "photo--desk",
    r#"{"cache":"cache","state":"kv","events":{"stream":{}}}"#,
    &[("valkey-cache", "photo--desk.cache"), (KEY_VALUE, "photo--desk.state"), ("valkey-stream", "photo--desk.events")]
)]
#[case::bucket_holding_xn_inside("photo-xn--desk", r#"{"files":{"bucket":{}}}"#, &[("seaweedfs", "photo-xn--desk.files")])]
#[case::bucket_opening_xn_and_one_hyphen("xn-photo", r#"{"files":{"bucket":{}}}"#, &[("seaweedfs", "xn-photo.files")])]
#[case::database_and_cache_opening_xn("xn--photo", r#"{"db":{"postgres":{}},"cache":"cache"}"#, &[("postgres", "xn--photo.db"), ("valkey-cache", "xn--photo.cache")])]
fn spelling_its_member_takes_is_kept(#[case] name: &str, #[case] needs: &str, #[case] want: &[(&str, &str)]) -> Result<(), Shape> {
    let want = want.iter().map(|(instance, owner)| ((*instance).to_owned(), (*owner).to_owned())).collect();
    assert_eq!(held(&document(&[app(name, needs)]), Os::Linux)?, Ok(want), "app `{name}`, needs: {needs}");
    Ok(())
}

/// Decision 364 as amended by decision 443: a database creates any extension of the member's image, every name its list holds at once.
#[test]
fn database_creating_every_extension_the_members_image_holds_is_kept() -> Result<(), Box<dyn Error>> {
    let listed = EXTENSIONS.lines().collect::<BTreeSet<_>>();
    assert_eq!(listed.len(), 55, "trial 12 counted 55 names in the built image");
    let text = document(&[app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":{}}}}}}}"#, serde_json::to_string(&listed)?))]);
    let created = planned(&text, Os::Linux)?.map(|Resources { containers: _, daemons: _, instances }| {
        instances
            .into_iter()
            .flat_map(|Instance { name: _, category: _, shares, placed: _ }| shares)
            .flat_map(|share| match share.kind {
                ShareKind::Database { extensions, structure: _ } => extensions,
                ShareKind::Bucket | ShareKind::Prefix | ShareKind::Queue | ShareKind::Stream => BTreeSet::new(),
            })
            .collect::<BTreeSet<_>>()
    });
    assert_eq!(created, Ok(listed.into_iter().map(str::to_owned).collect()), "each listed extension");
    Ok(())
}

// --- [REFUSED]

/// Decisions 274 and 447: a queue whose spelling holds `--`, which pgmq refuses (`pgmq.sql:364-367` at v1.13.2), and a bucket whose spelling
/// opens `xn--`, which SeaweedFS refuses (`weed/s3api/s3bucket/s3api_bucket.go:38-40` at 4.55), are refused at planning by their owner.
#[rstest]
#[case::named_queue_holding_two_hyphens("portfolio", r#"{"inbox":{"queue":{"name":"up--loads"}}}"#, || backend("up--loads"))]
#[case::named_queue_holding_three_hyphens("portfolio", r#"{"inbox":{"queue":{"name":"up---loads"}}}"#, || backend("up---loads"))]
#[case::named_queue_opening_xn("portfolio", r#"{"inbox":{"queue":{"name":"xn--uploads"}}}"#, || backend("xn--uploads"))]
#[case::private_queue_of_an_app_holding_two_hyphens("photo--desk", r#"{"jobs":"queue"}"#, || private("photo--desk", "jobs"))]
#[case::bucket_of_an_app_opening_xn("xn--photo", r#"{"files":{"bucket":{}}}"#, || private("xn--photo", "files"))]
#[case::bucket_of_the_shortest_app_opening_xn("xn--a", r#"{"Files":{"bucket":{}}}"#, || private("xn--a", "Files"))]
fn spelling_its_member_refuses_is_refused_by_its_owner(#[case] name: &str, #[case] needs: &str, #[case] owner: fn() -> Result<Owner, Refusal>) -> Result<(), Box<dyn Error>> {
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
fn extension_the_members_image_does_not_hold_is_refused_by_name(#[case] extension: &str) -> Result<(), Box<dyn Error>> {
    let text = document(&[app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":["vector",{}]}}}}}}"#, serde_json::to_string(extension)?))]);
    let want = refused(private("portfolio", "db")?, Field::Extension(extension.to_owned()), By::Postgres);
    assert_eq!(held(&text, Os::Linux)?, Err(nev![want]), "extension {extension:?}");
    Ok(())
}

/// Decision 387: every refusal of every request is reported at once, a spelling, an extension, and a limit each by its owner, a named queue two
/// apps pass refused once, and each other share of a refused app kept from refusal.
#[rstest]
fn every_spelling_extension_and_limit_refusal_is_reported_at_once(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Refusal> {
    let long = "q".repeat(41);
    let lab = app("xn--lab", r#"{"files":{"bucket":{}},"jobs":"queue","db":{"postgres":{"extensions":["pg_cron","vector"]}},"cache":"cache"}"#);
    let resize = app("resize", &format!(r#"{{"inbox":{{"queue":{{"name":"a--b"}}}},"{long}":"queue","db":{{"postgres":{{"extensions":["postgis-3"]}}}}}}"#));
    let ingest = app("ingest", r#"{"uploads":{"queue":{"name":"a--b"}}}"#);
    let want = [
        refused(private("xn--lab", "files")?, Field::Name, By::Spelling),
        refused(private("xn--lab", "jobs")?, Field::Name, By::Spelling),
        refused(private("xn--lab", "db")?, Field::Extension("pg_cron".to_owned()), By::Postgres),
        refused(backend("a--b")?, Field::Name, By::Spelling),
        refused(private("resize", &long)?, Field::Name, By::Limit(47)),
        refused(private("resize", "db")?, Field::Extension("postgis-3".to_owned()), By::Postgres),
    ];
    assert_refusals(&document(&[lab, resize, ingest]), |text| planned(text, system), &want, &format!("on {system:?}"));
    Ok(())
}

/// Decision 274 refuses at planning wherever a share takes its member's spelling: a self-hosted environment places a bucket on SeaweedFS and a
/// queue on PostgreSQL, so each is refused there as in `local`.
#[test]
fn spelling_its_member_refuses_is_refused_in_a_self_hosted_environment() -> Result<(), Box<dyn Error>> {
    let text = r#"{"schema":"<version>","backend":"studio",
        "account":{"secrets":{"doppler.project":{"name":"studio"}},"store":{"backblaze.b2":{"bucket":"studio-state"}}},
        "apps":[{"id":"app:xn--lab","source":{"node":{"folder":"./apps/lab"}},"needs":{"files":{"bucket":{}},"inbox":{"queue":{"name":"a--b"}}}}],
        "environments":[{"id":"environment:production","machines":[{"id":"machine:web","capacity":{"ssh":{"host":"203.0.113.7","user":"deploy"}}}]}]}"#;
    let document = checked(text)?.map_err(|refusals| format!("the check refused {:?}", Vec::from(refusals)))?;
    let environment = document.environments.first().ok_or("one environment")?;
    let got = placed(&document, environment).err().map(Vec::from).unwrap_or_default();
    let want = [refused(private("xn--lab", "files")?, Field::Name, By::Spelling), refused(backend("a--b")?, Field::Name, By::Spelling)];
    assert!(want.iter().all(|refusal| got.contains(refusal)), "environment `production`\n  got:  {got:?}\n  want among them: {want:?}");
    Ok(())
}

/// A request a generated app states, each placed by decisions 109 and 484.
#[derive(Debug, Clone, Copy)]
enum Need {
    Bucket,
    Queue,
    Database,
    Cache,
    Kv,
    Stream,
    /// A named queue whose name is the drawn text, which app `portfolio` passes.
    Named,
}

/// Openings that make `xn--` and `--` common among drawn texts, before a body a name's rule holds.
const OPENINGS: [&str; 4] = ["xn--", "xn-", "n-", ""];

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

    /// Decisions 271 and 274: a request is refused by its spelling exactly where it is a bucket of an app whose name opens `xn--`, or a queue whose
    /// text holds `--`, an app's name or a named queue's, and every other request of any app is kept on its instance.
    #[test]
    fn every_request_is_refused_by_its_spelling_exactly_where_its_member_refuses_it(
        text in (select(&OPENINGS[..]), "[xn]([xn-]{0,6}[xn])?").prop_map(|(opening, body)| format!("{opening}{body}")),
        need in select(&[Need::Bucket, Need::Queue, Need::Database, Need::Cache, Need::Kv, Need::Stream, Need::Named][..]),
    ) {
        let (needs, owner, instance, refusing) = match need {
            Need::Bucket => (r#"{"files":{"bucket":{}}}"#.to_owned(), private(&text, "files")?, "seaweedfs", text.starts_with("xn--")),
            Need::Queue => (r#"{"jobs":"queue"}"#.to_owned(), private(&text, "jobs")?, "postgres", text.contains("--")),
            Need::Database => (r#"{"db":{"postgres":{}}}"#.to_owned(), private(&text, "db")?, "postgres", false),
            Need::Cache => (r#"{"cache":"cache"}"#.to_owned(), private(&text, "cache")?, "valkey-cache", false),
            Need::Kv => (r#"{"state":"kv"}"#.to_owned(), private(&text, "state")?, KEY_VALUE, false),
            Need::Stream => (r#"{"events":{"stream":{}}}"#.to_owned(), private(&text, "events")?, "valkey-stream", false),
            Need::Named => (format!(r#"{{"inbox":{{"queue":{{"name":"{text}"}}}}}}"#), backend(&text)?, "postgres", text.contains("--")),
        };
        let name = match need {
            Need::Named => "portfolio",
            Need::Bucket | Need::Queue | Need::Database | Need::Cache | Need::Kv | Need::Stream => text.as_str(),
        };
        let want = if refusing { Err(nev![refused(owner, Field::Name, By::Spelling)]) } else { Ok(pairs([(instance, owner.to_string().as_str())])) };
        prop_assert_eq!(held(&document(&[app(name, &needs)]), Os::Linux)?, want, "app `{}`, needs: {}", name, needs);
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
#[case::spelling_its_member_refuses(|| Ok(refused(backend("up--loads")?, Field::Name, By::Spelling)), SPELLING)]
fn refusal_by_the_members_image_or_spelling_prints_one_sentence(#[case] refusal: fn() -> Result<Refusal, Refusal>, #[case] want: &str) -> Result<(), Refusal> {
    assert_eq!(refusal()?.to_string(), want, "decision 387: each relation names its subjects");
    Ok(())
}
