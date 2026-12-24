use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana::environment::Local;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::hosting::{SelfHostedService, ServiceKind};
use zirbana::names::{Folder, Name};
use zirbana::project::Document;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Id};
use zirbana::resource::postgres::{Extension, SchemaRisk, Setting, Structure};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::resources::{Os, Resources, resolved};
use zirbana_placement::services::{BucketPolicy, DeliveryMode, Instance, InstanceIdentity, MessageBinding, NativeNames, Share, ShareKind, resource_name};
use zirbana_project_tests::{assert_refused, checked, decode};

// --- [VALUES] --------------------------------------------------------------------------

const INBOX: &str = r#"{"inbox":{"receive":{"queue":{"name":"uploads"}}}}"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] InvalidValue),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: &[String]) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(",")) }

fn app(name: &str, resources: &str) -> String { format!(r#"{{"id":"app:{name}","source":{{"node":{{"path":"./apps/{name}"}}}},"resources":{resources}}}"#) }

fn derived(text: &str, system: Os) -> Result<Result<Resources, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    let planned = checked(text).map(|checked| checked.and_then(|document| resolved(&document, system, &NativeNames::default())));
    planned.map(|held| held.map(|Resources { containers, daemons, instances }| Resources { containers, daemons, instances: sorted(instances) }))
}

const fn alone(instances: Vec<Instance>) -> Resources { Resources { containers: Vec::new(), daemons: Vec::new(), instances } }

fn sorted(mut instances: Vec<Instance>) -> Vec<Instance> {
    instances.iter_mut().for_each(|instance| instance.shares.sort());
    instances.sort_by(|left, right| left.name().cmp(right.name()));
    instances
}

fn instance(name: &str, category: ServiceKind, placed: ServiceEngine, shares: Vec<Share>) -> Result<Instance, InvalidValue> {
    Ok(Instance { identity: InstanceIdentity::Derived(Name::try_new(name)?), category, placed, shares })
}

fn postgres(name: &str, share: Share) -> Result<Instance, InvalidValue> { instance(name, ServiceKind::RelationalDatabase, ServiceEngine::Postgres, vec![share]) }

fn at(address: &str) -> Result<Address, InvalidValue> { address.parse() }

fn share(app: &str, request: &str, kind: ShareKind) -> Result<Share, InvalidValue> {
    let dot = match kind {
        ShareKind::Bucket(_) => '-',
        ShareKind::Database { .. } | ShareKind::Prefix | ShareKind::Identity(_) => '_',
    };
    let key = request.split_once(':').map_or(request, |(_, key)| key);
    Ok(Share { owner: at(&format!("app:{app}/{request}"))?, kind, native_name: format!("{app}{dot}{key}").to_lowercase(), replicas: 1 })
}

fn database(app: &str, request: &str, extensions: &[Extension]) -> Result<Share, InvalidValue> {
    share(app, request, ShareKind::Database { extensions: extensions.iter().cloned().collect(), structure: None, .. })
}

fn holding(held: Result<Share, InvalidValue>, rows: impl IntoIterator<Item = Result<(bool, MessageBinding), InvalidValue>>) -> Result<Share, InvalidValue> {
    let (Share { owner, kind, native_name, replicas }, rows) = (held?, rows.into_iter().collect::<Result<Vec<_>, _>>()?);
    let (streams, queues) = rows.into_iter().partition::<Vec<_>, _>(|(stream, _)| *stream);
    let set = |split: Vec<(bool, MessageBinding)>| split.into_iter().map(|(_, work)| work).collect::<BTreeSet<_>>();
    let kind = match kind {
        ShareKind::Database { extensions, settings, structure, .. } => ShareKind::Database { extensions, settings, structure, queues: set(queues), streams: set(streams), .. },
        other @ (ShareKind::Bucket(_) | ShareKind::Prefix | ShareKind::Identity(_)) => other,
    };
    Ok(Share { owner, kind, native_name, replicas })
}

fn homed(name: Result<Address, InvalidValue>, stream: bool) -> Result<(bool, MessageBinding), InvalidValue> {
    let name = name?;
    Ok((
        stream,
        MessageBinding {
            native_name: resource_name(&name, ServiceKind::Queue),
            name,
            delivery: DeliveryMode::Stored { retention: Duration::from_secs(const { NonZero::new(604_800).unwrap() }), partition: None, size: None, senders: BTreeMap::new() },
        },
    ))
}

fn sent(name: Result<Address, InvalidValue>, stream: bool, receiver: &str) -> Result<(bool, MessageBinding), InvalidValue> {
    let name = name?;
    Ok((stream, MessageBinding { native_name: resource_name(&name, ServiceKind::Queue), name, delivery: DeliveryMode::Forwarded(Id::try_from(Name::try_new(receiver)?)?) }))
}

fn portfolio_db() -> Result<Share, InvalidValue> {
    let structure = Structure { folder: Folder::try_from(PathBuf::from("apps/portfolio/sql"))?, allow: BTreeSet::from([SchemaRisk::DropColumn]), lock_timeout: "3s".parse()? };
    share("portfolio", "database:db", ShareKind::Database { extensions: BTreeSet::from([Extension::from("vector")]), structure: Some(structure), .. })
}

#[rstest]
fn bare_document_derives_one_postgres_instance_holding_its_database(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let want = alone(vec![postgres("main-app-portfolio-db", database("portfolio", "database:db", &[])?)?]);
    assert_eq!(derived(include_str!("../../../fixtures/definitions/resources-bare/document.json"), system)?, Ok(want), "the bare fixture on {system:?}");
    Ok(())
}

#[rstest]
fn full_document_resolves_separate_instances_and_preserves_work_homes(#[values(Os::Macos, Os::Linux)] system: Os) -> Result<(), Failure> {
    let want = sorted(vec![
        postgres(
            "main-app-portfolio-db",
            holding(portfolio_db(), [homed(at("app:portfolio/queue:jobs"), false), sent(at("queue:uploads"), false, "resize"), sent(at("app:portfolio/stream:events"), true, "portfolio")])?,
        )?,
        postgres("main-app-portfolio-events", holding(database("portfolio", "stream:events", &[]), [homed(at("app:portfolio/stream:events"), true)])?)?,
        postgres("main-app-resize-db", holding(database("resize", "database:db", &[Extension::from("pg_partman"), Extension::from("postgis")]), [homed(at("queue:uploads"), false)])?)?,
        instance("object-storage-app-portfolio-files", ServiceKind::ObjectStorage, ServiceEngine::Seaweedfs, vec![share("portfolio", "bucket:files", ShareKind::Bucket(BucketPolicy::default()))?])?,
        instance("object-storage-app-resize-thumbs", ServiceKind::ObjectStorage, ServiceEngine::Seaweedfs, vec![share("resize", "bucket:thumbs", ShareKind::Bucket(BucketPolicy::default()))?])?,
        instance("cache-app-portfolio-cache", ServiceKind::Cache, ServiceEngine::Valkey, vec![share("portfolio", "cache:cache", ShareKind::Prefix)?])?,
        instance("cache-app-resize-cache", ServiceKind::Cache, ServiceEngine::Valkey, vec![share("resize", "cache:cache", ShareKind::Prefix)?])?,
        instance("reverse-proxy", ServiceKind::ReverseProxy, ServiceEngine::Traefik, vec![])?,
    ]);
    let planned = derived(include_str!("../../../fixtures/definitions/resources-full/document.json"), system)?;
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
#[case::default_valkey(&[], ServiceEngine::Valkey)]
#[case::explicit_redis(&[SelfHostedService::Redis], ServiceEngine::Redis)]
fn portfolio_keeps_its_stream_buckets_cache_and_key_value_store_in_separate_instances(
    #[case] members: &[SelfHostedService],
    #[case] redis_implementation: ServiceEngine,
) -> Result<(), Box<dyn core::error::Error>> {
    let twice = |held: Result<Share, InvalidValue>| held.map(|shared| Share { replicas: 2, ..shared });
    let portfolio = |key: &str, kind: ShareKind| twice(share("portfolio", key, kind));
    let want = sorted(vec![
        postgres(
            "main-app-portfolio-db",
            twice(holding(portfolio_db(), [homed(at("app:portfolio/queue:jobs"), false), homed(at("queue:uploads"), false), sent(at("app:portfolio/stream:events"), true, "portfolio")]))?,
        )?,
        postgres("main-app-portfolio-events", twice(holding(database("portfolio", "stream:events", &[]), [homed(at("app:portfolio/stream:events"), true)]))?)?,
        instance("object-storage-app-portfolio-files", ServiceKind::ObjectStorage, ServiceEngine::Seaweedfs, vec![portfolio("bucket:files", ShareKind::Bucket(BucketPolicy::default()))?])?,
        instance(
            "object-storage-app-portfolio-media",
            ServiceKind::ObjectStorage,
            ServiceEngine::Seaweedfs,
            vec![portfolio("bucket:media", ShareKind::Bucket(BucketPolicy { public: true, expire: Some("30d".parse()?), lock: true }))?],
        )?,
        instance("cache-app-portfolio-cache", ServiceKind::Cache, redis_implementation, vec![portfolio("cache:cache", ShareKind::Prefix)?])?,
        instance("key-value-app-portfolio-sessions", ServiceKind::KeyValue, redis_implementation, vec![portfolio("kv:sessions", ShareKind::Prefix)?])?,
        instance("reverse-proxy", ServiceKind::ReverseProxy, ServiceEngine::Traefik, vec![])?,
    ]);
    let fixture = include_str!("../../../fixtures/definitions/portfolio/document.json");
    let mut declaration = zirbana::decoding::read::<serde_json::Value>(fixture.as_bytes())?;
    let processes = declaration.pointer_mut("/apps/0/processes").and_then(serde_json::Value::as_object_mut).ok_or("portfolio processes")?;
    assert_eq!(processes.insert("publish".to_owned(), serde_json::json!({"entry":["node","dist/publish.js"],"run": "release"})), None, "portfolio fixture already declares publish");
    let document = decode(&declaration.to_string())?;
    let document = Document { local: Local { self_hosted: members.to_vec(), ..document.local }, ..document };
    let planned = resolved(&document, Os::Linux, &NativeNames::default()).map(|resources| Resources { instances: sorted(resources.instances), ..resources });
    assert_eq!(planned, Ok(alone(want)), "local catalog overrides {members:?}");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ACCEPTED]

#[rstest]
#[case::process_and_settings(
    r#"{"schema":"<version>","backend":"studio","apps":[{"id":"app:portfolio","source":{"node":{"path":"./apps/portfolio"}},
        "resources":{},"settings":{"logLevel":"info","stripeKey":{"secret":{}}},"processes":{"web":{"port":3000}}}]}"#,
    &[]
)]
#[case::local_container_alone(r#"{"schema":"<version>","backend":"studio","local":{"containers":[{"id":"container:search","image":"busybox:1.37.0"}]}}"#, &["container:search"])]
fn nonservice_work_does_not_create_a_catalog_instance(#[case] text: &str, #[case] containers: &[&str]) -> Result<(), serde_path_to_error::Error<serde_json::Error>> {
    let planned = derived(text, Os::Linux)?.map(|resources| (resources.instances, resources.containers.iter().map(|container| container.id.to_string()).collect::<Vec<_>>()));
    assert_eq!(planned, Ok((vec![], containers.iter().map(|id| (*id).to_owned()).collect())), "{text}");
    Ok(())
}

