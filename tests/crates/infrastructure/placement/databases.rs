use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use rstest::rstest;
use zirbana::errors::InvalidValue;
use zirbana::hosting::ServiceKind;
use zirbana::names::{Folder, Name};
use zirbana::reference::{Id, Owner};
use zirbana::resource::postgres::{Extension, SchemaRisk, Setting, Structure};
use zirbana_placement::PlanError;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::connection::{Binding, Bindings};
use zirbana_placement::resources::{Os, Resources, resolved};
use zirbana_placement::services::{DeliveryMode, MessageBinding, Share, ShareKind};
use zirbana_project_tests::{assert_refused, checked, decode};

use super::{app, needed};
use crate::Failure;

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: impl IntoIterator<Item = String>) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.into_iter().join(",")) }

fn of(app: &str, key: &str) -> Result<Owner, InvalidValue> { Ok(Owner::App { app: format!("app:{app}").parse()?, key: key.parse()? }) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [HOMES]

#[test]
fn queue_grants_and_stream_outboxes_follow_their_database_owners() -> Result<(), Failure> {
    fn named(name: &str) -> Result<Owner, InvalidValue> { Ok(Owner::Backend { name: Name::try_new(name)? }) }
    fn here<const S: usize>(name: Owner, retention: &str, senders: [(Owner, usize); S]) -> Result<MessageBinding, InvalidValue> {
        Ok(MessageBinding { name, delivery: DeliveryMode::Stored { retention: retention.parse()?, partition: None, size: None, senders: BTreeMap::from(senders) } })
    }
    fn there(name: Owner, receiver: &str) -> Result<MessageBinding, InvalidValue> { Ok(MessageBinding { name, delivery: DeliveryMode::Forwarded(Id::try_from(Name::try_new(receiver)?)?) }) }
    fn database<const Q: usize, const T: usize>(
        owner: Owner,
        native_name: &str,
        queues: [Result<MessageBinding, InvalidValue>; Q],
        streams: [Result<MessageBinding, InvalidValue>; T],
    ) -> Result<Share, InvalidValue> {
        let (queues, streams) = (queues.into_iter().collect::<Result<_, _>>()?, streams.into_iter().collect::<Result<_, _>>()?);
        Ok(Share { owner, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams, .. }, native_name: native_name.to_owned(), replicas: 1 })
    }
    let text = document([
        app(
            "api",
            r#","resources":{"db":{"postgres":{}},"archive":{"postgres":{}},"uploads":{"queue":{"name":"uploads","retention":"3d","from":"db"}},
                "transcoded":{"receive":{"queue":{"queue":{"name":"transcoded","retention":"1d"}},"database":"db"}},"events":{"stream":{"retention":"5d","from":"archive"}}}"#,
        ),
        app(
            "media",
            r#","resources":{"uploads":{"receive":{"queue":{"queue":{"name":"uploads","retention":"3d"}}}},"transcoded":{"queue":{"name":"transcoded","retention":"1d"}},
                "jobs":{"queue":{"retention":"2d"}}}"#,
        ),
        app(
            "billing",
            r#","resources":{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"invoices":{"receive":{"queue":{"queue":{"name":"invoices"}},"database":"ledger"}},
                "imports":{"queue":{"database":"warehouse","retention":"9d"}},"events":{"stream":{"retention":"8d"}}}"#,
        ),
        app("shop", r#","resources":{"db":{"postgres":{}},"invoices":{"queue":{"name":"invoices"}},"events":{"stream":{"retention":"6d"}}}"#),
        app("notify", r#","processes":{"web":{},"worker":{},"prepare":{"once":true},"publish":{"once":true}},"resources":{"invoices":{"queue":{"name":"invoices"}}}"#),
        app("reports", r#","processes":{"web":{},"worker":{}},"resources":{"invoices":{"queue":{"name":"invoices"}}}"#),
    ]);
    let want = [
        database(of("api", "db")?, "api_db", [here(named("transcoded")?, "1d", [(of("media", "transcoded")?, 1)]), there(named("uploads")?, "media")], [])?,
        database(of("api", "archive")?, "api_archive", [], [there(of("api", "events")?, "api")])?,
        database(of("api", "events")?, "api_events", [], [here(of("api", "events")?, "5d", [])])?,
        database(of("media", "uploads")?, "media_uploads", [here(named("uploads")?, "3d", [])], [])?,
        database(of("media", "jobs")?, "media_jobs", [here(of("media", "jobs")?, "2d", [])], [])?,
        database(of("billing", "ledger")?, "billing_ledger", [here(named("invoices")?, "7d", [(of("notify", "invoices")?, 3), (of("reports", "invoices")?, 2)])], [])?,
        database(of("billing", "warehouse")?, "billing_warehouse", [here(of("billing", "imports")?, "9d", [])], [])?,
        database(of("billing", "events")?, "billing_events", [], [here(of("billing", "events")?, "8d", [])])?,
        database(of("shop", "db")?, "shop_db", [there(named("invoices")?, "billing")], [there(of("shop", "events")?, "shop")])?,
        database(of("shop", "events")?, "shop_events", [], [here(of("shop", "events")?, "6d", [])])?,
    ]
    .map(|share| (ServiceKind::RelationalDatabase, ServiceEngine::Postgres, vec![share]));
    let definition = decode(&text)?;
    let resources = resolved(&definition, Os::Linux).map_err(PlanError::Refused)?;
    let instances = &resources.instances;
    let got = instances.iter().map(|instance| (instance.category, instance.placed, instance.shares.clone())).sorted().collect::<Vec<_>>();
    assert_eq!(got, want.into_iter().sorted().collect::<Vec<_>>());
    let bindings = Bindings::new(instances);
    let movers = [named("uploads")?, named("transcoded")?, named("invoices")?, of("api", "events")?, of("billing", "events")?, of("shop", "events")?, of("api", "archive")?];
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
        ("api.archive", "api.archive"),
        ("api.db", "api.db"),
        ("api.events", "api.events"),
        ("api.transcoded", "api.db"),
        ("api.uploads", "api.db"),
        ("billing.events", "billing.events"),
        ("billing.imports", "billing.warehouse"),
        ("billing.invoices", "billing.ledger"),
        ("billing.ledger", "billing.ledger"),
        ("billing.warehouse", "billing.warehouse"),
        ("media.jobs", "media.jobs"),
        ("media.transcoded", "api.db"),
        ("media.uploads", "media.uploads"),
        ("notify.invoices", "billing.ledger"),
        ("reports.invoices", "billing.ledger"),
        ("shop.db", "shop.db"),
        ("shop.events", "shop.events"),
        ("shop.invoices", "shop.db"),
    ]
    .map(|(request, database)| (request.to_owned(), database.to_owned()));
    assert_eq!(bound.into_iter().counts(), expected.into_iter().counts());
    let scope = definition
        .apps
        .iter()
        .map(|app| {
            let present = needed(&definition, &resources, app)?;
            Ok((app.id.name().as_ref(), present.into_iter().flat_map(|instance| &instance.shares).map(|share| share.native_name.as_str()).sorted_unstable().collect::<Vec<_>>()))
        })
        .collect::<Result<BTreeMap<_, _>, PlanError>>()?;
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
#[case::stream_database_past_57(vec![("portfolio".to_owned(), format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(48)))], vec![("portfolio".to_owned(), "s".repeat(48))])]
#[case::stream_database_of_57(vec![("portfolio".to_owned(), format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(47)))], vec![])]
#[case::sender_role_past_63(
    vec![
        ("media".to_owned(), r#"{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#.to_owned()),
        ("m".repeat(56), r#"{"uploads":{"queue":{"name":"uploads"}}}"#.to_owned()),
    ],
    vec![("m".repeat(56), "uploads".to_owned())]
)]
#[case::sender_role_of_63(
    vec![
        ("media".to_owned(), r#"{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#.to_owned()),
        ("m".repeat(55), r#"{"uploads":{"queue":{"name":"uploads"}}}"#.to_owned()),
    ],
    vec![]
)]
#[case::receiver_holding_a_database_past_63(
    vec![("media".to_owned(), format!(r#"{{"db":{{"postgres":{{}}}},"{}":{{"receive":{{"queue":{{"queue":{{"name":"uploads"}}}}}}}}}}"#, "i".repeat(60)))],
    vec![]
)]
#[case::sender_holding_a_database_past_63(
    vec![
        ("media".to_owned(), r#"{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#.to_owned()),
        ("api".to_owned(), format!(r#"{{"db":{{"postgres":{{}}}},"{}":{{"queue":{{"name":"uploads"}}}}}}"#, "u".repeat(60))),
    ],
    vec![]
)]
fn name_past_the_limit_of_its_database_or_its_role_is_refused(#[case] apps: Vec<(String, String)>, #[case] refused: Vec<(String, String)>) -> Result<(), Failure> {
    let want = refused.iter().map(|(app, key)| format!("`{app}.{key}`")).collect::<Vec<_>>();
    let text = document(apps.iter().map(|(name, resources)| app(name, &format!(r#","resources":{resources}"#))));
    let outcome = checked(&text)?.and_then(|document| resolved(&document, Os::Linux));
    assert_refused(outcome, &want.iter().map(String::as_str).collect::<Vec<_>>(), "PostgreSQL database and sender role limits");
    Ok(())
}

// --- [STRUCTURES]

#[rstest]
#[case::node_package(r#"{"node":{"folder":"./apps/portfolio"}}"#, r#","structure":"./sql""#, vec![], Some(("apps/portfolio/sql", vec![], "3s")))]
#[case::python_project_under_the_fields_form(
    r#"{"python":{"folder":"./services/billing"}}"#,
    r#","structure":{"folder":"./db/schema","allow":["alter-column-type"],"lockTimeout":"10s"}"#,
    vec![],
    Some(("services/billing/db/schema", vec![SchemaRisk::AlterColumnType], "10s"))
)]
#[case::dotnet_project_from_its_project_files_folder(r#"{"dotnet":{"project":"./apps/api/Api.csproj"}}"#, r#","structure":"./sql""#, vec![], Some(("apps/api/sql", vec![], "3s")))]
#[case::image_from_the_definitions_folder(
    r#"{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}"#,
    r#","structure":"./db/legacy""#,
    vec![],
    Some(("./db/legacy", vec![], "3s"))
)]
#[case::pinned_and_unpinned_extensions_without_structure(
    r#"{"node":{"folder":"./apps/portfolio"}}"#,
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
    let want = Share { owner: of("portfolio", "db")?, kind, native_name: "portfolio_db".to_owned(), replicas: 1 };
    let definition = decode(&text)?;
    let Resources { instances, .. } = resolved(&definition, Os::Linux).map_err(PlanError::Refused)?;
    assert_eq!(instances.into_iter().flat_map(|instance| instance.shares).collect::<Vec<_>>(), vec![want], "{text}");
    Ok(())
}
