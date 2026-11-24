//! The catalog's first members as data, and the resolver over the `needs` of each app: one derived instance per category and member in
//! `local`, each holding one share per request, or every refusal a request forces.
//!
//! Golden documents of this slice sit under `tests/ahead/catalog/fixtures`, since they have no definition and every folder of
//! `tests/fixtures` holds one.

use core::error::Error;
use std::collections::{BTreeMap, BTreeSet};

use proptest::collection::{btree_map, vec as list};
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::{select, subsequence};
use rstest::rstest;
use zirbana_catalog::{Category, Member, image, interface};
use zirbana_document::{DocumentError, Reference, decoded};
use zirbana_resolver::{Resources, Share, System, resolved};
use zirbana_types::{By, Field, Id, Key, Name, Owner, Refusal, Subject};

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

/// What planning a document's text gives on a system: the resources it resolves to, or every refusal of its rules across fields or of its resolving,
/// in one order.
fn planned(text: &str, system: System) -> Result<Result<Resources, Vec<Refusal>>, DocumentError> {
    match decoded(text.replace("<version>", ENGINE).as_bytes()) {
        Ok(document) => Ok(resolved(&document, system).map_err(ordered)),
        Err(DocumentError::Rules(refusals)) => Ok(Err(ordered(refusals))),
        Err(shape @ DocumentError::Shape(_)) => Err(shape),
    }
}

/// What a test returns: nothing, or the first fault of its own arrangement.
type Outcome = Result<(), Box<dyn Error>>;

/// One derived instance as these tests read it: its category, member, and shares.
type Seen = (Category, Member, Vec<Share>);

/// Instances of an outcome in one order, each with its shares in one order, since no line orders instances or shares.
fn instances(outcome: Result<Resources, Vec<Refusal>>) -> Result<Vec<Seen>, Vec<Refusal>> {
    outcome.map(|resources| sorted(resources.instances.into_iter().map(|instance| (instance.category, instance.member, instance.shares)).collect()))
}

/// Instances in one order, each with its shares in one order.
fn sorted(seen: Vec<Seen>) -> Vec<Seen> {
    let mut seen = seen
        .into_iter()
        .map(|(category, member, mut shares)| {
            shares.sort();
            (category, member, shares)
        })
        .collect::<Vec<_>>();
    seen.sort();
    seen
}

/// What the resolver derives in `local` for a document of these apps, on a system.
fn derived(apps: &[String], system: System) -> Result<Result<Vec<Seen>, Vec<Refusal>>, DocumentError> {
    let derived = planned(&document(apps), system)?;
    Ok(instances(derived))
}

/// An instance in `local` of this category and member, holding these shares.
fn machine(category: Category, member: Member, shares: impl IntoIterator<Item = Share>) -> Seen {
    let mut shares = shares.into_iter().collect::<Vec<_>>();
    shares.sort();
    (category, member, shares)
}

/// The instance of PostgreSQL in `local`, holding these shares: every database and queue sits on it (DESIGN [109]).
fn postgres(shares: impl IntoIterator<Item = Share>) -> Seen { machine(Category::RelationalDatabase, Member::Postgres, shares) }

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

/// `needs` of a named queue `uploads` under the key `inbox`.
const INBOX: &str = r#"{"inbox":{"queue":{"name":"uploads"}}}"#;

// --- [CATALOG]

/// Every property some category gives, with the word a setting key appends to `main` to yield that property's variable: `mainPoolUrl`
/// yields `ZIRBANA_MAIN_POOL_URL`.
const PROPERTIES: [(&str, &str); 15] = [
    ("HOST", "Host"),
    ("PORT", "Port"),
    ("USER", "User"),
    ("PASSWORD", "Password"),
    ("DATABASE", "Database"),
    ("URL", "Url"),
    ("POOL_URL", "PoolUrl"),
    ("STORE", "Store"),
    ("NAME", "Name"),
    ("ENDPOINT", "Endpoint"),
    ("REGION", "Region"),
    ("BUCKET", "Bucket"),
    ("ACCESS_KEY_ID", "AccessKeyId"),
    ("SECRET_ACCESS_KEY", "SecretAccessKey"),
    ("PREFIX", "Prefix"),
];

