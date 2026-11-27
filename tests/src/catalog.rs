use core::error::Error;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::{NEVec, nebts, nev};
use oci_spec::distribution::Reference;
use proptest::collection::{btree_map, vec};
use proptest::prelude::{Just, Strategy, prop_assert_eq, prop_oneof, proptest};
use proptest::sample::{select, subsequence};
use rstest::rstest;
use zirbana_catalog::{Built, Digests, Member, Pin, Structure, major, pin, ports};
use zirbana_resolver::{Home, Instance, Resources, Share, ShareKind, Work, resolved};
use zirbana_types::{By, Category, Duration, Field, Folder, Id, Key, Name, Os, Owner, Refusal, Subject};

use crate::document::{assert_refusals, checked};

fn document(apps: &[String]) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(",")) }

fn app(name: &str, needs: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}},"needs":{needs}}}"#) }

fn planned(text: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| resolved(&document, system)))
}

fn derived(text: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    planned(text, system).map(|planned| planned.map(|Resources { containers, daemons, instances }| Resources { containers, daemons, instances: sorted(instances) }))
}

const fn alone(instances: Vec<Instance>) -> Resources { Resources { containers: Vec::new(), daemons: Vec::new(), instances } }

fn sorted(instances: Vec<Instance>) -> Vec<Instance> {
    let mut instances = instances.into_iter().map(|Instance { category, shares, placed }| machine(category, placed, shares)).collect::<Vec<_>>();
    instances.sort_by_key(|instance| (instance.category, instance.placed));
    instances
}

fn machine(category: Category, member: Member, shares: impl IntoIterator<Item = Share>) -> Instance {
    let mut shares = shares.into_iter().collect::<Vec<_>>();
    shares.sort();
    Instance { category, shares, placed: member }
}

fn postgres(shares: impl IntoIterator<Item = Share>) -> Instance { machine(Category::RelationalDatabase, Member::Postgres, shares) }

fn private(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? }) }

fn backend(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }

fn database(app: &str, key: &str, extensions: &[&str]) -> Result<Share, Refusal> {
    Ok(Share { owner: private(app, key)?, kind: ShareKind::Database { extensions: extensions.iter().map(|extension| (*extension).to_owned()).collect(), structure: None, .. } })
}

fn holding(share: Result<Share, Refusal>, rows: impl IntoIterator<Item = Result<(bool, Work), Refusal>>) -> Result<Share, Refusal> {
    let (Share { owner, kind }, rows) = (share?, rows.into_iter().collect::<Result<Vec<_>, _>>()?);
    let (streams, queues) = rows.into_iter().partition::<Vec<_>, _>(|(stream, _)| *stream);
    let set = |split: Vec<(bool, Work)>| split.into_iter().map(|(_, work)| work).collect::<BTreeSet<_>>();
    let kind = match kind {
        ShareKind::Database { extensions, structure, queues: _, streams: _ } => ShareKind::Database { extensions, structure, queues: set(queues), streams: set(streams) },
        other @ (ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project) => other,
    };
    Ok(Share { owner, kind })
}

fn homed(name: Result<Owner, Refusal>, stream: bool) -> Result<(bool, Work), Refusal> {
    Ok((stream, Work { name: name?, home: Home::Here { retention: "7d".parse::<Duration>()?, senders: BTreeSet::new() } }))
}

fn sent(name: Result<Owner, Refusal>, stream: bool, receiver: &str) -> Result<(bool, Work), Refusal> { Ok((stream, Work { name: name?, home: Home::There(Id { name: Name::try_new(receiver)? }) })) }

fn portfolio_db() -> Result<Share, Refusal> {
    let structure = Structure { folder: Folder::try_from(PathBuf::from("./apps/portfolio/./sql"))?, allow: vec!["<hazard>".to_owned()] };
    Ok(Share { owner: private("portfolio", "db")?, kind: ShareKind::Database { extensions: BTreeSet::from(["vector".to_owned()]), structure: Some(structure), .. } })
}

const INBOX: &str = r#"{"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#;

