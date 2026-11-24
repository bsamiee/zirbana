//! The catalog's first members as data, and the resolver over the `needs` of each app: one derived instance per category and member in `local`, each holding one share per request,
//! or every refusal a request forces.
//!
//! The interface these tests state, which no crate holds yet:
//! - `zirbana_catalog::Category`: `RelationalDatabase`, `ObjectStorage`, `Cache`, `Queue`, `Stream`, the rows of DESIGN 06.1 an app asks for that have a first member
//! - `zirbana_catalog::Member`: `Postgres`, `Valkey`, `Seaweedfs`, a product that fills one category or two (ARCHITECTURE 06.1, DESIGN [109]),
//!   whose `Display` is the member's word a queue's or a stream's `store` holds (DESIGN 06.5, SHAPE 05.2)
//! - `zirbana_catalog::Form`: `Machine`, a value that selects a form (DESIGN 06.2[05]), and no cluster form exists before step [08] (ARCHITECTURE 06.5)
//! - `zirbana_catalog::properties(Category) -> &'static [&'static str]`, the property vocabulary a category states (DESIGN 06.2[02], [107])
//! - `Category`, `Member`, and `Form` derive `Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord`
//! - `zirbana_types::Owner`, the identity of a request (DESIGN [100]): `App { app: Id<{ Kind::App }>, key: Key }` for an unnamed request, whose `Display` is `<app>.<key>`
//!   (SHAPE 03.3), and `Backend { name: Name }` for a named one, deriving `Debug, Clone, PartialEq, Eq, PartialOrd, Ord`
//! - `zirbana_resolver::Resources { containers, daemons, instances }`, where `instances` is a `Vec<Instance>` of `local`
//! - `zirbana_resolver::Instance`, whose fields these tests read: `category: Category`, `member: Member`, `form: Form`, `image`, its member's image pin of any type with
//!   `PartialEq + Debug` (DESIGN 06.2[04]), and `shares: Vec<Share>`; its readiness and any other field is read by no test here
//! - `zirbana_resolver::Share`, one variant per share kind of DESIGN 06.1: `Database { owner: Owner, extensions: BTreeSet<String> }`, `Bucket { owner: Owner }`,
//!   `Prefix { owner: Owner }`, `Queue { owner: Owner }`, `Stream { owner: Owner }`, deriving `Debug, Clone, PartialEq, Eq, PartialOrd, Ord`
//! - `zirbana_types::Refusal::Extension { app: Id<{ Kind::App }>, key: Key, extension: String }`: an extension PostgreSQL 19 cannot install, refused by name (DESIGN 06.6)
//! - `zirbana_types::Refusal::Share { owner: Owner, limit: usize }`: one per share whose name, derived from its app and key or from its shared name, runs past its member's
//!   limit, 63 for a PostgreSQL identifier and 47 for a pgmq queue (DESIGN [111])
//! - Both refusals are raised by `zirbana_resolver::resolved`, which joins them with every other refusal of a document
//!
//! The package `zirbana-tests` takes `zirbana-catalog` as a development dependency. Golden documents of this slice sit under `fixtures`, with no definition, since no builder of a
//! request exists.

use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::{btree_map, vec as list};
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::{select, subsequence};
use rstest::rstest;
use zirbana_catalog::{Category, Form, Member, properties};
use zirbana_resolver::{Resources, Share, System, resolved};
use zirbana_types::{DocumentError, Id, Key, Name, Owner, Refusal, decoded};

const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// A document of backend `studio` whose `apps` holds these apps, with `<version>` where the schema stands.
fn document(apps: &[String]) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(",")) }

/// One app of this name on a bare node source, stating these `needs`.
fn app(name: &str, needs: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}},"needs":{needs}}}"#) }

/// Refusals in one order, by their text, since no line orders them.
fn ordered(refusals: impl IntoIterator<Item = Refusal>) -> Vec<Refusal> {
    let mut refusals = refusals.into_iter().collect::<Vec<_>>();
    refusals.sort_by_cached_key(ToString::to_string);
    refusals
}

