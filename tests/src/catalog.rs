//! The catalog's first members as data, and the resolver over the `needs` of each app: one derived instance per category and member in
//! `local`, each holding one share per request, or every refusal a request forces.

use core::error::Error;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::{NEVec, nebts, nev};
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::{select, subsequence};
use rstest::rstest;
use zirbana_catalog::{Built, Category, Digests, Member, Pin, Structure, major, pin, ports};
use zirbana_document::Reference;
use zirbana_resolver::{Instance, Resources, Share, ShareKind, resolved};
use zirbana_types::{By, Field, Folder, Id, Key, Name, Os, Owner, Refusal, Subject};

use crate::document::{assert_refusals, checked};

/// A document of backend `studio` whose `apps` holds these apps, with `<version>` where the schema stands.
fn document(apps: &[String]) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(",")) }

/// One app of this name on a bare node source, stating these `needs`.
fn app(name: &str, needs: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}},"needs":{needs}}}"#) }

/// What planning a document's text gives on a system: the resources it resolves to, or every refusal of its rules across fields or of its resolving.
fn planned(text: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| resolved(&document, system)))
}

/// What planning a document's text gives on a system, its instances in one order, since no line orders instances or shares.
fn derived(text: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    planned(text, system).map(|planned| planned.map(|Resources { containers, daemons, instances }| Resources { containers, daemons, instances: sorted(instances) }))
}

/// What a document of apps alone resolves to: these instances, and no container or daemon.
const fn alone(instances: Vec<Instance>) -> Resources { Resources { containers: Vec::new(), daemons: Vec::new(), instances } }

/// Instances in one order, by category and member, each with its shares in one order.
fn sorted(instances: Vec<Instance>) -> Vec<Instance> {
    let mut instances = instances.into_iter().map(|Instance { category, shares, placed }| machine(category, placed, shares)).collect::<Vec<_>>();
    instances.sort_by_key(|instance| (instance.category, instance.placed));
    instances
}

/// An instance in `local` of this category and member, holding these shares.
fn machine(category: Category, member: Member, shares: impl IntoIterator<Item = Share>) -> Instance {
    let mut shares = shares.into_iter().collect::<Vec<_>>();
    shares.sort();
    Instance { category, shares, placed: member }
}

/// The instance of PostgreSQL in `local`, holding these shares: every database and queue sits on it (decision 109).
fn postgres(shares: impl IntoIterator<Item = Share>) -> Instance { machine(Category::RelationalDatabase, Member::Postgres, shares) }

/// Identity of an unnamed request: its app and its key (SHAPE 03.3).
fn private(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? }) }

/// Identity of a named request, which belongs to the backend (SHAPE 03.3).
fn backend(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }

/// A database share of an unnamed request, creating these extensions.
fn database(app: &str, key: &str, extensions: &[&str]) -> Result<Share, Refusal> {
    Ok(Share { owner: private(app, key)?, kind: ShareKind::Database { extensions: extensions.iter().map(|extension| (*extension).to_owned()).collect(), structure: None } })
}

/// The database share `portfolio.db` of the goldens, creating `vector`, its `structure` of `./sql` allowing `<hazard>` read from its app's
/// folder `./apps/portfolio` (decision 337).
fn portfolio_db() -> Result<Share, Refusal> {
    let structure = Structure { folder: Folder::try_from(PathBuf::from("./apps/portfolio/./sql"))?, allow: vec!["<hazard>".to_owned()] };
    Ok(Share { owner: private("portfolio", "db")?, kind: ShareKind::Database { extensions: BTreeSet::from(["vector".to_owned()]), structure: Some(structure) } })
}

/// `needs` of a named queue `uploads` received under the key `inbox`.
const INBOX: &str = r#"{"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#;

// --- [CATALOG]