/// DESIGN 05 and decision [333]: each category has one fixed property vocabulary, so a request under `main` yields `ZIRBANA_MAIN_<PROPERTY>`
/// for each property of its category's and for no other, and a setting beside it that yields one of those variables is refused by both keys.
#[rstest]
#[case::relational_database(r#"{"postgres":{}}"#, &["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "URL", "POOL_URL"])]
#[case::object_storage(r#""bucket""#, &["ENDPOINT", "REGION", "BUCKET", "ACCESS_KEY_ID", "SECRET_ACCESS_KEY"])]
#[case::cache(r#""cache""#, &["HOST", "PORT", "USER", "PASSWORD", "PREFIX", "URL"])]
#[case::private_queue(r#""queue""#, &["STORE", "URL", "NAME"])]
#[case::shared_queue(r#"{"queue":{"name":"uploads"}}"#, &["STORE", "URL", "NAME"])]
#[case::stream(r#""stream""#, &["STORE", "URL", "NAME"])]
fn request_yields_the_variable_of_each_property_of_its_category_and_of_no_other(#[case] request: &str, #[case] vocabulary: &[&str]) -> Outcome {
    let settings = PROPERTIES.iter().map(|(_, word)| format!(r#""main{word}":{{"setting":"<value>"}}"#)).collect::<Vec<_>>().join(",");
    let fields = format!(r#""needs":{{"main":{request}}},"settings":{{{settings}}}"#);
    let text = document(&[format!(r#"{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},{fields}}}"#)]);
    let want = PROPERTIES.iter().filter(|(property, _)| vocabulary.contains(property)).map(|(property, word)| -> Result<Refusal, Refusal> {
        Ok(Refusal::Repeated {
            subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: format!("ZIRBANA_MAIN_{property}") },
            by: [Subject::Owner(private("portfolio", "main")?), Subject::Owner(private("portfolio", &format!("main{word}"))?)].into(),
        })
    });
    assert_eq!(planned(&text, System::Linux)?.map(|_| ()), Err(ordered(want.collect::<Result<Vec<_>, _>>()?)), "request: {request}");
    Ok(())
}

/// SHAPE 03.3 and DESIGN [120]: an unnamed request is identified by `<app>.<key>`, and a named request by its shared name alone.
#[rstest]
#[case::unnamed(|| private("portfolio", "db"), "portfolio.db")]
#[case::named(|| backend("uploads"), "uploads")]
fn request_is_identified_by_its_owner(#[case] owner: fn() -> Result<Owner, Refusal>, #[case] written: &str) -> Result<(), Refusal> {
    assert_eq!(owner()?.to_string(), written, "owner of {written}");
    Ok(())
}

// --- [GOLDEN]

#[rstest]
fn bare_document_derives_one_postgres_instance_holding_its_database(#[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let want = vec![postgres([database("portfolio", "db", &[])?])];
    let derived = planned(include_str!("../ahead/catalog/fixtures/needs-bare/document.json"), system)?;
    assert_eq!(instances(derived), Ok(want), "the bare golden document on {system:?}");
    Ok(())
}

#[rstest]
fn full_document_derives_one_instance_per_category_and_member_holding_every_share(#[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let planned = planned(include_str!("../ahead/catalog/fixtures/needs-full/document.json"), system)?;
    let resources = planned.map_err(|refusals| format!("refused: {refusals:?}"))?;
    let containers = resources.containers.iter().map(|container| container.id.name.as_ref().to_owned()).collect::<Vec<_>>();
    let held = (containers, resources.daemons.len());
    assert_eq!(held, (vec!["search".to_owned()], 0), "`local` keeps its container beside derived instances on {system:?}");
    let buckets = [Share::Bucket { owner: private("portfolio", "files")? }, Share::Bucket { owner: private("resize", "thumbs")? }];
    let prefixes = [Share::Prefix { owner: private("portfolio", "cache")? }, Share::Prefix { owner: private("resize", "cache")? }];
    let want = sorted(vec![
        machine(
            Category::RelationalDatabase,
            Member::Postgres,
            [
                database("portfolio", "db", &["vector"])?,
                database("resize", "db", &["pg_partman", "postgis"])?,
                Share::Queue { owner: private("portfolio", "jobs")? },
                Share::Queue { owner: backend("uploads")? },
            ],
        ),
        machine(Category::ObjectStorage, Member::Seaweedfs, buckets),
        machine(Category::Cache, Member::Valkey, prefixes),
        machine(Category::Stream, Member::Valkey, [Share::Stream { owner: private("portfolio", "events")? }]),
    ]);
    assert_eq!(instances(Ok(resources)), Ok(want), "the full golden document on {system:?}");
    Ok(())
}

/// DESIGN 06.2[04]: each member runs the image its own pin file names by digest, the one line an updater bumps.
#[rstest]
#[case::postgres(Member::Postgres, include_str!("../../crates/catalog/src/postgres.pin"))]
#[case::valkey(Member::Valkey, include_str!("../../crates/catalog/src/valkey.pin"))]
#[case::seaweedfs(Member::Seaweedfs, include_str!("../../crates/catalog/src/seaweedfs.pin"))]
fn member_runs_the_image_its_pin_file_names_by_digest(#[case] member: Member, #[case] file: &str) -> Result<(), Refusal> {
    let pin = file.strip_suffix('\n').unwrap_or(file);
    assert_eq!(image(member), pin, "{member:?}");
    Reference::try_new(pin)?;
    Ok(())
}

/// DESIGN 05 and decision [333]: each category gives exactly its vocabulary, each property once.
#[rstest]
#[case::relational_database(Category::RelationalDatabase, &["DATABASE", "HOST", "PASSWORD", "POOL_URL", "PORT", "URL", "USER"])]
#[case::object_storage(Category::ObjectStorage, &["ACCESS_KEY_ID", "BUCKET", "ENDPOINT", "REGION", "SECRET_ACCESS_KEY"])]
#[case::cache(Category::Cache, &["HOST", "PASSWORD", "PORT", "PREFIX", "URL", "USER"])]
#[case::queue(Category::Queue, &["NAME", "STORE", "URL"])]
#[case::stream(Category::Stream, &["NAME", "STORE", "URL"])]
fn category_gives_exactly_its_vocabulary(#[case] category: Category, #[case] vocabulary: &[&str]) {
    let mut properties = interface(category).properties.to_vec();
    properties.sort_unstable();
    assert_eq!(properties, vocabulary, "{category:?}");
}

// --- [EMPTY]

/// DESIGN 05: categories left out of every app and every environment create nothing.
#[rstest]
#[case::no_apps(r#"{"schema":"<version>","backend":"studio"}"#)]
#[case::apps_of_no_app(r#"{"schema":"<version>","backend":"studio","apps":[]}"#)]
#[case::app_without_needs(&document(&[r#"{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}}}"#.to_owned()]))]
#[case::needs_of_no_key(&document(&[app("portfolio", "{}")]))]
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

/// DESIGN 06.1: each request takes its category's default member, and DESIGN [109] places a queue's share on PostgreSQL, whose category is the
/// relational database.
#[rstest]
#[case::database(r#"{"db":{"postgres":{}}}"#, Category::RelationalDatabase, Member::Postgres, || database("portfolio", "db", &[]))]
#[case::bucket(r#"{"files":"bucket"}"#, Category::ObjectStorage, Member::Seaweedfs, || Ok(Share::Bucket { owner: private("portfolio", "files")? }))]
#[case::cache(r#"{"cache":"cache"}"#, Category::Cache, Member::Valkey, || Ok(Share::Prefix { owner: private("portfolio", "cache")? }))]
#[case::stream(r#"{"events":"stream"}"#, Category::Stream, Member::Valkey, || Ok(Share::Stream { owner: private("portfolio", "events")? }))]
#[case::private_queue(
    r#"{"jobs":"queue"}"#,
    Category::RelationalDatabase,
    Member::Postgres,
    || Ok(Share::Queue { owner: private("portfolio", "jobs")? })
)]
#[case::shared_queue(
    r#"{"inbox":{"queue":{"name":"uploads"}}}"#,
    Category::RelationalDatabase,
    Member::Postgres,
    || Ok(Share::Queue { owner: backend("uploads")? })
)]
fn request_alone_derives_one_instance_of_its_member_holding_its_share(
    #[case] needs: &str,
    #[case] category: Category,
    #[case] member: Member,
    #[case] share: fn() -> Result<Share, Refusal>,
    #[values(System::Mac, System::Linux)] system: System,
) -> Outcome {
    assert_eq!(derived(&[app("portfolio", needs)], system)?, Ok(vec![machine(category, member, [share()?])]), "needs: {needs} on {system:?}");
    Ok(())
}

/// DESIGN [109]: a derived instance is one per category and member, so a request of one category from a second app takes a second share of the first
/// app's instance.
#[rstest]
#[case::database(
    r#"{"postgres":{}}"#,
    Category::RelationalDatabase,
    Member::Postgres,
    |owner| Share::Database { owner, extensions: BTreeSet::new() }
)]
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
) -> Outcome {
    let apps = [app("portfolio", &format!(r#"{{"main":{request}}}"#)), app("resize", &format!(r#"{{"main":{request}}}"#))];
    let want = vec![machine(category, member, [share(private("portfolio", "main")?), share(private("resize", "main")?)])];
    assert_eq!(derived(&apps, system)?, Ok(want), "request: {request} under `main` of two apps on {system:?}");
    Ok(())
}

#[rstest]
fn two_keys_of_one_category_in_one_app_take_two_shares_of_one_instance(#[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let apps = [app("portfolio", r#"{"db":{"postgres":{}},"analytics":{"postgres":{}}}"#)];
    let want = vec![postgres([database("portfolio", "db", &[])?, database("portfolio", "analytics", &[])?])];
    assert_eq!(derived(&apps, system)?, Ok(want), "two databases of one app on {system:?}");
    Ok(())
}

/// DESIGN [109]: a queue has no server of its own, and its share sits on the environment's PostgreSQL instance beside each database.
#[rstest]
#[case::of_one_app(&[app("portfolio", r#"{"db":{"postgres":{}},"jobs":"queue"}"#)], "portfolio")]
#[case::of_two_apps(&[app("portfolio", r#"{"db":{"postgres":{}}}"#), app("resize", r#"{"jobs":"queue"}"#)], "resize")]
fn database_and_queue_are_two_shares_of_one_postgres_instance(#[case] apps: &[String], #[case] queued: &str, #[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let want = vec![postgres([database("portfolio", "db", &[])?, Share::Queue { owner: private(queued, "jobs")? }])];
    assert_eq!(derived(apps, system)?, Ok(want), "apps: {apps:?} on {system:?}");
    Ok(())
}

/// DESIGN 06.5: a stream never shares a cache instance, and DESIGN [109] makes them two instances of Valkey.
#[rstest]
#[case::of_one_app(&[app("portfolio", r#"{"cache":"cache","events":"stream"}"#)], "portfolio")]
#[case::of_two_apps(&[app("portfolio", r#"{"cache":"cache"}"#), app("resize", r#"{"events":"stream"}"#)], "resize")]
fn cache_and_stream_are_two_valkey_instances(#[case] apps: &[String], #[case] streaming: &str, #[values(System::Mac, System::Linux)] system: System) -> Outcome {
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
fn named_queue_passed_by_two_apps_is_one_share(#[case] first: &str, #[case] second: &str, #[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let named = |key: &str| format!(r#"{{"{key}":{{"queue":{{"name":"uploads"}}}}}}"#);
    let apps = [app("portfolio", &named(first)), app("resize", &named(second))];
    let want = vec![postgres([Share::Queue { owner: backend("uploads")? }])];
    assert_eq!(derived(&apps, system)?, Ok(want), "apps: {apps:?} on {system:?}");
    Ok(())
}

/// SHAPE 03.3: an unnamed request is private to its app under `<app>.<key>`, apart from a named request of the same word.
#[rstest]
fn private_queue_and_named_queue_of_one_word_are_two_shares(#[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let apps = [app("portfolio", r#"{"uploads":"queue"}"#), app("resize", r#"{"jobs":{"queue":{"name":"uploads"}}}"#)];
    let want = vec![postgres([Share::Queue { owner: private("portfolio", "uploads")? }, Share::Queue { owner: backend("uploads")? }])];
    assert_eq!(derived(&apps, system)?, Ok(want), "apps: {apps:?} on {system:?}");
    Ok(())
}

/// DESIGN 06.6: a shared instance installs the union of its apps' lists, and each database creates its own.
#[rstest]
fn each_database_keeps_its_own_extensions_on_one_instance(#[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let (portfolio, resize) = (r#"{"db":{"postgres":{"extensions":["vector"]}}}"#, r#"{"db":{"postgres":{"extensions":["postgis","vector"]}}}"#);
    let apps = [app("portfolio", portfolio), app("resize", resize)];
    let want = vec![postgres([database("portfolio", "db", &["vector"])?, database("resize", "db", &["postgis", "vector"])?])];
    assert_eq!(derived(&apps, system)?, Ok(want), "apps: {apps:?} on {system:?}");
    Ok(())
}

/// DESIGN 06.6: the member's image holds the extensions `vector`, `postgis`, and `pg_partman`.
#[rstest]
fn extension_confirmed_for_postgres_nineteen_is_kept_by_its_database(#[values("vector", "postgis", "pg_partman")] extension: &str, #[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let apps = [app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":["{extension}"]}}}}}}"#))];
    assert_eq!(derived(&apps, system)?, Ok(vec![postgres([database("portfolio", "db", &[extension])?])]), "{extension} on {system:?}");
    Ok(())
}

/// DESIGN [111], [273], and [327]: pgmq accepts a queue name of 47 characters, a database's owner text runs to 57 so that its migrator's role fits
/// in 63 bytes, and a bucket's owner text and a named queue's request, whose role takes its owner text, run to 63, so a name at its member's limit
/// is kept, an app's name and its `.` counted.
#[rstest]
#[case::named_queue_at_the_limit(
    "portfolio",
    &format!(r#"{{"inbox":{{"queue":{{"name":"{}"}}}}}}"#, "u".repeat(47)),
    || Ok(postgres([Share::Queue { owner: backend(&"u".repeat(47))? }]))
)]
#[case::private_queue_at_the_limit(
    "portfolio",
    &format!(r#"{{"{}":"queue"}}"#, "q".repeat(37)),
    || Ok(postgres([Share::Queue { owner: private("portfolio", &"q".repeat(37))? }]))
)]
#[case::database_at_the_limit(
    "portfolio",
    &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(47)),
    || Ok(postgres([database("portfolio", &"d".repeat(47), &[])?]))
)]
#[case::bucket_at_the_limit(
    "portfolio",
    &format!(r#"{{"{}":"bucket"}}"#, "f".repeat(53)),
    || Ok(machine(Category::ObjectStorage, Member::Seaweedfs, [Share::Bucket { owner: private("portfolio", &"f".repeat(53))? }]))
)]
#[case::named_queue_request_at_the_limit(&"p".repeat(57), INBOX, || Ok(postgres([Share::Queue { owner: backend("uploads")? }])))]
fn share_whose_name_reaches_its_members_limit_is_kept(#[case] name: &str, #[case] needs: &str, #[case] seen: fn() -> Result<Seen, Refusal>) -> Outcome {
    assert_eq!(derived(&[app(name, needs)], System::Linux)?, Ok(vec![seen()?]), "app `{name}`, needs: {needs}");
    Ok(())
}

