use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::{NEVec, nev};
use rstest::rstest;
use zirbana::environment::Local;
use zirbana::errors::{By, Field, Refusal, Subject};
use zirbana::host::Os;
use zirbana::names::{Folder, Key, Name};
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::{Id, Owner};
use zirbana::resource::postgres::{Extension, SchemaRisk, Setting, Structure};
use zirbana::service::ServiceKind;
use zirbana::service::self_hosted::SelfHosted;
use zirbana_placement::catalog::Member;
use zirbana_placement::resources::{Resources, resolved};
use zirbana_placement::services::{BucketPolicy, Home, Instance, InstanceIdentity, Share, ShareKind, Work};

use crate::refusals::checked;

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

fn derived(text: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    let planned = checked(text).map(|checked| checked.and_then(|document| resolved(&document, system)));
    planned.map(|held| held.map(|Resources { containers, daemons, instances }| Resources { containers, daemons, instances: sorted(instances) }))
}

const fn alone(instances: Vec<Instance>) -> Resources { Resources { containers: Vec::new(), daemons: Vec::new(), instances } }

fn sorted(mut instances: Vec<Instance>) -> Vec<Instance> {
    instances.iter_mut().for_each(|instance| instance.shares.sort());
    instances.sort_by(|left, right| left.name().cmp(right.name()));
    instances
}

fn instance(name: &str, category: ServiceKind, placed: Member, shares: Vec<Share>) -> Result<Instance, Refusal> {
    Ok(Instance { identity: InstanceIdentity::Derived(Name::try_new(name)?), category, placed, shares })
}

fn postgres(name: &str, share: Share) -> Result<Instance, Refusal> { instance(name, ServiceKind::RelationalDatabase, Member::Postgres, vec![share]) }

fn private(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id::try_from(Name::try_new(app)?)?, key: Key::try_new(key)? }) }

fn backend(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }

fn share(app: &str, key: &str, kind: ShareKind) -> Result<Share, Refusal> {
    let dot = match kind {
        ShareKind::Bucket(_) => '-',
        ShareKind::Database { .. } | ShareKind::Prefix | ShareKind::Identity(_) => '_',
    };
    Ok(Share { owner: private(app, key)?, kind, spelling: format!("{app}{dot}{key}").to_lowercase(), replicas: 1 })
}

fn database(app: &str, key: &str, extensions: &[Extension]) -> Result<Share, Refusal> { share(app, key, ShareKind::Database { extensions: extensions.iter().cloned().collect(), structure: None, .. }) }

fn holding(held: Result<Share, Refusal>, rows: impl IntoIterator<Item = Result<(bool, Work), Refusal>>) -> Result<Share, Refusal> {
    let (Share { owner, kind, spelling, replicas }, rows) = (held?, rows.into_iter().collect::<Result<Vec<_>, _>>()?);
    let (streams, queues) = rows.into_iter().partition::<Vec<_>, _>(|(stream, _)| *stream);
    let set = |split: Vec<(bool, Work)>| split.into_iter().map(|(_, work)| work).collect::<BTreeSet<_>>();
    let kind = match kind {
        ShareKind::Database { extensions, settings, structure, .. } => ShareKind::Database { extensions, settings, structure, queues: set(queues), streams: set(streams), .. },
        other @ (ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_)) => other,
    };
    Ok(Share { owner, kind, spelling, replicas })
}

fn homed(name: Result<Owner, Refusal>, stream: bool) -> Result<(bool, Work), Refusal> {
    Ok((stream, Work { name: name?, home: Home::Here { retention: Duration::from_secs(const { NonZero::new(604_800).unwrap() }), partition: None, senders: BTreeMap::new() } }))
}

fn sent(name: Result<Owner, Refusal>, stream: bool, receiver: &str) -> Result<(bool, Work), Refusal> { Ok((stream, Work { name: name?, home: Home::There(Id::try_from(Name::try_new(receiver)?)?) })) }