// --- [CATALOG]

#[rstest]
#[case::relational_database(r#"{"postgres":{}}"#, &["HOST", "PORT", "USER", "PASSWORD", "DATABASE", "URL", "POOL_URL", "READ_URL", "TLS"])]
#[case::key_value(r#""kv""#, &["HOST", "PORT", "USER", "PASSWORD", "PREFIX", "URL", "TLS"])]
#[case::object_storage(r#"{"bucket":{}}"#, &["ENDPOINT", "REGION", "BUCKET", "ACCESS_KEY_ID", "SECRET_ACCESS_KEY", "TLS"])]
#[case::cache(r#""cache""#, &["HOST", "PORT", "USER", "PASSWORD", "PREFIX", "URL", "TLS"])]
#[case::private_queue(r#""queue""#, &["STORE", "URL", "NAME", "TLS"])]
#[case::received_queue(r#"{"receive":{"queue":{"queue":{"name":"uploads"}}}}"#, &["STORE", "URL", "NAME", "TLS"])]
#[case::stream(r#"{"stream":{}}"#, &["STORE", "URL", "NAME", "APP", "TLS"])]
fn request_yields_the_variable_of_each_property_of_its_category_and_of_no_other(#[case] request: &str, #[case] vocabulary: &[&str]) -> Result<(), Refusal> {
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
        ("APP", "App"),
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

#[rstest]
#[case::unnamed(|| private("portfolio", "db"), "portfolio.db")]
#[case::named(|| backend("uploads"), "uploads")]
fn request_is_identified_by_its_owner(#[case] owner: fn() -> Result<Owner, Refusal>, #[case] written: &str) -> Result<(), Refusal> {
    assert_eq!(owner()?.to_string(), written, "owner of {written}");
    Ok(())
}

#[rstest]
#[case::valkey(Member::Valkey, "ghcr.io/valkey-io/valkey", 9)]
#[case::seaweedfs(Member::Seaweedfs, "ghcr.io/chrislusf/seaweedfs", 4)]
#[case::rustfs(Member::Rustfs, "ghcr.io/rustfs/rustfs", 1)]
#[case::traefik(Member::Traefik, "ghcr.io/traefik/traefik", 3)]
#[case::zitadel(Member::Zitadel, "ghcr.io/zitadel/zitadel", 4)]
fn member_runs_its_projects_image_by_digest_at_the_major_its_tag_names(#[case] member: Member, #[case] repository: &str, #[case] want: u16) -> Result<(), Box<dyn Error>> {
    let Pin::Published { reference, digest } = pin(member) else { return Err(format!("{repository}: a pin of an image this repository builds").into()) };
    let parsed = reference.parse::<Reference>()?;
    let named = (format!("{}/{}", parsed.registry(), parsed.repository()), parsed.digest().filter(|held| held.starts_with("sha256:")), major(member).get());
    assert_eq!(named, (repository.to_owned(), Some(digest), want), "{repository}: {reference}");
    Ok(())
}

#[test]
fn postgresql_runs_this_repositorys_image_for_both_architectures_by_each_digest() -> Result<(), Box<dyn Error>> {
    let Pin::Built(Built { repositories, base, epoch: _, platforms, dockerfile }) = pin(Member::Postgres) else { return Err("PostgreSQL's pin names its project's image".into()) };
    let digested = |digest: &str| digest.strip_prefix("sha256:").is_some_and(|hex| hex.len() == 64 && hex.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
    let shapes = platforms.iter().map(|(platform, Digests { manifest, config })| (*platform, digested(manifest), digested(config), manifest != config)).collect::<Vec<_>>();
    assert_eq!(repositories.as_ref(), ["ghcr.io/bsamiee/zirbana-postgres:19", "docker.io/bsamiee/zirbana-postgres:19"], "GHCR, then Docker Hub");
    assert_eq!(major(Member::Postgres).get(), 19, "the major its tag names");
    assert_eq!(shapes, [("linux/amd64", true, true, true), ("linux/arm64", true, true, true)], "both architectures, each by two digests that differ");
    let library = "public.ecr.aws/docker/library/postgres:19@";
    assert!(base.starts_with(library) && digested(base.trim_start_matches(library)), "built on the `19` tag by digest from ECR Public: {base}");
    assert!(dockerfile.contains("FROM ${BASE}"), "the catalog's Dockerfile, built on the pin's base");
    Ok(())
}

#[rstest]
#[case::postgres(Member::Postgres, &[5432, 6432])]
#[case::valkey(Member::Valkey, &[6379])]
#[case::seaweedfs(Member::Seaweedfs, &[8333])]
#[case::traefik(Member::Traefik, &[80, 443])]
#[case::zitadel(Member::Zitadel, &[8080])]
fn member_publishes_the_ports_its_servers_listen_on(#[case] member: Member, #[case] want: &[u16]) {
    assert_eq!(ports(member).iter().map(|port| port.get()).collect::<Vec<_>>(), want, "{member:?}");
}

// --- [FIXTURES]

#[rstest]
fn bare_document_derives_one_postgres_instance_holding_its_database(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Box<dyn Error>> {
    let want = alone(vec![postgres([database("portfolio", "db", &[])?])]);
    assert_eq!(derived(include_str!("../fixtures/definitions/needs-bare/document.json"), system)?, Ok(want), "the bare fixture on {system:?}");
    Ok(())
}

#[rstest]
fn full_document_derives_one_instance_per_category_and_member_holding_every_share(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Box<dyn Error>> {
    let buckets = [Share { owner: private("portfolio", "files")?, kind: ShareKind::Bucket }, Share { owner: private("resize", "thumbs")?, kind: ShareKind::Bucket }];
    let prefixes = [Share { owner: private("portfolio", "cache")?, kind: ShareKind::Prefix }, Share { owner: private("resize", "cache")?, kind: ShareKind::Prefix }];
    let want = sorted(vec![
        machine(
            Category::RelationalDatabase,
            Member::Postgres,
            [
                holding(portfolio_db(), [homed(private("portfolio", "jobs"), false), sent(backend("uploads"), false, "resize"), sent(private("portfolio", "events"), true, "portfolio")])?,
                holding(database("resize", "db", &["pg_partman", "postgis"]), [homed(backend("uploads"), false)])?,
                holding(database("portfolio", "events", &[]), [homed(private("portfolio", "events"), true)])?,
            ],
        ),
        machine(Category::ObjectStorage, Member::Seaweedfs, buckets),
        machine(Category::Cache, Member::Valkey, prefixes),
    ]);
    let planned = derived(include_str!("../fixtures/definitions/needs-full/document.json"), system)?;
    let held = planned.map(|resources| (resources.containers.into_iter().map(|container| container.id).collect::<Vec<_>>(), resources.daemons.len(), resources.instances));
    assert_eq!(held, Ok((vec![Id { name: Name::try_new("search")? }], 0, want)), "`local` keeps its container beside derived instances on {system:?}");
    Ok(())
}

#[rstest]
fn portfolio_fixture_derives_an_instance_of_its_own_for_kept_key_value_data(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Box<dyn Error>> {
    let share = |key: &str, kind: ShareKind| -> Result<Share, Refusal> { Ok(Share { owner: private("portfolio", key)?, kind }) };
    let want = sorted(vec![
        postgres([
            holding(portfolio_db(), [homed(private("portfolio", "jobs"), false), homed(backend("uploads"), false), sent(private("portfolio", "events"), true, "portfolio")])?,
            holding(database("portfolio", "events", &[]), [homed(private("portfolio", "events"), true)])?,
        ]),
        machine(Category::ObjectStorage, Member::Seaweedfs, [share("files", ShareKind::Bucket)?, share("media", ShareKind::Bucket)?]),
        machine(Category::Cache, Member::Valkey, [share("cache", ShareKind::Prefix)?]),
        machine(Category::KeyValue, Member::Valkey, [share("sessions", ShareKind::Prefix)?]),
    ]);
    let planned = derived(include_str!("../fixtures/definitions/portfolio/document.json"), system)?;
    assert_eq!(planned, Ok(alone(want)), "the portfolio fixture on {system:?}");
    Ok(())
}

// --- [ACCEPTED]

#[rstest]
#[case::no_apps(r#"{"schema":"<version>","backend":"studio"}"#)]
#[case::apps_of_no_app(r#"{"schema":"<version>","backend":"studio","apps":[]}"#)]
#[case::app_without_needs(&document(&[r#"{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}}}"#.to_owned()]))]
#[case::needs_of_no_key(&document(&[app("portfolio", "{}")]))]
#[case::settings_and_processes_alone(
    r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},
        "settings":{"logLevel":{"setting":"info"},"stripeKey":"secret"},"processes":{"web":{"port":3000}}}]}"#
)]
#[case::local_container_alone(r#"{"schema":"<version>","backend":"studio","local":{"containers":[{"id":"container:search","image":"busybox:1.37.0"}]}}"#)]
fn document_requesting_no_share_derives_no_instance(#[case] text: &str) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    assert_eq!(derived(text, Os::Linux)?.map(|resources| resources.instances), Ok(Vec::new()), "document: {text}");
    Ok(())
}