// --- [REFUSED]

/// DESIGN 06.6 and [364]: `timescaledb` and `pg_search` do not install on 19, and `pg_cron` enters no image, so each is refused at planning by name.
#[rstest]
#[case::timescaledb(r#"["timescaledb"]"#, &["timescaledb"])]
#[case::pg_search(r#"["pg_search"]"#, &["pg_search"])]
#[case::pg_cron(r#"["pg_cron"]"#, &["pg_cron"])]
#[case::beside_one_the_image_holds(r#"["vector","timescaledb"]"#, &["timescaledb"])]
#[case::each_of_three(r#"["pg_search","timescaledb","pg_cron"]"#, &["pg_cron", "pg_search", "timescaledb"])]
fn extension_postgres_nineteen_cannot_install_is_refused_by_name(#[case] extensions: &str, #[case] refused: &[&str], #[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let apps = [app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":{extensions}}}}}}}"#))];
    let owner = private("portfolio", "db")?;
    let want = refused.iter().map(|extension| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field: Field::Extension((*extension).to_owned()), by: By::Postgres });
    assert_eq!(derived(&apps, system)?, Err(ordered(want)), "extensions: {extensions} on {system:?}");
    Ok(())
}

/// DESIGN [111], [273], and [327]: a database's owner text holds 57 characters at most, pgmq refuses a queue name over 47, a bucket's owner text and
/// a named queue's request hold 63 at most, and a name past its member's limit is refused by name. Each `one_past` row is one character past, an
/// app's name and its `.` counted.
#[rstest]
#[case::database_one_past_the_limit(
    "portfolio",
    &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(48)),
    || private("portfolio", &"d".repeat(48)),
    57
)]
#[case::database_of_an_app_of_the_longest_name(&longest(), r#"{"db":{"postgres":{}}}"#, || private(&longest(), "db"), 57)]
#[case::bucket_one_past_the_limit("portfolio", &format!(r#"{{"{}":"bucket"}}"#, "f".repeat(54)), || private("portfolio", &"f".repeat(54)), 63)]
#[case::bucket_of_an_app_of_the_longest_name(&longest(), r#"{"files":"bucket"}"#, || private(&longest(), "files"), 63)]
#[case::private_queue_one_past_the_limit("portfolio", &format!(r#"{{"{}":"queue"}}"#, "q".repeat(38)), || private("portfolio", &"q".repeat(38)), 47)]
#[case::private_queue_of_an_app_of_the_longest_name(&longest(), r#"{"jobs":"queue"}"#, || private(&longest(), "jobs"), 47)]
#[case::named_queue_one_past_the_limit(
    "portfolio",
    &format!(r#"{{"inbox":{{"queue":{{"name":"{}"}}}}}}"#, "u".repeat(48)),
    || backend(&"u".repeat(48)),
    47
)]
#[case::named_queue_request_one_past_the_limit(&"p".repeat(58), INBOX, || private(&"p".repeat(58), "inbox"), 63)]
#[case::named_queue_request_of_an_app_of_the_longest_name(&longest(), INBOX, || private(&longest(), "inbox"), 63)]
fn share_whose_name_runs_past_its_members_limit_is_refused_by_its_owner(
    #[case] name: &str,
    #[case] needs: &str,
    #[case] owner: fn() -> Result<Owner, Refusal>,
    #[case] limit: usize,
    #[values(System::Mac, System::Linux)] system: System,
) -> Outcome {
    let want = vec![Refusal::Unhonored { subject: Subject::Owner(owner()?), field: Field::Name, by: By::Limit(limit) }];
    assert_eq!(derived(&[app(name, needs)], system)?, Err(want), "app `{name}`, needs: {needs} on {system:?}");
    Ok(())
}