#[rstest]
#[case::private(r#"{"jobs": { "queue": {} }}"#, "jobs", "main-app-portfolio-jobs", || at("app:portfolio/queue:jobs"))]
#[case::named(INBOX, "inbox", "main-app-portfolio-inbox", || at("queue:uploads"))]
fn queue_alone_derives_the_postgres_instance_holding_its_database(
    #[case] resources: &str,
    #[case] key: &str,
    #[case] instance_name: &str,
    #[case] name: fn() -> Result<Address, InvalidValue>,
) -> Result<(), Failure> {
    let want = alone(vec![postgres(instance_name, holding(database("portfolio", &format!("queue:{key}"), &[]), [homed(name(), false)])?)?]);
    assert_eq!(derived(&document(&[app("portfolio", resources)]), Os::Linux)?, Ok(want), "resources: {resources}");
    Ok(())
}

#[rstest]
#[case::named_queue_of_the_longest_name(
    "portfolio",
    &format!(r#"{{"inbox":{{"receive":{{"queue":{{"name":"{}"}}}}}}}}"#, "u".repeat(63)),
    ServiceEngine::Postgres,
    || holding(database("portfolio", "queue:inbox", &[]), [homed(at(&format!("queue:{}", "u".repeat(63))), false)])
)]
#[case::private_queue_past_pgmqs_47(
    "portfolio",
    &format!(r#"{{"db":{{"postgres":{{}}}},"{}":{{"queue":{{}}}}}}"#, "q".repeat(70)),
    ServiceEngine::Postgres,
    || holding(database("portfolio", "database:db", &[]), [homed(at(&format!("app:portfolio/queue:{}", "q".repeat(70))), false)])
)]
#[case::database(
    "portfolio",
    &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(47)),
    ServiceEngine::Postgres,
    || database("portfolio", &format!("database:{}", "d".repeat(47)), &[])
)]
#[case::bucket(
    "portfolio",
    &format!(r#"{{"{}":{{"bucket":{{}}}}}}"#, "f".repeat(53)),
    ServiceEngine::Seaweedfs,
    || share("portfolio", &format!("bucket:{}", "f".repeat(53)), ShareKind::Bucket(BucketPolicy { public: false, expire: None, lock: false }))
)]
#[case::received_queue_database(&"p".repeat(51), INBOX, ServiceEngine::Postgres, || holding(database(&"p".repeat(51), "queue:inbox", &[]), [homed(at("queue:uploads"), false)]))]
#[case::cache_past_63(
    "portfolio",
    &format!(r#"{{"{}":{{"cache":{{}}}}}}"#, "c".repeat(60)),
    ServiceEngine::Valkey,
    || share("portfolio", &format!("cache:{}", "c".repeat(60)), ShareKind::Prefix)
)]
#[case::stream_database(
    "portfolio",
    &format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(47)),
    ServiceEngine::Postgres,
    || holding(database("portfolio", &format!("stream:{}", "s".repeat(47)), &[]), [homed(at(&format!("app:portfolio/stream:{}", "s".repeat(47))), true)])
)]
fn shares_keep_names_within_their_native_limits(
    #[case] name: &str,
    #[case] resources: &str,
    #[case] engine: ServiceEngine,
    #[case] expected: fn() -> Result<Share, InvalidValue>,
) -> Result<(), Failure> {
    let planned = derived(&document(&[app(name, resources)]), Os::Linux)?;
    let shares = planned.map(|allocated| {
        allocated
            .instances
            .into_iter()
            .flat_map(|instance| {
                let placed = instance.placed;
                instance.shares.into_iter().map(move |share| (placed, share))
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(shares, Ok(vec![(engine, expected()?)]), "app `{name}`, resources: {resources}");
    Ok(())
}

#[test]
fn declaration_keeps_extension_pins_and_native_values_on_the_database_share() -> Result<(), Failure> {
    let resources = r#"{"db":{"postgres":{
        "extensions":["timescaledb",{"name":"vector","version":"0.8.7"}],
        "settings":{"jit":false,"statement_timeout":"3s","work_mem":2048},"structure":"./sql"
    }},"audit":{"postgres":{"settings":{"statement_timeout":"11s"}}}}"#;
    let extensions = BTreeSet::from([Extension::from("timescaledb"), Extension::Version { name: "vector".to_owned(), version: "0.8.7".to_owned() }]);
    let settings = BTreeMap::from([("jit".to_owned(), Setting::Boolean(false)), ("statement_timeout".to_owned(), Setting::Text("3s".to_owned())), ("work_mem".to_owned(), Setting::Integer(2048))]);
    let structure = Some(Structure { folder: Folder::try_from(PathBuf::from("apps/portfolio/sql"))?, allow: BTreeSet::new(), lock_timeout: "3s".parse()? });
    let db = share("portfolio", "database:db", ShareKind::Database { extensions, settings, structure, .. })?;
    let audit_settings = BTreeMap::from([("statement_timeout".to_owned(), Setting::Text("11s".to_owned()))]);
    let audit = share("portfolio", "database:audit", ShareKind::Database { settings: audit_settings, extensions: BTreeSet::new(), structure: None, .. })?;
    let want = alone(vec![postgres("main-app-portfolio-audit", audit)?, postgres("main-app-portfolio-db", db)?]);
    assert_eq!(derived(&document(&[app("portfolio", resources)]), Os::Linux)?, Ok(want));
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::database("portfolio", &format!(r#"{{"{}":{{"postgres":{{}}}}}}"#, "d".repeat(48)), &format!("database:{}", "d".repeat(48)))]
#[case::bucket("portfolio", &format!(r#"{{"{}":{{"bucket":{{}}}}}}"#, "f".repeat(54)), &format!("bucket:{}", "f".repeat(54)))]
#[case::received_queue_database(&"p".repeat(52), INBOX, "queue:inbox")]
#[case::stream_database("portfolio", &format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(48)), &format!("stream:{}", "s".repeat(48)))]
fn share_whose_name_runs_one_past_its_members_limit_is_refused_by_its_owner(#[case] name: &str, #[case] resources: &str, #[case] request: &str) -> Result<(), Failure> {
    assert_refused(derived(&document(&[app(name, resources)]), Os::Linux)?, &[&format!("`app:{name}/{request}`")], resources);
    Ok(())
}