/// What planning a document's text gives on a system: the resources it resolves to, or every refusal of its rules across fields or of its resolving, in one order.
fn planned(text: &str, system: System) -> Result<Result<Resources, Vec<Refusal>>, DocumentError> {
    match decoded(text.replace("<version>", ENGINE).as_bytes()) {
        Ok(document) => Ok(resolved(&document, system).map_err(ordered)),
        Err(DocumentError::Rules(refusals)) => Ok(Err(ordered(refusals))),
        Err(shape @ DocumentError::Shape(_)) => Err(shape),
    }
}

/// One derived instance as these tests read it: its category, member, form, and shares.
type Seen = (Category, Member, Form, Vec<Share>);

/// Instances of an outcome in one order, each with its shares in one order, since no line orders instances or shares.
fn instances(outcome: Result<Resources, Vec<Refusal>>) -> Result<Vec<Seen>, Vec<Refusal>> {
    outcome.map(|resources| sorted(resources.instances.into_iter().map(|instance| (instance.category, instance.member, instance.form, instance.shares)).collect()))
}

/// Instances in one order, each with its shares in one order.
fn sorted(seen: Vec<Seen>) -> Vec<Seen> {
    let mut seen = seen
        .into_iter()
        .map(|(category, member, form, mut shares)| {
            shares.sort();
            (category, member, form, shares)
        })
        .collect::<Vec<_>>();
    seen.sort();
    seen
}

/// What the resolver derives in `local` for a document of these apps, on a system.
fn derived(apps: &[String], system: System) -> Result<Result<Vec<Seen>, Vec<Refusal>>, DocumentError> { planned(&document(apps), system).map(instances) }

/// An instance in `local`, which takes a `machine` form (DESIGN 07.3), of this category and member, holding these shares.
fn machine(category: Category, member: Member, shares: impl IntoIterator<Item = Share>) -> Seen {
    let mut shares = shares.into_iter().collect::<Vec<_>>();
    shares.sort();
    (category, member, Form::Machine, shares)
}

/// Identity of an unnamed request: its app and its key (SHAPE 03.3).
fn private(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? }) }

/// Identity of a named request, which belongs to the backend (SHAPE 03.3).
fn backend(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }

/// A database share of an unnamed request, creating these extensions.
fn database(app: &str, key: &str, extensions: &[&str]) -> Result<Share, Refusal> {
    Ok(Share::Database { owner: private(app, key)?, extensions: extensions.iter().map(|extension| (*extension).to_owned()).collect() })
}

/// The longest name a writer may choose, 63 characters (DESIGN [92]).
fn longest() -> String { "p".repeat(63) }

// --- [CATALOG]

#[rstest]
#[case::relational_database(Category::RelationalDatabase, &["DATABASE", "HOST", "PASSWORD", "POOL_URL", "PORT", "URL", "USER"])]
#[case::queue(Category::Queue, &["NAME", "STORE", "URL"])]
#[case::stream(Category::Stream, &["NAME", "STORE", "URL"])]
fn category_states_its_one_fixed_property_vocabulary(#[case] category: Category, #[case] want: &[&str]) {
    let mut got = properties(category).to_vec();
    got.sort_unstable();
    assert_eq!(got, want, "DESIGN 05: the properties of {category:?}, each once");
}

#[test]
fn object_storage_gives_its_bucket() {
    assert!(properties(Category::ObjectStorage).contains(&"BUCKET"), "SHAPE 05.1: `ZIRBANA_FILES_BUCKET`, got {:?}", properties(Category::ObjectStorage));
}

#[test]
fn postgres_is_the_word_a_queue_store_holds() {
    assert_eq!(Member::Postgres.to_string(), "postgres", "SHAPE 05.2: `queue({{ store: 'postgres', url, name }})`");
}

#[test]
fn unnamed_request_is_identified_by_its_app_and_key() -> Result<(), Refusal> {
    assert_eq!(private("portfolio", "db")?.to_string(), "portfolio.db", "SHAPE 03.3: its id is `<app>.<key>`");
    Ok(())
}

// --- [GOLDEN]