#[test]
fn named_queue_past_the_limit_is_refused_once_however_many_apps_pass_it() -> Outcome {
    let name = "u".repeat(48);
    let needs = format!(r#"{{"inbox":{{"queue":{{"name":"{name}"}}}}}}"#);
    let apps = [app("portfolio", &needs), app("resize", &needs), app("ingest", &needs)];
    assert_eq!(derived(&apps, System::Linux)?, Err(vec![Refusal::Unhonored { subject: Subject::Owner(backend(&name)?), field: Field::Name, by: By::Limit(47) }]), "one share, one refusal: {apps:?}");
    Ok(())
}

#[rstest]
fn every_refusal_of_every_request_is_reported_at_once(#[values(System::Mac, System::Linux)] system: System) -> Outcome {
    let (queue, named, database) = ("q".repeat(48), "u".repeat(48), "d".repeat(64));
    let inbox = format!(r#""inbox":{{"queue":{{"name":"{named}"}}}}"#);
    let portfolio = format!(r#"{{"db":{{"postgres":{{"extensions":["timescaledb","vector"]}}}},"{queue}":"queue",{inbox}}}"#);
    let resize = format!(r#"{{"{database}":{{"postgres":{{"extensions":["pg_search"]}}}},{inbox}}}"#);
    let apps = [app("portfolio", &portfolio), app("resize", &resize)];
    let want = [
        Refusal::Unhonored { subject: Subject::Owner(private("portfolio", "db")?), field: Field::Extension("timescaledb".to_owned()), by: By::Postgres },
        Refusal::Unhonored { subject: Subject::Owner(private("resize", &database)?), field: Field::Extension("pg_search".to_owned()), by: By::Postgres },
        Refusal::Unhonored { subject: Subject::Owner(private("portfolio", &queue)?), field: Field::Name, by: By::Limit(47) },
        Refusal::Unhonored { subject: Subject::Owner(backend(&named)?), field: Field::Name, by: By::Limit(47) },
        Refusal::Unhonored { subject: Subject::Owner(private("resize", &database)?), field: Field::Name, by: By::Limit(57) },
    ];
    assert_eq!(derived(&apps, system)?, Err(ordered(want)), "apps: {apps:?} on {system:?}");
    Ok(())
}

// --- [PROPERTIES]

/// Keys a generated app states, no two of which yield one variable.
const KEYS: &[&str] = &["alpha", "beta", "gamma", "delta"];

/// Apps of a generated document, in order.
const APPS: &[&str] = &["portfolio", "resize", "ingest"];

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

/// Every request, a database with any of the extensions the member's image holds, and a named queue of one of two names.
fn need() -> impl Strategy<Value = Need> {
    prop_oneof![
        subsequence(&["vector", "postgis", "pg_partman"][..], 0..=3).prop_map(Need::Postgres),
        Just(Need::Bucket),
        Just(Need::Cache),
        Just(Need::Stream),
        Just(Need::Queue),
        select(&["uploads", "inbox"][..]).prop_map(Need::Shared),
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
    let landed = APPS.iter().zip(apps).flat_map(|(app, needs)| needs.iter().map(move |(key, need)| placed(need, app, key)));
    let landed = landed.collect::<Result<Vec<_>, _>>()?;
    let by = landed.into_iter().fold(BTreeMap::<(Category, Member), BTreeSet<Share>>::new(), |mut by, (at, share)| {
        by.entry(at).or_default().insert(share);
        by
    });
    Ok(sorted(by.into_iter().map(|((category, member), shares)| machine(category, member, shares)).collect()))
}

proptest! {
    /// Every document of apps whose requests the resolver accepts derives, on a Mac and on Linux alike, one instance per category and member its
    /// requests land on, holding one share per unnamed request and one per named request however many apps pass it.
    #[test]
    fn every_document_derives_one_instance_per_category_and_member_holding_each_share_once(
        apps in list(
            btree_map(select(KEYS), need(), 0..=4)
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

    /// Every request of an app of any name under a key of any length is kept while its owner's text is within its limit, and refused by its owner
    /// one character past.
    #[test]
    fn every_request_is_kept_within_the_limit_of_its_owners_text_and_refused_past_it(
        need in need(),
        name in "[a-z]{1,63}",
        key in "[a-z]{1,80}",
    ) {
        // DESIGN [111], [273], [327]: a cache's prefix and a stream take no limit, and a named queue's request is limited by the role its owner
        // text names.
        let limit = match &need {
            Need::Postgres(_) => Some(57),
            Need::Bucket | Need::Shared(_) => Some(63),
            Need::Queue => Some(47),
            Need::Cache | Need::Stream => None,
        };
        let want = match limit {
            Some(limit) if name.len() + 1 + key.len() > limit => {
                Err(vec![Refusal::Unhonored { subject: Subject::Owner(private(&name, &key)?), field: Field::Name, by: By::Limit(limit) }])
            }
            Some(_) | None => {
                let ((category, member), share) = placed(&need, &name, &key)?;
                Ok(vec![machine(category, member, [share])])
            }
        };
        prop_assert_eq!(derived(&[app(&name, &format!(r#"{{"{key}":{}}}"#, written(&need)))], System::Linux)?, want, "app `{}`, key `{}`", name, key);
    }

    /// Every shared name a writer may choose is kept to 47 characters, a queue name pgmq accepts, and refused by that name past it.
    #[test]
    fn every_named_queue_is_kept_to_forty_seven_characters_and_refused_past_them(name in "[a-z]{1,63}") {
        let apps = [app("portfolio", &format!(r#"{{"inbox":{{"queue":{{"name":"{name}"}}}}}}"#))];
        let refused = vec![Refusal::Unhonored { subject: Subject::Owner(backend(&name)?), field: Field::Name, by: By::Limit(47) }];
        let want = if name.len() > 47 { Err(refused) } else { Ok(vec![postgres([Share::Queue { owner: backend(&name)? }])]) };
        prop_assert_eq!(derived(&apps, System::Linux)?, want, "shared name `{}`", name);
    }
}