fn portfolio_db() -> Result<Share, Refusal> {
    let structure = Structure { folder: Folder::try_from(PathBuf::from("apps/portfolio/sql"))?, allow: BTreeSet::from([SchemaRisk::DropColumn]) };
    share("portfolio", "db", ShareKind::Database { extensions: BTreeSet::from([Extension::from("vector")]), structure: Some(structure), .. })
}

// --- [FIXTURES]

#[rstest]
fn bare_document_derives_one_postgres_instance_holding_its_database(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let want = alone(vec![postgres("main-app-portfolio-db", database("portfolio", "db", &[])?)?]);
    assert_eq!(derived(include_str!("../../../fixtures/definitions/needs-bare/document.json"), system)?, Ok(want), "the bare fixture on {system:?}");
    Ok(())
}

#[rstest]
fn full_document_resolves_separate_instances_and_preserves_work_homes(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let want = sorted(vec![
        postgres(
            "main-app-portfolio-db",
            holding(portfolio_db(), [homed(private("portfolio", "jobs"), false), sent(backend("uploads"), false, "resize"), sent(private("portfolio", "events"), true, "portfolio")])?,
        )?,
        postgres("main-app-portfolio-events", holding(database("portfolio", "events", &[]), [homed(private("portfolio", "events"), true)])?)?,
        postgres("main-app-resize-db", holding(database("resize", "db", &[Extension::from("pg_partman"), Extension::from("postgis")]), [homed(backend("uploads"), false)])?)?,
        instance("object-storage-app-portfolio-files", ServiceKind::ObjectStorage, Member::Seaweedfs, vec![share("portfolio", "files", ShareKind::Bucket(BucketPolicy::default()))?])?,
        instance("object-storage-app-resize-thumbs", ServiceKind::ObjectStorage, Member::Seaweedfs, vec![share("resize", "thumbs", ShareKind::Bucket(BucketPolicy::default()))?])?,
        instance("cache-app-portfolio-cache", ServiceKind::Cache, Member::Valkey, vec![share("portfolio", "cache", ShareKind::Prefix)?])?,
        instance("cache-app-resize-cache", ServiceKind::Cache, Member::Valkey, vec![share("resize", "cache", ShareKind::Prefix)?])?,
        instance("reverse-proxy", ServiceKind::ReverseProxy, Member::Traefik, vec![])?,
    ]);
    let planned = derived(include_str!("../../../fixtures/definitions/needs-full/document.json"), system)?;
    let held = planned.as_ref().map(|resources| {
        (
            resources.containers.iter().map(|container| (container.id.name().as_ref(), container.image.registry(), container.image.repository(), container.image.tag())).collect::<Vec<_>>(),
            resources.daemons.as_slice(),
            &resources.instances,
        )
    });
    assert_eq!(held, Ok((vec![("search", "docker.io", "library/busybox", Some("1.37.0"))], &[][..], &want)), "`local` keeps its container beside derived instances on {system:?}");
    Ok(())
}