#[rstest]
fn bare_document_derives_one_postgres_instance_holding_its_database(#[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let want = vec![machine(Category::RelationalDatabase, Member::Postgres, [database("portfolio", "db", &[])?])];
    assert_eq!(planned(include_str!("fixtures/needs-bare/document.json"), system).map(instances)?, Ok(want), "the bare golden document on {system:?}");
    Ok(())
}

#[rstest]
fn full_document_derives_one_instance_per_category_and_member_holding_every_share(#[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let resources = planned(include_str!("fixtures/needs-full/document.json"), system)?.map_err(|refusals| format!("refused: {refusals:?}"))?;
    let containers = resources.containers.iter().map(|container| container.id.name.as_ref().to_owned()).collect::<Vec<_>>();
    assert_eq!((containers, resources.daemons.len()), (vec!["search".to_owned()], 0), "`local` keeps its container beside derived instances on {system:?}");
    let want = sorted(vec![
        machine(
            Category::RelationalDatabase,
            Member::Postgres,
            [
                database("portfolio", "db", &["vector"])?,
                database("resize", "db", &["pg_cron", "pg_partman", "postgis"])?,
                Share::Queue { owner: private("portfolio", "jobs")? },
                Share::Queue { owner: backend("uploads")? },
            ],
        ),
        machine(Category::ObjectStorage, Member::Seaweedfs, [Share::Bucket { owner: private("portfolio", "files")? }, Share::Bucket { owner: private("resize", "thumbs")? }]),
        machine(Category::Cache, Member::Valkey, [Share::Prefix { owner: private("portfolio", "cache")? }, Share::Prefix { owner: private("resize", "cache")? }]),
        machine(Category::Stream, Member::Valkey, [Share::Stream { owner: private("portfolio", "events")? }]),
    ]);
    assert_eq!(instances(Ok(resources)), Ok(want), "the full golden document on {system:?}");
    Ok(())
}

/// DESIGN [109]: Valkey serves a cache and a stream as two instances from one pin, and DESIGN 06.2[04] gives each member its own pin.
#[test]
fn cache_and_stream_instances_run_one_image_pin_apart_from_every_other_member() -> Result<(), Box<dyn core::error::Error>> {
    let resources = planned(include_str!("fixtures/needs-full/document.json"), System::Linux)?.map_err(|refusals| format!("refused: {refusals:?}"))?;
    let image = |category: Category| resources.instances.iter().find(|instance| instance.category == category).map(|instance| &instance.image);
    let (database, bucket, cache, stream) = (image(Category::RelationalDatabase), image(Category::ObjectStorage), image(Category::Cache), image(Category::Stream));
    assert!([database, bucket, cache, stream].iter().all(Option::is_some), "an instance of each category: {:?}", resources.instances.len());
    assert_eq!(cache, stream, "Valkey's one pin");
    assert_ne!(database, cache, "PostgreSQL's pin against Valkey's");
    assert_ne!(bucket, cache, "SeaweedFS's pin against Valkey's");
    assert_ne!(database, bucket, "PostgreSQL's pin against SeaweedFS's");
    Ok(())
}

// --- [EMPTY]

/// DESIGN 05: categories left out of every app and every environment create nothing.
#[rstest]
#[case::no_apps(r#"{"schema":"<version>","backend":"studio"}"#)]
#[case::apps_of_no_app(r#"{"schema":"<version>","backend":"studio","apps":[]}"#)]
#[case::app_without_needs(r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}}}]}"#)]
#[case::needs_of_no_key(r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"needs":{}}]}"#)]
#[case::settings_and_processes_alone(
    r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},
        "settings":{"logLevel":{"setting":"info"},"stripeKey":"secret"},"processes":{"web":{"port":3000}}}]}"#
)]
#[case::local_container_alone(r#"{"schema":"<version>","backend":"studio","local":{"containers":[{"id":"container:search","image":"<image>"}]}}"#)]
fn document_requesting_no_share_derives_no_instance(#[case] text: &str, #[values(System::Mac, System::Linux)] system: System) -> Result<(), DocumentError> {
    assert_eq!(planned(text, system).map(instances)?, Ok(Vec::new()), "document: {text} on {system:?}");
    Ok(())
}