/// DESIGN 05 and decisions 333, 564, and 628: each category has one fixed property vocabulary, `TLS` in every one and `READ_URL` in a
/// database's, so a request under `main` yields `ZIRBANA_MAIN_<PROPERTY>` for each property of its category's and for no other, and a setting
/// beside it that yields one of those variables is refused by both keys.
#[rstest]
#[case::relational_database(r#"{"postgres":{}}"#, &["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "URL", "POOL_URL", "READ_URL", "TLS"])]
#[case::key_value(r#""kv""#, &["HOST", "PORT", "USER", "PASSWORD", "PREFIX", "URL", "TLS"])]
#[case::object_storage(r#"{"bucket":{}}"#, &["ENDPOINT", "REGION", "BUCKET", "ACCESS_KEY_ID", "SECRET_ACCESS_KEY", "TLS"])]
#[case::cache(r#""cache""#, &["HOST", "PORT", "USER", "PASSWORD", "PREFIX", "URL", "TLS"])]
#[case::private_queue(r#""queue""#, &["STORE", "URL", "NAME", "TLS"])]
#[case::received_queue(r#"{"receive":{"queue":{"queue":{"name":"uploads"}}}}"#, &["STORE", "URL", "NAME", "TLS"])]
#[case::stream(r#"{"stream":{}}"#, &["STORE", "URL", "NAME", "RETENTION", "TLS"])]
fn request_yields_the_variable_of_each_property_of_its_category_and_of_no_other(#[case] request: &str, #[case] vocabulary: &[&str]) -> Result<(), Refusal> {
    /// Every property some category gives, with the word a setting key appends to `main` to yield that property's variable: `mainPoolUrl`
    /// yields `ZIRBANA_MAIN_POOL_URL`.
    const PROPERTIES: [(&str, &str); 18] = [
        ("HOST", "Host"),
        ("PORT", "Port"),
        ("USER", "User"),
        ("PASSWORD", "Password"),
        ("DATABASE", "Database"),
        ("URL", "Url"),
        ("POOL_URL", "PoolUrl"),
        ("READ_URL", "ReadUrl"),
        ("TLS", "Tls"),
        ("STORE", "Store"),
        ("NAME", "Name"),
        ("ENDPOINT", "Endpoint"),
        ("REGION", "Region"),
        ("BUCKET", "Bucket"),
        ("ACCESS_KEY_ID", "AccessKeyId"),
        ("SECRET_ACCESS_KEY", "SecretAccessKey"),
        ("PREFIX", "Prefix"),
        ("RETENTION", "Retention"),
    ];
    let settings = PROPERTIES.iter().map(|(_, word)| format!(r#""main{word}":{{"setting":"<value>"}}"#)).collect::<Vec<_>>().join(",");
    let fields = format!(r#""needs":{{"main":{request}}},"settings":{{{settings}}}"#);
    let text = document(&[format!(r#"{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},{fields}}}"#)]);
    let want = PROPERTIES.iter().filter(|(property, _)| vocabulary.contains(property)).map(|(property, word)| -> Result<Refusal, Refusal> {
        Ok(Refusal::Duplicate {
            subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: format!("ZIRBANA_MAIN_{property}") },
            by: nebts![Subject::Owner(private("portfolio", "main")?), Subject::Owner(private("portfolio", &format!("main{word}"))?)],
        })
    });
    assert_refusals(&text, checked, &want.collect::<Result<Vec<_>, _>>()?, request);
    Ok(())
}

/// SHAPE 03.3 and decision 120: an unnamed request is identified by `<app>.<key>`, and a named request by its shared name alone.
#[rstest]
#[case::unnamed(|| private("portfolio", "db"), "portfolio.db")]
#[case::named(|| backend("uploads"), "uploads")]
fn request_is_identified_by_its_owner(#[case] owner: fn() -> Result<Owner, Refusal>, #[case] written: &str) -> Result<(), Refusal> {
    assert_eq!(owner()?.to_string(), written, "owner of {written}");
    Ok(())
}

/// DESIGN 06.2, 06.3, 06.4, and 06.7: each member runs its project's image by digest, and holds the major of the release its tag names: Valkey
/// 9.2.0, SeaweedFS 4.55, `RustFS` 1.0.6, Traefik v3.8.0, and Zitadel v4.20.6, the last two tags opening with `v`
/// (`research/resolver.md` 02.7); decision 524: from the GitHub Container Registry where its project publishes there.
#[rstest]
#[case::valkey(Member::Valkey, "ghcr.io/valkey-io/valkey", 9)]
#[case::seaweedfs(Member::Seaweedfs, "ghcr.io/chrislusf/seaweedfs", 4)]
#[case::rustfs(Member::Rustfs, "ghcr.io/rustfs/rustfs", 1)]
#[case::traefik(Member::Traefik, "ghcr.io/traefik/traefik", 3)]
#[case::zitadel(Member::Zitadel, "ghcr.io/zitadel/zitadel", 4)]
fn member_runs_its_projects_image_by_digest_at_the_major_its_tag_names(#[case] member: Member, #[case] repository: &str, #[case] want: u16) -> Result<(), Box<dyn Error>> {
    let Pin::Published(reference) = pin(member)? else { return Err(format!("{repository}: a pin of an image this repository builds").into()) };
    Reference::try_new(reference)?;
    assert_eq!((reference.split_once(':').map(|(name, _)| name), major(member)?.get()), (Some(repository), want), "{repository}: {reference}");
    Ok(())
}

/// Decisions 201, 482, and 509: PostgreSQL runs this repository's image, published to the GitHub Container Registry and then Docker Hub under
/// the owner's namespace at the tag of its major, 19, built on `postgres:19` from ECR Public, the first registry of decision 524 that publishes
/// it, by digest under one epoch for both architectures, each by its
/// manifest's digest and its config's (decision 443 and `research/behind/decisions-to-write.md` section 12).
#[test]
fn postgresql_runs_this_repositorys_image_for_both_architectures_by_each_digest() -> Result<(), Box<dyn Error>> {
    let Pin::Built(Built { repositories, base, epoch: _, platforms, dockerfile }) = pin(Member::Postgres)? else { return Err("PostgreSQL's pin names its project's image".into()) };
    let digested = |digest: &str| digest.strip_prefix("sha256:").is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
    let shapes = platforms.iter().map(|(platform, Digests { manifest, config })| (*platform, digested(manifest), digested(config), manifest != config)).collect::<Vec<_>>();
    assert_eq!(repositories, nev!["ghcr.io/bsamiee/zirbana-postgres:19", "docker.io/bsamiee/zirbana-postgres:19"], "decisions 482 and 509: GHCR, then Docker Hub");
    assert_eq!(major(Member::Postgres)?.get(), 19, "DESIGN 06.7: the major its tag names");
    assert_eq!(shapes, [("linux/amd64", true, true, true), ("linux/arm64", true, true, true)], "decision 201: both architectures, each by two digests that differ");
    let library = "public.ecr.aws/docker/library/postgres:19@";
    assert!(base.starts_with(library) && digested(base.trim_start_matches(library)), "decisions 443 and 524: built on the `19` tag by digest from ECR Public: {base}");
    assert!(dockerfile.contains("FROM ${BASE}"), "decision 443: the catalog's Dockerfile, built on the pin's base");
    Ok(())
}

/// Decision 528: an instance publishes the ports its member's servers listen on, PostgreSQL 5432 with `PgBouncer`'s 6432 (decisions 259 and 269),
/// Valkey 6379 (decision 262), SeaweedFS's S3 8333 (decision 265), and a reverse proxy its entrypoints 80 and 443 (DESIGN 06.3).
#[rstest]
#[case::postgres(Member::Postgres, &[5432, 6432])]
#[case::valkey(Member::Valkey, &[6379])]
#[case::seaweedfs(Member::Seaweedfs, &[8333])]
#[case::traefik(Member::Traefik, &[80, 443])]
// Zitadel v4.20.6 `cmd/defaults.yaml:202`, `Port: 8080`, the identity category's directory (decision 596).
#[case::zitadel(Member::Zitadel, &[8080])]
fn member_publishes_the_ports_its_servers_listen_on(#[case] member: Member, #[case] want: &[u16]) {
    assert_eq!(ports(member).iter().map(|port| port.get()).collect::<Vec<_>>(), want, "{member:?}");
}

// --- [GOLDEN]

#[rstest]
fn bare_document_derives_one_postgres_instance_holding_its_database(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Box<dyn Error>> {
    let want = alone(vec![postgres([database("portfolio", "db", &[])?])]);
    assert_eq!(derived(include_str!("../fixtures/needs-bare/document.json"), system)?, Ok(want), "the bare golden document on {system:?}");
    Ok(())
}

/// DESIGN 06.1, 06.5, 06.6, and decisions 109 and 572: each request lands on its category's default member, one instance per category and member,
/// a queue and a stream on PostgreSQL beside each database, a key two apps state takes two shares, a named queue two apps pass under two keys
/// takes one, and each database keeps its own extensions.
#[rstest]
fn full_document_derives_one_instance_per_category_and_member_holding_every_share(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Box<dyn Error>> {
    let buckets = [Share { owner: private("portfolio", "files")?, kind: ShareKind::Bucket }, Share { owner: private("resize", "thumbs")?, kind: ShareKind::Bucket }];
    let prefixes = [Share { owner: private("portfolio", "cache")?, kind: ShareKind::Prefix }, Share { owner: private("resize", "cache")?, kind: ShareKind::Prefix }];
    let want = sorted(vec![
        machine(
            Category::RelationalDatabase,
            Member::Postgres,
            [
                portfolio_db()?,
                database("resize", "db", &["pg_partman", "postgis"])?,
                Share { owner: private("portfolio", "jobs")?, kind: ShareKind::Queue },
                Share { owner: backend("uploads")?, kind: ShareKind::Queue },
                Share { owner: private("portfolio", "events")?, kind: ShareKind::Stream },
            ],
        ),
        machine(Category::ObjectStorage, Member::Seaweedfs, buckets),
        machine(Category::Cache, Member::Valkey, prefixes),
    ]);
    let planned = derived(include_str!("../fixtures/needs-full/document.json"), system)?;
    let held = planned.map(|resources| (resources.containers.into_iter().map(|container| container.id).collect::<Vec<_>>(), resources.daemons.len(), resources.instances));
    assert_eq!(held, Ok((vec![Id { name: Name::try_new("search")? }], 0, want)), "`local` keeps its container beside derived instances on {system:?}");
    Ok(())
}

/// Decisions 109, 484, and 572 over the portfolio golden: its `sessions: kv()` takes an instance of its own, a Valkey server apart from the cache's,
/// its stream sits on PostgreSQL's beside its database and queues, and one instance holds each other category its requests name.
#[rstest]
fn portfolio_golden_derives_an_instance_of_its_own_for_kept_key_value_data(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Box<dyn Error>> {
    let share = |key: &str, kind: ShareKind| -> Result<Share, Refusal> { Ok(Share { owner: private("portfolio", key)?, kind }) };
    let want = sorted(vec![
        postgres([portfolio_db()?, share("jobs", ShareKind::Queue)?, Share { owner: backend("uploads")?, kind: ShareKind::Queue }, share("events", ShareKind::Stream)?]),
        machine(Category::ObjectStorage, Member::Seaweedfs, [share("files", ShareKind::Bucket)?, share("media", ShareKind::Bucket)?]),
        machine(Category::Cache, Member::Valkey, [share("cache", ShareKind::Prefix)?]),
        machine(Category::KeyValue, Member::Valkey, [share("sessions", ShareKind::Prefix)?]),
    ]);
    assert_eq!(derived(include_str!("../fixtures/portfolio/document.json"), system)?, Ok(alone(want)), "the portfolio golden on {system:?}");
    Ok(())
}

// --- [ACCEPTED]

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
fn document_requesting_no_share_derives_no_instance(#[case] text: &str) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    assert_eq!(derived(text, Os::Linux)?.map(|resources| resources.instances), Ok(Vec::new()), "document: {text}");
    Ok(())
}

/// Decisions 109 and 121: a queue has no server of its own, so one requested where no app requests a database still derives the PostgreSQL
/// instance, with that queue as its one share.
#[rstest]
#[case::private(r#"{"jobs":"queue"}"#, || private("portfolio", "jobs"))]
#[case::named(INBOX, || backend("uploads"))]
fn queue_alone_derives_the_postgres_instance_holding_its_share(#[case] needs: &str, #[case] owner: fn() -> Result<Owner, Refusal>) -> Result<(), Box<dyn Error>> {
    assert_eq!(derived(&document(&[app("portfolio", needs)]), Os::Linux)?, Ok(alone(vec![postgres([Share { owner: owner()?, kind: ShareKind::Queue }])])), "needs: {needs}");
    Ok(())
}

/// Decisions 111, 273, and 327: a database's owner text runs to 57 so that its migrator's role fits in 63 bytes, and a bucket's owner text and a
/// named queue's request, whose role takes its owner text, run to 63, so a name at its member's limit is kept, an app's name and its `.` counted,
/// where a queue's own name is a value of the work schema, which nothing cuts (decision 560).
#[rstest]
#[case::named_queue_of_the_longest_name(
    "portfolio",
    &format!(r#"{{"inbox":{{"receive":{{"queue":{{"queue":{{"name":"{}"}}}}}}}}}}"#, "u".repeat(63)),
    || Ok(postgres([Share { owner: backend(&"u".repeat(63))?, kind: ShareKind::Queue }]))
)]
#[case::private_queue_past_pgmqs_47(
    "portfolio",
    &format!(r#"{{"{}":"queue"}}"#, "q".repeat(70)),
    || Ok(postgres([Share { owner: private("portfolio", &"q".repeat(70))?, kind: ShareKind::Queue }]))
)]
#[case::database(
    "portfolio",
    &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(47)),
    || Ok(postgres([database("portfolio", &"d".repeat(47), &[])?]))
)]
#[case::bucket(
    "portfolio",
    &format!(r#"{{"{}":{{"bucket":{{}}}}}}"#, "f".repeat(53)),
    || Ok(machine(Category::ObjectStorage, Member::Seaweedfs, [Share { owner: private("portfolio", &"f".repeat(53))?, kind: ShareKind::Bucket }]))
)]
#[case::named_queue_request(&"p".repeat(57), INBOX, || Ok(postgres([Share { owner: backend("uploads")?, kind: ShareKind::Queue }])))]
#[case::cache_past_63(
    "portfolio",
    &format!(r#"{{"{}":"cache"}}"#, "c".repeat(60)),
    || Ok(machine(Category::Cache, Member::Valkey, [Share { owner: private("portfolio", &"c".repeat(60))?, kind: ShareKind::Prefix }]))
)]
#[case::stream_past_63(
    "portfolio",
    &format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(60)),
    || Ok(postgres([Share { owner: private("portfolio", &"s".repeat(60))?, kind: ShareKind::Stream }]))
)]
fn share_whose_name_reaches_its_members_limit_is_kept(#[case] name: &str, #[case] needs: &str, #[case] seen: fn() -> Result<Instance, Refusal>) -> Result<(), Box<dyn Error>> {
    assert_eq!(derived(&document(&[app(name, needs)]), Os::Linux)?, Ok(alone(vec![seen()?])), "app `{name}`, needs: {needs}");
    Ok(())
}

