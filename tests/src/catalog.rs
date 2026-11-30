use std::collections::BTreeSet;
use std::path::PathBuf;

use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana_document::postgres::{Extension, Structure};
use zirbana_document::{By, Category, Duration, Field, Folder, Id, Key, Member, Name, Os, Owner, Refusal, Subject};
use zirbana_plan::{Home, Instance, Resources, Share, ShareKind, Work, resolved};

use crate::document::{assert_refused_at, checked, decode};

// --- [CONSTANTS] -----------------------------------------------------------------------

const INBOX: &str = r#"{"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#;

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] Refusal),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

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

fn private(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id::try_from(Name::try_new(app)?)?, key: Key::try_new(key)? }) }

fn backend(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }

fn share(app: &str, key: &str, kind: ShareKind) -> Result<Share, Refusal> {
    let dot = match kind {
        ShareKind::Bucket { lock: _ } => '-',
        ShareKind::Database { extensions: _, structure: _, queues: _, streams: _ } | ShareKind::Prefix | ShareKind::Project => '_',
    };
    Ok(Share { owner: private(app, key)?, kind, spelling: format!("{app}{dot}{key}").to_lowercase(), replicas: 1 })
}

fn database(app: &str, key: &str, extensions: &[Extension]) -> Result<Share, Refusal> { share(app, key, ShareKind::Database { extensions: extensions.iter().copied().collect(), structure: None, .. }) }

fn holding(held: Result<Share, Refusal>, rows: impl IntoIterator<Item = Result<(bool, Work), Refusal>>) -> Result<Share, Refusal> {
    let (Share { owner, kind, spelling, replicas }, rows) = (held?, rows.into_iter().collect::<Result<Vec<_>, _>>()?);
    let (streams, queues) = rows.into_iter().partition::<Vec<_>, _>(|(stream, _)| *stream);
    let set = |split: Vec<(bool, Work)>| split.into_iter().map(|(_, work)| work).collect::<BTreeSet<_>>();
    let kind = match kind {
        ShareKind::Database { extensions, structure, queues: _, streams: _ } => ShareKind::Database { extensions, structure, queues: set(queues), streams: set(streams) },
        other @ (ShareKind::Bucket { lock: _ } | ShareKind::Prefix | ShareKind::Project) => other,
    };
    Ok(Share { owner, kind, spelling, replicas })
}

fn homed(name: Result<Owner, Refusal>, stream: bool) -> Result<(bool, Work), Refusal> {
    Ok((stream, Work { name: name?, home: Home::Here { retention: "7d".parse::<Duration>()?, senders: BTreeSet::new() } }))
}

fn sent(name: Result<Owner, Refusal>, stream: bool, receiver: &str) -> Result<(bool, Work), Refusal> { Ok((stream, Work { name: name?, home: Home::There(Id::try_from(Name::try_new(receiver)?)?) })) }

fn portfolio_db() -> Result<Share, Refusal> {
    let structure = Structure { folder: Folder::try_from(PathBuf::from("apps/portfolio/sql"))?, allow: vec!["<hazard>".to_owned()] };
    share("portfolio", "db", ShareKind::Database { extensions: BTreeSet::from([Extension::Vector]), structure: Some(structure), .. })
}

// --- [FIXTURES]

#[rstest]
fn bare_document_derives_one_postgres_instance_holding_its_database(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let want = alone(vec![postgres([database("portfolio", "db", &[])?])]);
    assert_eq!(derived(include_str!("../fixtures/definitions/needs-bare/document.json"), system)?, Ok(want), "the bare fixture on {system:?}");
    Ok(())
}

#[rstest]
fn full_document_derives_one_instance_per_category_and_member_holding_every_share(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let buckets = [share("portfolio", "files", ShareKind::Bucket { lock: false })?, share("resize", "thumbs", ShareKind::Bucket { lock: false })?];
    let prefixes = [share("portfolio", "cache", ShareKind::Prefix)?, share("resize", "cache", ShareKind::Prefix)?];
    let want = sorted(vec![
        machine(
            Category::RelationalDatabase,
            Member::Postgres,
            [
                holding(portfolio_db(), [homed(private("portfolio", "jobs"), false), sent(backend("uploads"), false, "resize"), sent(private("portfolio", "events"), true, "portfolio")])?,
                holding(database("resize", "db", &[Extension::PgPartman, Extension::Postgis]), [homed(backend("uploads"), false)])?,
                holding(database("portfolio", "events", &[]), [homed(private("portfolio", "events"), true)])?,
            ],
        ),
        machine(Category::ObjectStorage, Member::Seaweedfs, buckets),
        machine(Category::Cache, Member::Valkey, prefixes),
        machine(Category::ReverseProxy, Member::Traefik, []),
    ]);
    let planned = derived(include_str!("../fixtures/definitions/needs-full/document.json"), system)?;
    let held = planned.map(|resources| (resources.containers.into_iter().map(|container| container.id).collect::<Vec<_>>(), resources.daemons.len(), resources.instances));
    assert_eq!(held, Ok((vec![Id::try_from(Name::try_new("search")?)?], 0, want)), "`local` keeps its container beside derived instances on {system:?}");
    Ok(())
}