// --- [ACCEPTED]

/// DESIGN 06.1: each request takes its category's default member, and DESIGN [109] places a queue's share on PostgreSQL, whose category is the relational database.
#[rstest]
#[case::database(r#"{"db":{"postgres":{}}}"#, Category::RelationalDatabase, Member::Postgres, || database("portfolio", "db", &[]))]
#[case::bucket(r#"{"files":"bucket"}"#, Category::ObjectStorage, Member::Seaweedfs, || Ok(Share::Bucket { owner: private("portfolio", "files")? }))]
#[case::cache(r#"{"cache":"cache"}"#, Category::Cache, Member::Valkey, || Ok(Share::Prefix { owner: private("portfolio", "cache")? }))]
#[case::stream(r#"{"events":"stream"}"#, Category::Stream, Member::Valkey, || Ok(Share::Stream { owner: private("portfolio", "events")? }))]
#[case::private_queue(r#"{"jobs":"queue"}"#, Category::RelationalDatabase, Member::Postgres, || Ok(Share::Queue { owner: private("portfolio", "jobs")? }))]
#[case::shared_queue(r#"{"inbox":{"queue":{"name":"uploads"}}}"#, Category::RelationalDatabase, Member::Postgres, || Ok(Share::Queue { owner: backend("uploads")? }))]
fn request_alone_derives_one_instance_of_its_member_holding_its_share(
    #[case] needs: &str,
    #[case] category: Category,
    #[case] member: Member,
    #[case] share: fn() -> Result<Share, Refusal>,
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(derived(&[app("portfolio", needs)], system)?, Ok(vec![machine(category, member, [share()?])]), "needs: {needs} on {system:?}");
    Ok(())
}