// --- [REFUSED]

/// DESIGN 06.6 and decisions 364 and 443: an extension no name of `pg_available_extension_versions` of the member's image gives is refused at
/// planning by name, beside one it gives, which is kept: `timescaledb` and `pg_search` install on no PostgreSQL 19, `pg_cron` enters no image
/// (decision 319), `auto_explain` is a preload alone (gap 04.1[05] of `research/phase-06-plan.md`), and `postgis-3` is a name
/// `pg_available_extensions` gives that no database creates (`research/behind/decisions-to-write.md` section 12).
#[rstest]
#[case::beside_one_the_image_holds(r#"["vector","timescaledb"]"#, &["timescaledb"])]
// decision 560: a queue is the work schema's SQL, and the image holds no pgmq.
#[case::the_queue_extension_the_image_left(r#"["pgmq","pg_partman"]"#, &["pgmq"])]
#[case::each_of_three(r#"["pg_search","timescaledb","pg_cron"]"#, &["pg_cron", "pg_search", "timescaledb"])]
#[case::a_preload_alone(r#"["pg_stat_statements","auto_explain"]"#, &["auto_explain"])]
#[case::a_versioned_name(r#"["postgis","postgis-3"]"#, &["postgis-3"])]
fn extension_the_members_image_does_not_hold_is_refused_by_name(#[case] extensions: &str, #[case] refused: &[&str]) -> Result<(), Refusal> {
    let text = document(&[app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":{extensions}}}}}}}"#))]);
    let owner = private("portfolio", "db")?;
    let want = refused.iter().map(|extension| Refusal::Unhonored { subject: Subject::Owner(owner.clone()), field: Field::Extension((*extension).to_owned()), by: By::Postgres });
    assert_refusals(&text, |text| planned(text, Os::Linux), &want.collect::<Vec<_>>(), extensions);
    Ok(())
}

/// Decisions 318 and 444: the extensions this repository's image adds to the stock one are kept, each a name its build lists, `pg_partman` a
/// request's alone now that no queue reads it (decision 560).
#[rstest]
#[case::bm25_search("pg_textsearch")]
#[case::partitions("pg_partman")]
fn extension_this_repositorys_image_adds_is_kept(#[case] extension: &str) -> Result<(), Box<dyn Error>> {
    let needs = format!(r#"{{"db":{{"postgres":{{"extensions":["{extension}"]}}}}}}"#);
    assert_eq!(derived(&document(&[app("portfolio", &needs)]), Os::Linux)?, Ok(alone(vec![postgres([database("portfolio", "db", &[extension])?])])), "extension {extension}");
    Ok(())
}

/// Decisions 111, 273, and 327: a name one character past its member's limit is refused by its owner, an app's name and its `.` counted.
#[rstest]
#[case::database("portfolio", &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(48)), || private("portfolio", &"d".repeat(48)), 57)]
#[case::bucket("portfolio", &format!(r#"{{"{}":{{"bucket":{{}}}}}}"#, "f".repeat(54)), || private("portfolio", &"f".repeat(54)), 63)]
#[case::named_queue_request(&"p".repeat(58), INBOX, || private(&"p".repeat(58), "inbox"), 63)]
fn share_whose_name_runs_one_past_its_members_limit_is_refused_by_its_owner(
    #[case] name: &str,
    #[case] needs: &str,
    #[case] owner: fn() -> Result<Owner, Refusal>,
    #[case] limit: usize,
) -> Result<(), Box<dyn Error>> {
    let want = nev![Refusal::Unhonored { subject: Subject::Owner(owner()?), field: Field::Name, by: By::Limit(limit) }];
    assert_eq!(derived(&document(&[app(name, needs)]), Os::Linux)?, Err(want), "app `{name}`, needs: {needs}");
    Ok(())
}

#[rstest]
fn every_refusal_of_every_request_is_reported_at_once_on_either_system(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Refusal> {
    let (files, database) = ("f".repeat(64), "d".repeat(64));
    let portfolio = format!(r#"{{"db":{{"postgres":{{"extensions":["timescaledb","vector"]}}}},"{files}":{{"bucket":{{}}}},"inbox":{{"queue":{{"name":"uploads"}}}}}}"#);
    let resize = format!(r#"{{"{database}":{{"postgres":{{"extensions":["pg_search"]}}}},"inbox":{{"receive":{{"queue":{{"queue":{{"name":"uploads"}}}},"database":"{database}"}}}}}}"#);
    let text = document(&[app("portfolio", &portfolio), app("resize", &resize)]);
    let want = [
        Refusal::Unhonored { subject: Subject::Owner(private("portfolio", "db")?), field: Field::Extension("timescaledb".to_owned()), by: By::Postgres },
        Refusal::Unhonored { subject: Subject::Owner(private("resize", &database)?), field: Field::Extension("pg_search".to_owned()), by: By::Postgres },
        Refusal::Unhonored { subject: Subject::Owner(private("portfolio", &files)?), field: Field::Name, by: By::Limit(63) },
        Refusal::Unhonored { subject: Subject::Owner(private("resize", &database)?), field: Field::Name, by: By::Limit(57) },
    ];
    assert_refusals(&text, |text| planned(text, system), &want, &format!("on {system:?}"));
    Ok(())
}

// --- [PROPERTIES]

/// A request a generated app states.
#[derive(Debug, Clone)]
enum Need {
    Postgres(Vec<&'static str>),
    Bucket,
    Cache,
    Kv,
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
        Just(Need::Kv),
        Just(Need::Stream),
        Just(Need::Queue),
        select(&["uploads", "inbox"][..]).prop_map(Need::Shared),
    ]
}

/// A request as a document writes it, a named one as its receiver writes it where it `receives`, and a queue its app receives naming `home` as its
/// `database` where the app holds several.
fn written(need: &Need, receives: bool, home: Option<&str>) -> String {
    match need {
        Need::Postgres(extensions) => format!(r#"{{"postgres":{{"extensions":{}}}}}"#, serde_json::Value::from(extensions.clone())),
        Need::Bucket => r#"{"bucket":{}}"#.to_owned(),
        Need::Cache => r#""cache""#.to_owned(),
        Need::Kv => r#""kv""#.to_owned(),
        Need::Stream => r#"{"stream":{}}"#.to_owned(),
        Need::Queue => home.map_or_else(|| r#""queue""#.to_owned(), |home| format!(r#"{{"queue":{{"database":"{home}"}}}}"#)),
        Need::Shared(name) if receives => match home {
            Some(home) => format!(r#"{{"receive":{{"queue":{{"queue":{{"name":"{name}"}}}},"database":"{home}"}}}}"#),
            None => format!(r#"{{"receive":{{"queue":{{"queue":{{"name":"{name}"}}}}}}}}"#),
        },
        Need::Shared(name) => format!(r#"{{"queue":{{"name":"{name}"}}}}"#),
    }
}

/// The instance a request lands on and the share it takes there, by the default member of DESIGN 06.1, the queue's place of decision 109, kept
/// key-value data's instance of its own of decision 484, and the stream's place on PostgreSQL's of decision 572.
fn placed(need: &Need, app: &str, key: &str) -> Result<((Category, Member), Share), Refusal> {
    Ok(match need {
        Need::Postgres(extensions) => ((Category::RelationalDatabase, Member::Postgres), database(app, key, extensions)?),
        Need::Bucket => ((Category::ObjectStorage, Member::Seaweedfs), Share { owner: private(app, key)?, kind: ShareKind::Bucket }),
        Need::Cache => ((Category::Cache, Member::Valkey), Share { owner: private(app, key)?, kind: ShareKind::Prefix }),
        Need::Kv => ((Category::KeyValue, Member::Valkey), Share { owner: private(app, key)?, kind: ShareKind::Prefix }),
        Need::Stream => ((Category::RelationalDatabase, Member::Postgres), Share { owner: private(app, key)?, kind: ShareKind::Stream }),
        Need::Queue => ((Category::RelationalDatabase, Member::Postgres), Share { owner: private(app, key)?, kind: ShareKind::Queue }),
        Need::Shared(name) => ((Category::RelationalDatabase, Member::Postgres), Share { owner: backend(name)?, kind: ShareKind::Queue }),
    })
}

proptest! {
    /// Decision 109 and SHAPE 03.3: every document of apps whose requests the resolver accepts derives, on a Mac and on Linux alike, one instance
    /// per category and member its requests land on, holding one share per unnamed request and one per named request however many apps pass it,
    /// an unnamed queue under a key that a named queue's name spells kept apart from it; the first app naming a named queue receives it, and an app
    /// of several databases names the first as the home of each queue it receives (decision 559).
    #[test]
    fn every_document_derives_one_instance_per_category_and_member_holding_each_share_once(
        apps in vec(
            // Keys no two of which yield one variable, two of them the names a named queue takes.
            btree_map(select(&["alpha", "beta", "uploads", "inbox"][..]), need(), 0..=4)
                // An app passing one named request under two of its keys is a case no line decides.
                .prop_filter("an app passes each named request once", |needs| {
                    let names = needs.values().filter_map(|need| match need {
                        Need::Shared(name) => Some(*name),
                        Need::Postgres(_) | Need::Bucket | Need::Cache | Need::Kv | Need::Stream | Need::Queue => None,
                    }).collect::<Vec<_>>();
                    names.iter().collect::<BTreeSet<_>>().len() == names.len()
                }),
            1..=3,
        ),
    ) {
        const APPS: [&str; 3] = ["portfolio", "resize", "ingest"];
        let mut received = BTreeSet::new();
        let text = document(&iter::zip(APPS, &apps).map(|(name, needs)| {
            let databases = needs.iter().filter(|(_, need)| matches!(need, Need::Postgres(_))).map(|(key, _)| *key).collect::<Vec<_>>();
            let home = databases.first().copied().filter(|_| databases.len() > 1);
            let requests = needs.iter().map(|(key, need)| {
                let receives = matches!(need, Need::Shared(queue) if received.insert(*queue));
                format!(r#""{key}":{}"#, written(need, receives, home))
            });
            app(name, &format!("{{{}}}", requests.collect::<Vec<_>>().join(",")))
        }).collect::<Vec<_>>());
        // A model: one instance per category and member some request lands on, holding each distinct share once.
        let landed = iter::zip(APPS, &apps).flat_map(|(app, needs)| needs.iter().map(move |(key, need)| placed(need, app, key))).collect::<Result<Vec<_>, _>>()?;
        let by = landed.into_iter().fold(BTreeMap::<(Category, Member), BTreeSet<Share>>::new(), |mut by, (at, share)| {
            by.entry(at).or_default().insert(share);
            by
        });
        let want = alone(sorted(by.into_iter().map(|((category, member), shares)| machine(category, member, shares)).collect()));
        let mac = derived(&text, Os::Macos)?;
        prop_assert_eq!(&mac, &derived(&text, Os::Linux)?, "a Mac and Linux alike: {}", text);
        prop_assert_eq!(mac, Ok(want), "{}", text);
    }

    /// Decisions 111, 273, and 327: every request of an app of any name under a key of any length is kept while its owner's text is within its
    /// limit, and refused by its owner one character past, where a cache's prefix, a stream, and a private queue take no limit and the request
    /// receiving a named queue is limited by the role its owner text names.
    #[test]
    fn every_request_is_kept_within_the_limit_of_its_owners_text_and_refused_past_it(
        need in need(),
        // A name of decision 92, two hyphens in a row refused at check, and other than `pg`, which decision 365 refuses there.
        name in "[a-z]([a-z0-9-]{0,61}[a-z0-9])?".prop_filter("a name of its rule", |name| !name.contains("--") && name != "pg"),
        key in "[A-Za-z][A-Za-z0-9]{0,79}".prop_filter("a key every language's file spells (decision 104)", |key| Key::try_new(key.as_str()).is_ok()),
    ) {
        let limit = match &need {
            Need::Postgres(_) => Some(57),
            Need::Bucket | Need::Shared(_) => Some(63),
            Need::Queue | Need::Cache | Need::Kv | Need::Stream => None,
        };
        let want = match limit {
            Some(limit) if name.len() + 1 + key.len() > limit => {
                Err(nev![Refusal::Unhonored { subject: Subject::Owner(private(&name, &key)?), field: Field::Name, by: By::Limit(limit) }])
            }
            Some(_) | None => {
                let ((category, member), share) = placed(&need, &name, &key)?;
                Ok(alone(vec![machine(category, member, [share])]))
            }
        };
        prop_assert_eq!(derived(&document(&[app(&name, &format!(r#"{{"{key}":{}}}"#, written(&need, true, None)))]), Os::Linux)?, want, "app `{}`, key `{}`", name, key);
    }
}