#[rstest]
#[case::private(r#"{"jobs":"queue"}"#, "jobs", || private("portfolio", "jobs"))]
#[case::named(INBOX, "inbox", || backend("uploads"))]
fn queue_alone_derives_the_postgres_instance_holding_its_database(#[case] needs: &str, #[case] key: &str, #[case] name: fn() -> Result<Owner, Refusal>) -> Result<(), Box<dyn Error>> {
    let want = alone(vec![postgres([holding(database("portfolio", key, &[]), [homed(name(), false)])?])]);
    assert_eq!(derived(&document(&[app("portfolio", needs)]), Os::Linux)?, Ok(want), "needs: {needs}");
    Ok(())
}

#[rstest]
#[case::named_queue_of_the_longest_name(
    "portfolio",
    &format!(r#"{{"inbox":{{"receive":{{"queue":{{"queue":{{"name":"{}"}}}}}}}}}}"#, "u".repeat(63)),
    || Ok(postgres([holding(database("portfolio", "inbox", &[]), [homed(backend(&"u".repeat(63)), false)])?]))
)]
#[case::private_queue_past_pgmqs_47(
    "portfolio",
    &format!(r#"{{"db":{{"postgres":{{}}}},"{}":"queue"}}"#, "q".repeat(70)),
    || Ok(postgres([holding(database("portfolio", "db", &[]), [homed(private("portfolio", &"q".repeat(70)), false)])?]))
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
#[case::received_queue_database(&"p".repeat(51), INBOX, || Ok(postgres([holding(database(&"p".repeat(51), "inbox", &[]), [homed(backend("uploads"), false)])?])))]
#[case::cache_past_63(
    "portfolio",
    &format!(r#"{{"{}":"cache"}}"#, "c".repeat(60)),
    || Ok(machine(Category::Cache, Member::Valkey, [Share { owner: private("portfolio", &"c".repeat(60))?, kind: ShareKind::Prefix }]))
)]
#[case::stream_database(
    "portfolio",
    &format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(47)),
    || Ok(postgres([holding(database("portfolio", &"s".repeat(47), &[]), [homed(private("portfolio", &"s".repeat(47)), true)])?]))
)]
fn share_whose_name_reaches_its_members_limit_is_kept(#[case] name: &str, #[case] needs: &str, #[case] seen: fn() -> Result<Instance, Refusal>) -> Result<(), Box<dyn Error>> {
    assert_eq!(derived(&document(&[app(name, needs)]), Os::Linux)?, Ok(alone(vec![seen()?])), "app `{name}`, needs: {needs}");
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::beside_one_the_image_holds(r#"["vector","timescaledb"]"#, &["timescaledb"])]
#[case::the_queue_extension_the_image_left(r#"["pgmq","pg_partman"]"#, &["pgmq"])]
#[case::each_of_three(r#"["pg_search","timescaledb","pg_cron"]"#, &["pg_cron", "pg_search", "timescaledb"])]
#[case::a_preload_alone(r#"["pg_stat_statements","auto_explain"]"#, &["auto_explain"])]
#[case::a_versioned_name(r#"["postgis","postgis-3"]"#, &["postgis-3"])]
fn extension_the_members_image_does_not_hold_is_refused_by_name(#[case] extensions: &str, #[case] refused: &[&str]) -> Result<(), Refusal> {
    let text = document(&[app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":{extensions}}}}}}}"#))]);
    let owner = private("portfolio", "db")?;
    let want = refused.iter().map(|extension| Refusal::Unhonored {
        subject: Subject::Owner(owner.clone()),
        field: Field::Entry(Box::new(("extensions", (*extension).to_owned()))),
        by: By::Member("postgres"),
    });
    assert_refusals(&text, |text| planned(text, Os::Linux), &want.collect::<Vec<_>>(), extensions);
    Ok(())
}

#[rstest]
#[case::bm25_search("pg_textsearch")]
#[case::partitions("pg_partman")]
fn extension_this_repositorys_image_adds_is_kept(#[case] extension: &str) -> Result<(), Box<dyn Error>> {
    let needs = format!(r#"{{"db":{{"postgres":{{"extensions":["{extension}"]}}}}}}"#);
    assert_eq!(derived(&document(&[app("portfolio", &needs)]), Os::Linux)?, Ok(alone(vec![postgres([database("portfolio", "db", &[extension])?])])), "extension {extension}");
    Ok(())
}

#[rstest]
#[case::database("portfolio", &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(48)), || private("portfolio", &"d".repeat(48)), 57)]
#[case::bucket("portfolio", &format!(r#"{{"{}":{{"bucket":{{}}}}}}"#, "f".repeat(54)), || private("portfolio", &"f".repeat(54)), 63)]
#[case::received_queue_database(&"p".repeat(52), INBOX, || private(&"p".repeat(52), "inbox"), 57)]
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
        Refusal::Unhonored { subject: Subject::Owner(private("portfolio", "db")?), field: Field::Entry(Box::new(("extensions", "timescaledb".to_owned()))), by: By::Member("postgres") },
        Refusal::Unhonored { subject: Subject::Owner(private("resize", &database)?), field: Field::Entry(Box::new(("extensions", "pg_search".to_owned()))), by: By::Member("postgres") },
        Refusal::Unhonored { subject: Subject::Owner(private("portfolio", &files)?), field: Field::Name, by: By::Limit(63) },
        Refusal::Unhonored { subject: Subject::Owner(private("resize", &database)?), field: Field::Name, by: By::Limit(57) },
    ];
    assert_refusals(&text, |text| planned(text, system), &want, &format!("on {system:?}"));
    Ok(())
}

// --- [PROPERTIES]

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

fn placed(need: &Need, app: &str, key: &str, databases: bool, receives: bool) -> Result<Option<((Category, Member), Share)>, Refusal> {
    let postgres = (Category::RelationalDatabase, Member::Postgres);
    Ok(match need {
        Need::Postgres(extensions) => Some((postgres, database(app, key, extensions)?)),
        Need::Bucket => Some(((Category::ObjectStorage, Member::Seaweedfs), Share { owner: private(app, key)?, kind: ShareKind::Bucket })),
        Need::Cache => Some(((Category::Cache, Member::Valkey), Share { owner: private(app, key)?, kind: ShareKind::Prefix })),
        Need::Kv => Some(((Category::KeyValue, Member::Valkey), Share { owner: private(app, key)?, kind: ShareKind::Prefix })),
        Need::Stream => Some((postgres, database(app, key, &[])?)),
        Need::Queue | Need::Shared(_) if !databases && (receives || matches!(need, Need::Queue)) => Some((postgres, database(app, key, &[])?)),
        Need::Queue | Need::Shared(_) => None,
    })
}

fn unworked(resources: Resources) -> Resources {
    let unworked = |Share { owner, kind }: Share| {
        let kind = match kind {
            ShareKind::Database { extensions, structure, queues: _, streams: _ } => ShareKind::Database { extensions, structure, .. },
            other @ (ShareKind::Bucket | ShareKind::Prefix | ShareKind::Project) => other,
        };
        Share { owner, kind }
    };
    let instances = resources.instances.into_iter().map(|Instance { category, shares, placed }| machine(category, placed, shares.into_iter().map(unworked))).collect();
    Resources { instances, ..resources }
}

proptest! {
    #[test]
    fn every_document_derives_one_instance_per_category_and_member_holding_each_share_once(
        apps in vec(
            btree_map(select(&["alpha", "beta", "uploads", "inbox"][..]), need(), 0..=4)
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
        let (mut received, mut receiving) = (BTreeSet::new(), BTreeSet::new());
        let databased = |needs: &BTreeMap<&str, Need>| needs.values().any(|need| matches!(need, Need::Postgres(_)));
        let text = document(&iter::zip(APPS, &apps).map(|(name, needs)| {
            let databases = needs.iter().filter(|(_, need)| matches!(need, Need::Postgres(_))).map(|(key, _)| *key).collect::<Vec<_>>();
            let home = databases.first().copied().filter(|_| databases.len() > 1);
            let requests = needs.iter().map(|(key, need)| {
                let receives = matches!(need, Need::Shared(queue) if received.insert(*queue));
                if receives {
                    receiving.insert((name, *key));
                }
                format!(r#""{key}":{}"#, written(need, receives, home))
            });
            app(name, &format!("{{{}}}", requests.collect::<Vec<_>>().join(",")))
        }).collect::<Vec<_>>());
        let landed = iter::zip(APPS, &apps).flat_map(|(app, needs)| {
            let receiving = &receiving;
            needs.iter().map(move |(key, need)| placed(need, app, key, databased(needs), receiving.contains(&(app, *key))))
        });
        let landed = landed.collect::<Result<Vec<_>, _>>()?.into_iter().flatten();
        let by = landed.fold(BTreeMap::<(Category, Member), BTreeSet<Share>>::new(), |mut by, (at, share)| {
            by.entry(at).or_default().insert(share);
            by
        });
        let want = alone(sorted(by.into_iter().map(|((category, member), shares)| machine(category, member, shares)).collect()));
        let mac = derived(&text, Os::Macos)?;
        prop_assert_eq!(&mac, &derived(&text, Os::Linux)?, "a Mac and Linux alike: {}", text);
        prop_assert_eq!(mac.map(unworked), Ok(want), "{}", text);
    }

    #[test]
    fn every_request_is_kept_within_the_limit_of_its_owners_text_and_refused_past_it(
        need in need(),
        name in "[a-z]([a-z0-9-]{0,61}[a-z0-9])?".prop_filter("a name of its rule", |name| !name.contains("--") && name != "pg"),
        key in "[A-Za-z][A-Za-z0-9]{0,79}".prop_filter("a key every language's file spells", |key| Key::try_new(key.as_str()).is_ok()),
    ) {
        let limit = match &need {
            Need::Postgres(_) | Need::Stream | Need::Queue | Need::Shared(_) => Some(57),
            Need::Bucket => Some(63),
            Need::Cache | Need::Kv => None,
        };
        let want = match limit {
            Some(limit) if name.len() + 1 + key.len() > limit => {
                Err(nev![Refusal::Unhonored { subject: Subject::Owner(private(&name, &key)?), field: Field::Name, by: By::Limit(limit) }])
            }
            Some(_) | None => Ok(alone(placed(&need, &name, &key, false, true)?.into_iter().map(|((category, member), share)| machine(category, member, [share])).collect())),
        };
        let got = derived(&document(&[app(&name, &format!(r#"{{"{key}":{}}}"#, written(&need, true, None)))]), Os::Linux)?;
        prop_assert_eq!(got.map(unworked), want, "app `{}`, key `{}`", name, key);
    }
}