/// DESIGN [109]: a derived instance is one per category and member, so a request of one category from a second app takes a second share of the first app's instance.
#[rstest]
#[case::database(r#"{"postgres":{}}"#, Category::RelationalDatabase, Member::Postgres, |owner| Share::Database { owner, extensions: BTreeSet::new() })]
#[case::bucket(r#""bucket""#, Category::ObjectStorage, Member::Seaweedfs, |owner| Share::Bucket { owner })]
#[case::cache(r#""cache""#, Category::Cache, Member::Valkey, |owner| Share::Prefix { owner })]
#[case::stream(r#""stream""#, Category::Stream, Member::Valkey, |owner| Share::Stream { owner })]
#[case::private_queue(r#""queue""#, Category::RelationalDatabase, Member::Postgres, |owner| Share::Queue { owner })]
fn one_key_in_two_apps_takes_two_shares_of_one_instance(
    #[case] request: &str,
    #[case] category: Category,
    #[case] member: Member,
    #[case] share: fn(Owner) -> Share,
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    let apps = [app("portfolio", &format!(r#"{{"main":{request}}}"#)), app("resize", &format!(r#"{{"main":{request}}}"#))];
    let want = vec![machine(category, member, [share(private("portfolio", "main")?), share(private("resize", "main")?)])];
    assert_eq!(derived(&apps, system)?, Ok(want), "request: {request} under `main` of two apps on {system:?}");
    Ok(())
}

#[rstest]
fn two_keys_of_one_category_in_one_app_take_two_shares_of_one_instance(#[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let apps = [app("portfolio", r#"{"db":{"postgres":{}},"analytics":{"postgres":{}}}"#)];
    let want = vec![machine(Category::RelationalDatabase, Member::Postgres, [database("portfolio", "db", &[])?, database("portfolio", "analytics", &[])?])];
    assert_eq!(derived(&apps, system)?, Ok(want), "two databases of one app on {system:?}");
    Ok(())
}

/// DESIGN [109]: a queue has no server of its own, and its share sits on the environment's PostgreSQL instance beside each database.
#[rstest]
#[case::of_one_app(&[app("portfolio", r#"{"db":{"postgres":{}},"jobs":"queue"}"#)], "portfolio")]
#[case::of_two_apps(&[app("portfolio", r#"{"db":{"postgres":{}}}"#), app("resize", r#"{"jobs":"queue"}"#)], "resize")]
fn database_and_queue_are_two_shares_of_one_postgres_instance(
    #[case] apps: &[String],
    #[case] queued: &str,
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    let want = vec![machine(Category::RelationalDatabase, Member::Postgres, [database("portfolio", "db", &[])?, Share::Queue { owner: private(queued, "jobs")? }])];
    assert_eq!(derived(apps, system)?, Ok(want), "apps: {apps:?} on {system:?}");
    Ok(())
}

/// DESIGN 06.5: a stream never shares a cache instance, and DESIGN [109] makes them two instances of Valkey.
#[rstest]
#[case::of_one_app(&[app("portfolio", r#"{"cache":"cache","events":"stream"}"#)], "portfolio")]
#[case::of_two_apps(&[app("portfolio", r#"{"cache":"cache"}"#), app("resize", r#"{"events":"stream"}"#)], "resize")]
fn cache_and_stream_are_two_valkey_instances(#[case] apps: &[String], #[case] streaming: &str, #[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let want = sorted(vec![
        machine(Category::Cache, Member::Valkey, [Share::Prefix { owner: private("portfolio", "cache")? }]),
        machine(Category::Stream, Member::Valkey, [Share::Stream { owner: private(streaming, "events")? }]),
    ]);
    assert_eq!(derived(apps, system)?, Ok(want), "apps: {apps:?} on {system:?}");
    Ok(())
}

/// SHAPE 03.3: a named request belongs to the backend, and a second app shares it by passing that same value.
#[rstest]
#[case::under_one_key("uploads", "uploads")]
#[case::under_two_keys("uploads", "inbox")]
fn named_queue_passed_by_two_apps_is_one_share(#[case] first: &str, #[case] second: &str, #[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let apps = [app("portfolio", &format!(r#"{{"{first}":{{"queue":{{"name":"uploads"}}}}}}"#)), app("resize", &format!(r#"{{"{second}":{{"queue":{{"name":"uploads"}}}}}}"#))];
    let want = vec![machine(Category::RelationalDatabase, Member::Postgres, [Share::Queue { owner: backend("uploads")? }])];
    assert_eq!(derived(&apps, system)?, Ok(want), "apps: {apps:?} on {system:?}");
    Ok(())
}

/// SHAPE 03.3: an unnamed request is private to its app under `<app>.<key>`, apart from a named request of the same word.
#[rstest]
fn private_queue_and_named_queue_of_one_word_are_two_shares(#[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let apps = [app("portfolio", r#"{"uploads":"queue"}"#), app("resize", r#"{"jobs":{"queue":{"name":"uploads"}}}"#)];
    let want = vec![machine(Category::RelationalDatabase, Member::Postgres, [Share::Queue { owner: private("portfolio", "uploads")? }, Share::Queue { owner: backend("uploads")? }])];
    assert_eq!(derived(&apps, system)?, Ok(want), "apps: {apps:?} on {system:?}");
    Ok(())
}

/// DESIGN 06.6: a shared instance installs the union of its apps' lists, and each database creates its own.
#[rstest]
fn each_database_keeps_its_own_extensions_on_one_instance(#[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let apps = [app("portfolio", r#"{"db":{"postgres":{"extensions":["vector"]}}}"#), app("resize", r#"{"db":{"postgres":{"extensions":["postgis","vector"]}}}"#)];
    let want = vec![machine(Category::RelationalDatabase, Member::Postgres, [database("portfolio", "db", &["vector"])?, database("resize", "db", &["postgis", "vector"])?])];
    assert_eq!(derived(&apps, system)?, Ok(want), "apps: {apps:?} on {system:?}");
    Ok(())
}

/// DESIGN 06.6: the extensions `vector`, `postgis`, `pg_cron`, and `pg_partman` are confirmed for PostgreSQL 19.
#[rstest]
fn extension_confirmed_for_postgres_nineteen_is_kept_by_its_database(
    #[values("vector", "postgis", "pg_cron", "pg_partman")] extension: &str,
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    let apps = [app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":["{extension}"]}}}}}}"#))];
    assert_eq!(derived(&apps, system)?, Ok(vec![machine(Category::RelationalDatabase, Member::Postgres, [database("portfolio", "db", &[extension])?])]), "{extension} on {system:?}");
    Ok(())
}

/// DESIGN [111]: a named queue's name derives from its shared name alone, so the length of an app's name decides nothing for it.
#[test]
fn named_queue_of_an_app_of_the_longest_name_is_kept() -> Result<(), Box<dyn core::error::Error>> {
    let apps = [app(&longest(), r#"{"inbox":{"queue":{"name":"uploads"}}}"#)];
    assert_eq!(derived(&apps, System::Linux)?, Ok(vec![machine(Category::RelationalDatabase, Member::Postgres, [Share::Queue { owner: backend("uploads")? }])]), "apps: {apps:?}");
    Ok(())
}

// --- [REFUSED]

/// DESIGN 06.6: the extensions `timescaledb` and `pg_search` are not installable on 19, and are refused at planning by name.
#[rstest]
#[case::timescaledb(r#"["timescaledb"]"#, &["timescaledb"])]
#[case::pg_search(r#"["pg_search"]"#, &["pg_search"])]
#[case::beside_one_confirmed(r#"["vector","timescaledb"]"#, &["timescaledb"])]
#[case::both(r#"["pg_search","timescaledb"]"#, &["pg_search", "timescaledb"])]
fn extension_postgres_nineteen_cannot_install_is_refused_by_name(
    #[case] extensions: &str,
    #[case] refused: &[&str],
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    let apps = [app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":{extensions}}}}}}}"#))];
    let (portfolio, db) = (Id { name: Name::try_new("portfolio")? }, Key::try_new("db")?);
    let want = refused.iter().map(|extension| Refusal::Extension { app: portfolio.clone(), key: db.clone(), extension: (*extension).to_owned() });
    assert_eq!(derived(&apps, system)?, Err(ordered(want)), "extensions: {extensions} on {system:?}");
    Ok(())
}

/// DESIGN [111]: PostgreSQL cuts an identifier at 63 bytes, pgmq refuses a queue name over 47 characters, and a name past its member's limit is refused by name.
/// A derived name holds its key or its shared name whole, so each row sits past the limit whatever joins the app's name and the key.
#[rstest]
#[case::database_of_a_key_past_the_limit("portfolio", &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(64)), || private("portfolio", &"d".repeat(64)), 63)]
#[case::database_of_an_app_of_the_longest_name(&longest(), r#"{"db":{"postgres":{}}}"#, || private(&longest(), "db"), 63)]
#[case::private_queue_of_a_key_past_the_limit("portfolio", &format!(r#"{{"{}":"queue"}}"#, "q".repeat(48)), || private("portfolio", &"q".repeat(48)), 47)]
#[case::private_queue_of_an_app_of_the_longest_name(&longest(), r#"{"jobs":"queue"}"#, || private(&longest(), "jobs"), 47)]
#[case::named_queue_one_past_the_limit("portfolio", &format!(r#"{{"inbox":{{"queue":{{"name":"{}"}}}}}}"#, "u".repeat(48)), || backend(&"u".repeat(48)), 47)]
#[case::named_queue_of_the_longest_name("portfolio", &format!(r#"{{"inbox":{{"queue":{{"name":"{}"}}}}}}"#, longest()), || backend(&longest()), 47)]
fn share_whose_name_runs_past_its_members_limit_is_refused_by_its_owner(
    #[case] name: &str,
    #[case] needs: &str,
    #[case] owner: fn() -> Result<Owner, Refusal>,
    #[case] limit: usize,
    #[values(System::Mac, System::Linux)] system: System,
) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(derived(&[app(name, needs)], system)?, Err(vec![Refusal::Share { owner: owner()?, limit }]), "app `{name}`, needs: {needs} on {system:?}");
    Ok(())
}

#[test]
fn named_queue_past_the_limit_is_refused_once_however_many_apps_pass_it() -> Result<(), Box<dyn core::error::Error>> {
    let name = "u".repeat(48);
    let needs = format!(r#"{{"inbox":{{"queue":{{"name":"{name}"}}}}}}"#);
    let apps = [app("portfolio", &needs), app("resize", &needs), app("ingest", &needs)];
    assert_eq!(derived(&apps, System::Linux)?, Err(vec![Refusal::Share { owner: backend(&name)?, limit: 47 }]), "one share, one refusal: {apps:?}");
    Ok(())
}

#[rstest]
fn every_refusal_of_every_request_is_reported_at_once(#[values(System::Mac, System::Linux)] system: System) -> Result<(), Box<dyn core::error::Error>> {
    let (queue, named, database) = ("q".repeat(48), "u".repeat(48), "d".repeat(64));
    let apps = [
        app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":["timescaledb","vector"]}}}},"{queue}":"queue","inbox":{{"queue":{{"name":"{named}"}}}}}}"#)),
        app("resize", &format!(r#"{{"db":{{"postgres":{{"extensions":["pg_search"]}}}},"{database}":{{"postgres":{{}}}},"inbox":{{"queue":{{"name":"{named}"}}}}}}"#)),
    ];
    let want = [
        Refusal::Extension { app: Id { name: Name::try_new("portfolio")? }, key: Key::try_new("db")?, extension: "timescaledb".to_owned() },
        Refusal::Extension { app: Id { name: Name::try_new("resize")? }, key: Key::try_new("db")?, extension: "pg_search".to_owned() },
        Refusal::Share { owner: private("portfolio", &queue)?, limit: 47 },
        Refusal::Share { owner: backend(&named)?, limit: 47 },
        Refusal::Share { owner: private("resize", &database)?, limit: 63 },
    ];
    assert_eq!(derived(&apps, system)?, Err(ordered(want)), "apps: {apps:?} on {system:?}");
    Ok(())
}

// --- [PROPERTIES]

/// Keys a generated app states, no two of which yield one variable.
const KEYS: [&str; 4] = ["alpha", "beta", "gamma", "delta"];

/// Apps of a generated document, in order.
const APPS: [&str; 3] = ["portfolio", "resize", "ingest"];

/// A request a generated app states.
#[derive(Debug, Clone)]
enum Need {
    Postgres(Vec<&'static str>),
    Bucket,
    Cache,
    Stream,
    Queue,
    Shared(&'static str),
}

/// Every request, a database with any of the extensions confirmed for PostgreSQL 19, and a named queue of one of two names.
fn need() -> impl Strategy<Value = Need> {
    prop_oneof![
        subsequence(vec!["vector", "postgis", "pg_cron", "pg_partman"], 0..=4).prop_map(Need::Postgres),
        Just(Need::Bucket),
        Just(Need::Cache),
        Just(Need::Stream),
        Just(Need::Queue),
        select(vec!["uploads", "inbox"]).prop_map(Need::Shared),
    ]
}

/// A request as a document writes it.
fn written(need: &Need) -> String {
    match need {
        Need::Postgres(extensions) => format!(r#"{{"postgres":{{"extensions":{}}}}}"#, serde_json::Value::from(extensions.clone())),
        Need::Bucket => r#""bucket""#.to_owned(),
        Need::Cache => r#""cache""#.to_owned(),
        Need::Stream => r#""stream""#.to_owned(),
        Need::Queue => r#""queue""#.to_owned(),
        Need::Shared(name) => format!(r#"{{"queue":{{"name":"{name}"}}}}"#),
    }
}

/// The instance a request lands on and the share it takes there, by the default member of DESIGN 06.1 and the queue's place of DESIGN [109].
fn placed(need: &Need, app: &str, key: &str) -> Result<((Category, Member), Share), Refusal> {
    Ok(match need {
        Need::Postgres(extensions) => ((Category::RelationalDatabase, Member::Postgres), database(app, key, extensions)?),
        Need::Bucket => ((Category::ObjectStorage, Member::Seaweedfs), Share::Bucket { owner: private(app, key)? }),
        Need::Cache => ((Category::Cache, Member::Valkey), Share::Prefix { owner: private(app, key)? }),
        Need::Stream => ((Category::Stream, Member::Valkey), Share::Stream { owner: private(app, key)? }),
        Need::Queue => ((Category::RelationalDatabase, Member::Postgres), Share::Queue { owner: private(app, key)? }),
        Need::Shared(name) => ((Category::RelationalDatabase, Member::Postgres), Share::Queue { owner: backend(name)? }),
    })
}

/// The instances a model derives for these apps: one per category and member that some request lands on, holding each distinct share once.
fn modelled(apps: &[BTreeMap<&'static str, Need>]) -> Result<Vec<Seen>, Refusal> {
    let landed = APPS.iter().zip(apps).flat_map(|(app, needs)| needs.iter().map(move |(key, need)| placed(need, app, key))).collect::<Result<Vec<_>, _>>()?;
    let by = landed.into_iter().fold(BTreeMap::<(Category, Member), BTreeSet<Share>>::new(), |mut by, (at, share)| {
        by.entry(at).or_default().insert(share);
        by
    });
    Ok(sorted(by.into_iter().map(|((category, member), shares)| machine(category, member, shares)).collect()))
}

proptest! {
    /// Every document of apps whose requests the resolver accepts derives, on a Mac and on Linux alike, one instance per category and member its requests land on,
    /// holding one share per unnamed request and one per named request however many apps pass it.
    #[test]
    fn every_document_derives_one_instance_per_category_and_member_holding_each_share_once(
        apps in list(
            btree_map(select(KEYS.to_vec()), need(), 0..=4)
                // An app passing one named request under two of its keys is a case no line decides.
                .prop_filter("an app passes each named request once", |needs| {
                    let names = needs.values().filter_map(|need| if let Need::Shared(name) = need { Some(*name) } else { None }).collect::<Vec<_>>();
                    names.iter().collect::<BTreeSet<_>>().len() == names.len()
                }),
            1..=3,
        ),
    ) {
        let text = document(&APPS.iter().zip(&apps).map(|(name, needs)| {
            app(name, &format!("{{{}}}", needs.iter().map(|(key, need)| format!(r#""{key}":{}"#, written(need))).collect::<Vec<_>>().join(",")))
        }).collect::<Vec<_>>());
        let want = modelled(&apps)?;
        prop_assert_eq!(planned(&text, System::Mac).map(instances)?, Ok(want.clone()), "on a Mac: {}", text);
        prop_assert_eq!(planned(&text, System::Linux).map(instances)?, Ok(want), "on Linux: {}", text);
    }

    /// Every key past 63 characters makes a database name PostgreSQL would cut, and is refused by its owner.
    #[test]
    fn every_database_key_past_sixty_three_characters_is_refused(key in "[a-z]{64,160}") {
        let apps = [app("portfolio", &format!(r#"{{"{key}":{{"postgres":{{}}}}}}"#))];
        prop_assert_eq!(derived(&apps, System::Linux)?, Err(vec![Refusal::Share { owner: private("portfolio", &key)?, limit: 63 }]));
    }

    /// Every key past 47 characters makes a queue name pgmq refuses, and is refused by its owner.
    #[test]
    fn every_private_queue_key_past_forty_seven_characters_is_refused(key in "[a-z]{48,160}") {
        let apps = [app("portfolio", &format!(r#"{{"{key}":"queue"}}"#))];
        prop_assert_eq!(derived(&apps, System::Linux)?, Err(vec![Refusal::Share { owner: private("portfolio", &key)?, limit: 47 }]));
    }

    /// Every shared name of 48 to 63 characters, which a writer may choose, makes a queue name pgmq refuses, and is refused by that name.
    #[test]
    fn every_named_queue_past_forty_seven_characters_is_refused(name in "[a-z]{48,63}") {
        let apps = [app("portfolio", &format!(r#"{{"inbox":{{"queue":{{"name":"{name}"}}}}}}"#))];
        prop_assert_eq!(derived(&apps, System::Linux)?, Err(vec![Refusal::Share { owner: backend(&name)?, limit: 47 }]));
    }
}