#[rstest]
#[case::default_valkey(&[], Member::Valkey)]
#[case::explicit_redis(&[SelfHosted::Redis], Member::Redis)]
fn portfolio_keeps_its_stream_buckets_cache_and_key_value_store_in_separate_instances(#[case] members: &[SelfHosted], #[case] redis_implementation: Member) -> Result<(), Box<dyn core::error::Error>> {
    let twice = |held: Result<Share, Refusal>| held.map(|shared| Share { replicas: 2, ..shared });
    let portfolio = |key: &str, kind: ShareKind| twice(share("portfolio", key, kind));
    let want = sorted(vec![
        postgres(
            "main-app-portfolio-db",
            twice(holding(portfolio_db(), [homed(private("portfolio", "jobs"), false), homed(backend("uploads"), false), sent(private("portfolio", "events"), true, "portfolio")]))?,
        )?,
        postgres("main-app-portfolio-events", twice(holding(database("portfolio", "events", &[]), [homed(private("portfolio", "events"), true)]))?)?,
        instance("object-storage-app-portfolio-files", ServiceKind::ObjectStorage, Member::Seaweedfs, vec![portfolio("files", ShareKind::Bucket(BucketPolicy::default()))?])?,
        instance(
            "object-storage-app-portfolio-media",
            ServiceKind::ObjectStorage,
            Member::Seaweedfs,
            vec![portfolio("media", ShareKind::Bucket(BucketPolicy { public: true, expire: Some("30d".parse()?), lock: true }))?],
        )?,
        instance("cache-app-portfolio-cache", ServiceKind::Cache, redis_implementation, vec![portfolio("cache", ShareKind::Prefix)?])?,
        instance("key-value-app-portfolio-sessions", ServiceKind::KeyValue, redis_implementation, vec![portfolio("sessions", ShareKind::Prefix)?])?,
        instance("reverse-proxy", ServiceKind::ReverseProxy, Member::Traefik, vec![])?,
    ]);
    let fixture = include_str!("../../../fixtures/definitions/portfolio/document.json");
    let mut declaration = zirbana::decoding::read::<serde_json::Value>(fixture.as_bytes())?;
    let processes = declaration.pointer_mut("/apps/0/processes").and_then(serde_json::Value::as_object_mut).ok_or("portfolio processes")?;
    assert_eq!(processes.insert("publish".to_owned(), serde_json::json!({"entry":["node","dist/publish.js"],"once":true})), None, "portfolio fixture already declares publish");
    let document = crate::fixtures::decode(&declaration.to_string())?;
    let document = Document { local: Local { members: members.to_vec(), ..document.local }, ..document };
    let planned = resolved(&document, Os::Linux).map(|resources| Resources { instances: sorted(resources.instances), ..resources });
    assert_eq!(planned, Ok(alone(want)), "local catalog overrides {members:?}");
    Ok(())
}

// --- [ACCEPTED]

#[rstest]
#[case::process_and_settings(
    r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},
        "needs":{},"settings":{"logLevel":{"setting":"info"},"stripeKey":"secret"},"processes":{"web":{"port":3000}}}]}"#,
    &[]
)]
#[case::local_container_alone(r#"{"schema":"<version>","backend":"studio","local":{"containers":[{"id":"container:search","image":"busybox:1.37.0"}]}}"#, &["container:search"])]
fn nonservice_work_does_not_create_a_catalog_instance(#[case] text: &str, #[case] containers: &[&str]) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let planned = derived(text, Os::Linux)?.map(|resources| (resources.instances, resources.containers.iter().map(|container| container.id.to_string()).collect::<Vec<_>>()));
    assert_eq!(planned, Ok((vec![], containers.iter().map(|id| (*id).to_owned()).collect())), "{text}");
    Ok(())
}

#[rstest]
#[case::private(r#"{"jobs":"queue"}"#, "jobs", "main-app-portfolio-jobs", || private("portfolio", "jobs"))]
#[case::named(INBOX, "inbox", "main-app-portfolio-inbox", || backend("uploads"))]
fn queue_alone_derives_the_postgres_instance_holding_its_database(
    #[case] needs: &str,
    #[case] key: &str,
    #[case] instance_name: &str,
    #[case] name: fn() -> Result<Owner, Refusal>,
) -> Result<(), Failure> {
    let want = alone(vec![postgres(instance_name, holding(database("portfolio", key, &[]), [homed(name(), false)])?)?]);
    assert_eq!(derived(&document(&[app("portfolio", needs)]), Os::Linux)?, Ok(want), "needs: {needs}");
    Ok(())
}