#[rstest]
fn portfolio_fixture_derives_an_instance_of_its_own_for_kept_key_value_data(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let twice = |held: Result<Share, Refusal>| held.map(|shared| Share { replicas: 2, ..shared });
    let portfolio = |key: &str, kind: ShareKind| twice(share("portfolio", key, kind));
    let want = sorted(vec![
        postgres([
            twice(holding(portfolio_db(), [homed(private("portfolio", "jobs"), false), homed(backend("uploads"), false), sent(private("portfolio", "events"), true, "portfolio")]))?,
            twice(holding(database("portfolio", "events", &[]), [homed(private("portfolio", "events"), true)]))?,
        ]),
        machine(Category::ObjectStorage, Member::Seaweedfs, [portfolio("files", ShareKind::Bucket { lock: false })?, portfolio("media", ShareKind::Bucket { lock: true })?]),
        machine(Category::Cache, Member::Valkey, [portfolio("cache", ShareKind::Prefix)?]),
        machine(Category::KeyValue, Member::Valkey, [portfolio("sessions", ShareKind::Prefix)?]),
        machine(Category::ReverseProxy, Member::Traefik, []),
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
fn queue_alone_derives_the_postgres_instance_holding_its_database(#[case] needs: &str, #[case] key: &str, #[case] name: fn() -> Result<Owner, Refusal>) -> Result<(), Failure> {
    let want = alone(vec![postgres([holding(database("portfolio", key, &[]), [homed(name(), false)])?])]);
    assert_eq!(derived(&document(&[app("portfolio", needs)]), Os::Linux)?, Ok(want), "needs: {needs}");
    Ok(())
}

#[rstest]
#[case::named_queue_of_the_longest_name(
    "portfolio",
    &format!(r#"{{"inbox":{{"receive":{{"queue":{{"queue":{{"name":"{}"}}}}}}}}}}"#, "u".repeat(63)),
    || Ok(vec![postgres([holding(database("portfolio", "inbox", &[]), [homed(backend(&"u".repeat(63)), false)])?])])
)]
#[case::private_queue_past_pgmqs_47(
    "portfolio",
    &format!(r#"{{"db":{{"postgres":{{}}}},"{}":"queue"}}"#, "q".repeat(70)),
    || Ok(vec![postgres([holding(database("portfolio", "db", &[]), [homed(private("portfolio", &"q".repeat(70)), false)])?])])
)]
#[case::database(
    "portfolio",
    &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(47)),
    || Ok(vec![postgres([database("portfolio", &"d".repeat(47), &[])?])])
)]
#[case::bucket(
    "portfolio",
    &format!(r#"{{"{}":{{"bucket":{{}}}}}}"#, "f".repeat(53)),
    || Ok(vec![machine(Category::ObjectStorage, Member::Seaweedfs, [share("portfolio", &"f".repeat(53), ShareKind::Bucket { lock: false })?]), machine(Category::ReverseProxy, Member::Traefik, [])])
)]
#[case::received_queue_database(&"p".repeat(51), INBOX, || Ok(vec![postgres([holding(database(&"p".repeat(51), "inbox", &[]), [homed(backend("uploads"), false)])?])]))]
#[case::cache_past_63(
    "portfolio",
    &format!(r#"{{"{}":"cache"}}"#, "c".repeat(60)),
    || Ok(vec![machine(Category::Cache, Member::Valkey, [share("portfolio", &"c".repeat(60), ShareKind::Prefix)?])])
)]
#[case::stream_database(
    "portfolio",
    &format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(47)),
    || Ok(vec![postgres([holding(database("portfolio", &"s".repeat(47), &[]), [homed(private("portfolio", &"s".repeat(47)), true)])?])])
)]
fn share_whose_name_reaches_its_members_limit_is_kept(#[case] name: &str, #[case] needs: &str, #[case] seen: fn() -> Result<Vec<Instance>, Refusal>) -> Result<(), Failure> {
    assert_eq!(derived(&document(&[app(name, needs)]), Os::Linux)?, Ok(alone(seen()?)), "app `{name}`, needs: {needs}");
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::beside_one_the_image_holds(r#"["vector","timescaledb"]"#, 1)]
#[case::the_queue_extension_the_image_left(r#"["pgmq","pg_partman"]"#, 0)]
#[case::first_of_three(r#"["pg_search","timescaledb","pg_cron"]"#, 0)]
#[case::a_preload_alone(r#"["pg_stat_statements","auto_explain"]"#, 1)]
#[case::a_versioned_name(r#"["postgis","postgis-3"]"#, 1)]
fn extension_the_members_image_does_not_hold_is_refused_at_its_path(#[case] extensions: &str, #[case] at: usize) {
    let text = document(&[app("portfolio", &format!(r#"{{"db":{{"postgres":{{"extensions":{extensions}}}}}}}"#))]);
    assert_refused_at(&text, decode, &format!("apps[0].needs.db.postgres.extensions[{at}]"), extensions);
}

#[rstest]
#[case::bm25_search(Extension::PgTextsearch)]
#[case::partitions(Extension::PgPartman)]
fn extension_this_repositorys_image_adds_is_kept(#[case] extension: Extension) -> Result<(), Failure> {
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
) -> Result<(), Failure> {
    let want = nev![Refusal::Unhonored { subject: Box::new(Subject::Owner(owner()?)), field: Field::Name, by: By::Limit(limit), within: Box::new(Subject::Local) }];
    assert_eq!(derived(&document(&[app(name, needs)]), Os::Linux)?, Err(want), "app `{name}`, needs: {needs}");
    Ok(())
}
