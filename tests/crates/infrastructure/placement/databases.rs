use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use rstest::rstest;
use zirbana::errors::InvalidValue;
use zirbana::hosting::ServiceKind;
use zirbana::names::{Folder, Name};
use zirbana::reference::{Address, Id, Origin};
use zirbana::resource::postgres::{Extension, SchemaRisk, Setting, Structure};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::resources::{Os, Resources, resolved};
use zirbana_placement::services::{DeliveryMode, MessageBinding, NativeNames, Share, ShareKind, resource_name};
use zirbana_project_tests::{assert_refused, checked, decode};

use super::{app, needed};
use crate::Failure;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: impl IntoIterator<Item = String>) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.into_iter().join(",")) }

fn at(address: &str) -> Result<Address, InvalidValue> { address.parse() }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HOMES]

#[test]
fn queue_grants_and_stream_outboxes_follow_their_database_owners() -> Result<(), Failure> {
    fn here<const S: usize>(name: Address, retention: &str, senders: [(Address, usize); S]) -> Result<MessageBinding, InvalidValue> {
        Ok(MessageBinding {
            native_name: resource_name(&name, ServiceKind::Queue),
            name,
            delivery: DeliveryMode::Stored { retention: retention.parse()?, partition: None, size: None, senders: BTreeMap::from(senders) },
        })
    }
    fn there(name: Address, receiver: &str) -> Result<MessageBinding, InvalidValue> {
        Ok(MessageBinding { native_name: resource_name(&name, ServiceKind::Queue), name, delivery: DeliveryMode::Forwarded(Id::try_from(Name::try_new(receiver)?)?) })
    }
    fn database<const Q: usize, const T: usize>(
        owner: Address,
        native_name: &str,
        queues: [Result<MessageBinding, InvalidValue>; Q],
        streams: [Result<MessageBinding, InvalidValue>; T],
    ) -> Result<Share, InvalidValue> {
        let (queues, streams) = (queues.into_iter().collect::<Result<_, _>>()?, streams.into_iter().collect::<Result<_, _>>()?);
        Ok(Share { owner, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams, .. }, native_name: native_name.to_owned(), origin: Origin::Create, replicas: 1 })
    }
    let text = document([
        app(
            "api",
            r#","resources":{"db":{"postgres":{}},"archive":{"postgres":{}},"uploads":{"queue":{"name":"uploads","retention":"3d","database":"db"}},
                "transcoded":{"receive":{"queue":{"name":"transcoded","retention":"1d"},"database":"db"}},"events":{"stream":{"retention":"5d","database":"archive"}}}"#,
        ),
        app(
            "media",
            r#","resources":{"uploads":{"receive":{"queue":{"name":"uploads","retention":"3d"}}},"transcoded":{"queue":{"name":"transcoded","retention":"1d"}},
                "jobs":{"queue":{"retention":"2d"}}}"#,
        ),
        app(
            "billing",
            r#","resources":{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"invoices":{"receive":{"queue":{"name":"invoices"},"database":"ledger"}},
                "imports":{"queue":{"database":"warehouse","retention":"9d"}},"events":{"stream":{"retention":"8d"}}}"#,
        ),
        app("shop", r#","resources":{"db":{"postgres":{}},"invoices":{"queue":{"name":"invoices"}},"events":{"stream":{"retention":"6d"}}}"#),
        app("notify", r#","processes":{"web":{},"worker":{},"prepare":{"run": "release"},"publish":{"run": "release"}},"resources":{"invoices":{"queue":{"name":"invoices"}}}"#),
        app("reports", r#","processes":{"web":{},"worker":{}},"resources":{"invoices":{"queue":{"name":"invoices"}}}"#),
    ]);
    let want = [
        database(at("app:api/database:db")?, "api_db", [here(at("queue:transcoded")?, "1d", [(at("app:media/queue:transcoded")?, 1)]), there(at("queue:uploads")?, "media")], [])?,
        database(at("app:api/database:archive")?, "api_archive", [], [there(at("app:api/stream:events")?, "api")])?,
        database(at("app:api/stream:events")?, "api_events", [], [here(at("app:api/stream:events")?, "5d", [])])?,
        database(at("app:media/queue:uploads")?, "media_uploads", [here(at("queue:uploads")?, "3d", [])], [])?,
        database(at("app:media/queue:jobs")?, "media_jobs", [here(at("app:media/queue:jobs")?, "2d", [])], [])?,
        database(at("app:billing/database:ledger")?, "billing_ledger", [here(at("queue:invoices")?, "7d", [(at("app:notify/queue:invoices")?, 3), (at("app:reports/queue:invoices")?, 2)])], [])?,
        database(at("app:billing/database:warehouse")?, "billing_warehouse", [here(at("app:billing/queue:imports")?, "9d", [])], [])?,
        database(at("app:billing/stream:events")?, "billing_events", [], [here(at("app:billing/stream:events")?, "8d", [])])?,
        database(at("app:shop/database:db")?, "shop_db", [there(at("queue:invoices")?, "billing")], [there(at("app:shop/stream:events")?, "shop")])?,
        database(at("app:shop/stream:events")?, "shop_events", [], [here(at("app:shop/stream:events")?, "6d", [])])?,
    ]
    .map(|share| (ServiceKind::RelationalDatabase, ServiceEngine::Postgres, vec![share]));
    let definition = decode(&text)?;
    let resources = resolved(&definition, Os::Linux, &NativeNames::default()).map_err(PlanError::Refused)?;
    let instances = &resources.instances;
    let got = instances.iter().map(|instance| (instance.category, instance.placed, instance.shares.clone())).sorted().collect::<Vec<_>>();
    assert_eq!(got, want.into_iter().sorted().collect::<Vec<_>>());
    let bindings = Bindings::new(instances);
    let movers = [
        at("queue:uploads")?,
        at("queue:transcoded")?,
        at("queue:invoices")?,
        at("app:api/stream:events")?,
        at("app:billing/stream:events")?,
        at("app:shop/stream:events")?,
        at("app:api/database:archive")?,
    ];
    assert_eq!(
        movers.map(|work| bindings.work_database(&work).map(|(_, share)| share.native_name.as_str())),
        [Some("media_uploads"), Some("api_db"), Some("billing_ledger"), Some("api_events"), Some("billing_events"), Some("shop_events"), None],
    );
    let bound = definition
        .apps
        .iter()
        .flat_map(|app| {
            bindings.resolve(app).map(move |(key, _, outcome)| {
                outcome.map(|binding| {
                    (
                        format!("{}.{key}", app.id.name()),
                        match binding {
                            Binding::Service(service) => service.share.owner.to_string(),
                            Binding::Process(process) => process.to_string(),
                        },
                    )
                })
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let expected = [
        ("api.archive", "app:api/database:archive"),
        ("api.db", "app:api/database:db"),
        ("api.events", "app:api/stream:events"),
        ("api.transcoded", "app:api/database:db"),
        ("api.uploads", "app:api/database:db"),
        ("billing.events", "app:billing/stream:events"),
        ("billing.imports", "app:billing/database:warehouse"),
        ("billing.invoices", "app:billing/database:ledger"),
        ("billing.ledger", "app:billing/database:ledger"),
        ("billing.warehouse", "app:billing/database:warehouse"),
        ("media.jobs", "app:media/queue:jobs"),
        ("media.transcoded", "app:api/database:db"),
        ("media.uploads", "app:media/queue:uploads"),
        ("notify.invoices", "app:billing/database:ledger"),
        ("reports.invoices", "app:billing/database:ledger"),
        ("shop.db", "app:shop/database:db"),
        ("shop.events", "app:shop/stream:events"),
        ("shop.invoices", "app:shop/database:db"),
    ]
    .map(|(request, database)| (request.to_owned(), database.to_owned()));
    assert_eq!(bound.into_iter().counts(), expected.into_iter().counts());
    let scope = definition
        .apps
        .iter()
        .map(|app| {
            let shares = needed(&definition, &resources, app).into_iter().flat_map(|instance| &instance.shares);
            (app.id.name().as_ref(), shares.map(|share| share.native_name.as_str()).sorted_unstable().collect::<Vec<_>>())
        })
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        scope,
        BTreeMap::from([
            ("api", vec!["api_archive", "api_db", "api_events", "media_uploads"]),
            ("billing", vec!["billing_events", "billing_ledger", "billing_warehouse"]),
            ("media", vec!["api_db", "media_jobs", "media_uploads"]),
            ("notify", vec!["billing_ledger"]),
            ("reports", vec!["billing_ledger"]),
            ("shop", vec!["billing_ledger", "shop_db", "shop_events"]),
        ])
    );
    Ok(())
}

// --- [LIMITS]

#[rstest]
#[case::stream_database_past_57(vec![("portfolio".to_owned(), format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(48)))], vec![format!("app:portfolio/stream:{}", "s".repeat(48))])]
#[case::stream_database_of_57(vec![("portfolio".to_owned(), format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(47)))], vec![])]
#[case::sender_role_past_63(
    vec![
        ("media".to_owned(), r#"{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"name":"uploads"}}}}"#.to_owned()),
        ("m".repeat(56), r#"{"uploads":{"queue":{"name":"uploads"}}}"#.to_owned()),
    ],
    vec![format!("app:{}/queue:uploads", "m".repeat(56))]
)]
#[case::sender_role_of_63(
    vec![
        ("media".to_owned(), r#"{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"name":"uploads"}}}}"#.to_owned()),
        ("m".repeat(55), r#"{"uploads":{"queue":{"name":"uploads"}}}"#.to_owned()),
    ],
    vec![]
)]
#[case::receiver_holding_a_database_past_63(
    vec![("media".to_owned(), format!(r#"{{"db":{{"postgres":{{}}}},"{}":{{"receive":{{"queue":{{"name":"uploads"}}}}}}}}"#, "i".repeat(60)))],
    vec![]
)]
#[case::sender_holding_a_database_past_63(
    vec![
        ("media".to_owned(), r#"{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"name":"uploads"}}}}"#.to_owned()),
        ("api".to_owned(), format!(r#"{{"db":{{"postgres":{{}}}},"{}":{{"queue":{{"name":"uploads"}}}}}}"#, "u".repeat(60))),
    ],
    vec![]
)]
fn name_past_the_limit_of_its_database_or_its_role_is_refused(#[case] apps: Vec<(String, String)>, #[case] refused: Vec<String>) -> Result<(), Failure> {
    let want = refused.iter().map(|address| format!("`{address}`")).collect::<Vec<_>>();
    let text = document(apps.iter().map(|(name, resources)| app(name, &format!(r#","resources":{resources}"#))));
    let outcome = checked(&text)?.and_then(|document| resolved(&document, Os::Linux, &NativeNames::default()));
    assert_refused(outcome, &want.iter().map(String::as_str).collect::<Vec<_>>(), "PostgreSQL database and sender role limits");
    Ok(())
}

// --- [STRUCTURES]

#[rstest]
#[case::node_package(r#"{"node":{"path":"./apps/portfolio"}}"#, r#","structure":"./sql""#, vec![], Some(("apps/portfolio/sql", vec![], "3s")))]
#[case::python_project_under_the_fields_form(
    r#"{"python":{"path":"./services/billing"}}"#,
    r#","structure":{"folder":"./db/schema","allow":["alter-column-type"],"lockTimeout":"10s"}"#,
    vec![],
    Some(("services/billing/db/schema", vec![SchemaRisk::AlterColumnType], "10s"))
)]
#[case::dotnet_project_from_its_project_files_folder(r#"{"dotnet":{"path":"./apps/api/Api.csproj"}}"#, r#","structure":"./sql""#, vec![], Some(("apps/api/sql", vec![], "3s")))]
#[case::image_from_the_definitions_folder(
    r#"{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}"#,
    r#","structure":"./db/legacy""#,
    vec![],
    Some(("./db/legacy", vec![], "3s"))
)]
#[case::pinned_and_unpinned_extensions_without_structure(
    r#"{"node":{"path":"./apps/portfolio"}}"#,
    r#","extensions":["pg_trgm",{"name":"vector","version":"1.0.0"}]"#,
    vec![Extension::Name("pg_trgm".to_owned()), Extension::Version { name: "vector".to_owned(), version: "1.0.0".to_owned() }],
    None
)]
fn database_structure_resolves_from_its_app_or_definition_and_keeps_settings(
    #[case] source: &str,
    #[case] postgres: &str,
    #[case] extensions: Vec<Extension>,
    #[case] structure: Option<(&str, Vec<SchemaRisk>, &str)>,
) -> Result<(), Failure> {
    let text = document([format!(r#"{{"id":"app:portfolio","source":{source},"resources":{{"db":{{"postgres":{{"settings":{{"statement_timeout":"3s","jit":false}}{postgres}}}}}}}}}"#)]);
    let structure = structure
        .map(|(folder, allow, lock_timeout)| Ok::<_, Failure>(Structure { folder: Folder::try_from(PathBuf::from(folder))?, allow: allow.into_iter().collect(), lock_timeout: lock_timeout.parse()? }));
    let structure = structure.transpose()?;
    let settings = BTreeMap::from([("statement_timeout".to_owned(), Setting::Text("3s".to_owned())), ("jit".to_owned(), Setting::Boolean(false))]);
    let kind = ShareKind::Database { extensions: extensions.into_iter().collect(), settings, structure, .. };
    let want = Share { owner: at("app:portfolio/database:db")?, kind, native_name: "portfolio_db".to_owned(), origin: Origin::Create, replicas: 1 };
    let definition = decode(&text)?;
    let Resources { instances, .. } = resolved(&definition, Os::Linux, &NativeNames::default()).map_err(PlanError::Refused)?;
    assert_eq!(instances.into_iter().flat_map(|instance| instance.shares).collect::<Vec<_>>(), vec![want], "{text}");
    Ok(())
}