#[rstest]
#[case::named_queue_of_the_longest_name(
    "portfolio",
    &format!(r#"{{"inbox":{{"receive":{{"queue":{{"queue":{{"name":"{}"}}}}}}}}}}"#, "u".repeat(63)),
    Member::Postgres,
    || holding(database("portfolio", "inbox", &[]), [homed(backend(&"u".repeat(63)), false)])
)]
#[case::private_queue_past_pgmqs_47(
    "portfolio",
    &format!(r#"{{"db":{{"postgres":{{}}}},"{}":"queue"}}"#, "q".repeat(70)),
    Member::Postgres,
    || holding(database("portfolio", "db", &[]), [homed(private("portfolio", &"q".repeat(70)), false)])
)]
#[case::database(
    "portfolio",
    &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(47)),
    Member::Postgres,
    || database("portfolio", &"d".repeat(47), &[])
)]
#[case::bucket(
    "portfolio",
    &format!(r#"{{"{}":{{"bucket":{{}}}}}}"#, "f".repeat(53)),
    Member::Seaweedfs,
    || share("portfolio", &"f".repeat(53), ShareKind::Bucket(BucketPolicy { public: false, expire: None, lock: false }))
)]
#[case::received_queue_database(&"p".repeat(51), INBOX, Member::Postgres, || holding(database(&"p".repeat(51), "inbox", &[]), [homed(backend("uploads"), false)]))]
#[case::cache_past_63(
    "portfolio",
    &format!(r#"{{"{}":"cache"}}"#, "c".repeat(60)),
    Member::Valkey,
    || share("portfolio", &"c".repeat(60), ShareKind::Prefix)
)]
#[case::stream_database(
    "portfolio",
    &format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(47)),
    Member::Postgres,
    || holding(database("portfolio", &"s".repeat(47), &[]), [homed(private("portfolio", &"s".repeat(47)), true)])
)]
fn shares_keep_names_within_their_native_limits(#[case] name: &str, #[case] needs: &str, #[case] member: Member, #[case] expected: fn() -> Result<Share, Refusal>) -> Result<(), Failure> {
    let planned = derived(&document(&[app(name, needs)]), Os::Linux)?;
    let shares = planned.map(|resources| {
        resources
            .instances
            .into_iter()
            .flat_map(|instance| {
                let placed = instance.placed;
                instance.shares.into_iter().map(move |share| (placed, share))
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(shares, Ok(vec![(member, expected()?)]), "app `{name}`, needs: {needs}");
    Ok(())
}

#[test]
fn declaration_keeps_extension_pins_and_native_values_on_the_database_share() -> Result<(), Failure> {
    let needs = r#"{"db":{"postgres":{
        "extensions":["timescaledb",{"name":"vector","version":"0.8.7"}],
        "settings":{"jit":false,"statement_timeout":"3s","work_mem":2048},"structure":"./sql"
    }},"audit":{"postgres":{"settings":{"statement_timeout":"11s"}}}}"#;
    let extensions = BTreeSet::from([Extension::from("timescaledb"), Extension::Version { name: "vector".to_owned(), version: "0.8.7".to_owned() }]);
    let settings = BTreeMap::from([("jit".to_owned(), Setting::Boolean(false)), ("statement_timeout".to_owned(), Setting::Text("3s".to_owned())), ("work_mem".to_owned(), Setting::Integer(2048))]);
    let structure = Some(Structure { folder: Folder::try_from(PathBuf::from("apps/portfolio/sql"))?, allow: BTreeSet::new() });
    let db = share("portfolio", "db", ShareKind::Database { extensions, settings, structure, .. })?;
    let audit_settings = BTreeMap::from([("statement_timeout".to_owned(), Setting::Text("11s".to_owned()))]);
    let audit = share("portfolio", "audit", ShareKind::Database { settings: audit_settings, extensions: BTreeSet::new(), structure: None, .. })?;
    let want = alone(vec![postgres("main-app-portfolio-audit", audit)?, postgres("main-app-portfolio-db", db)?]);
    assert_eq!(derived(&document(&[app("portfolio", needs)]), Os::Linux)?, Ok(want));
    Ok(())
}

// --- [REFUSED] -------------------------------------------------------------------------

#[rstest]
#[case::database("portfolio", &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(48)), || private("portfolio", &"d".repeat(48)), 57)]
#[case::bucket("portfolio", &format!(r#"{{"{}":{{"bucket":{{}}}}}}"#, "f".repeat(54)), || private("portfolio", &"f".repeat(54)), 63)]
#[case::received_queue_database(&"p".repeat(52), INBOX, || private(&"p".repeat(52), "inbox"), 57)]
#[case::stream_database("portfolio", &format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(48)), || private("portfolio", &"s".repeat(48)), 57)]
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
