use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use itertools::Itertools;
use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::catalog::Member;
use zirbana_document::catalog::postgres::{Extension, SchemaRisk, Setting, Structure};
use zirbana_document::category::Category;
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::host::Os;
use zirbana_document::identity::{Id, Owner};
use zirbana_document::names::{Folder, Name};
use zirbana_plan::connection::{Binding, Bindings};
use zirbana_plan::resources::{Resources, resolved};
use zirbana_plan::services::{Home, Share, ShareKind, Work};

use super::{Failure, app};
use crate::document::{assert_refusals, checked, decode};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: impl IntoIterator<Item = String>) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.into_iter().join(",")) }

fn planned(text: &str) -> Result<Result<Resources, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| resolved(&document, Os::Linux)))
}

fn of(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: format!("app:{app}").parse()?, key: key.parse()? }) }

// --- [HOMES] ---------------------------------------------------------------------------

#[test]
fn queue_grants_and_stream_outboxes_follow_their_database_owners() -> Result<(), Failure> {
    fn named(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }
    fn here<const S: usize>(name: Owner, retention: &str, senders: [(Owner, usize); S]) -> Result<Work, Refusal> {
        Ok(Work { name, home: Home::Here { retention: retention.parse()?, senders: BTreeMap::from(senders) } })
    }
    fn there(name: Owner, receiver: &str) -> Result<Work, Refusal> { Ok(Work { name, home: Home::There(Id::try_from(Name::try_new(receiver)?)?) }) }
    fn database<const Q: usize, const T: usize>(owner: Owner, spelling: &str, queues: [Result<Work, Refusal>; Q], streams: [Result<Work, Refusal>; T]) -> Result<Share, Refusal> {
        let (queues, streams) = (queues.into_iter().collect::<Result<_, _>>()?, streams.into_iter().collect::<Result<_, _>>()?);
        Ok(Share { owner, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams, .. }, spelling: spelling.to_owned(), replicas: 1 })
    }
    let text = document([
        app(
            "api",
            r#","needs":{"db":{"postgres":{}},"archive":{"postgres":{}},"uploads":{"queue":{"name":"uploads","retention":"3d","from":"db"}},
                "transcoded":{"receive":{"queue":{"queue":{"name":"transcoded","retention":"1d"}},"database":"db"}},"events":{"stream":{"retention":"5d","from":"archive"}}}"#,
        ),
        app(
            "media",
            r#","needs":{"uploads":{"receive":{"queue":{"queue":{"name":"uploads","retention":"3d"}}}},"transcoded":{"queue":{"name":"transcoded","retention":"1d"}},
                "jobs":{"queue":{"retention":"2d"}}}"#,
        ),
        app(
            "billing",
            r#","needs":{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"invoices":{"receive":{"queue":{"queue":{"name":"invoices"}},"database":"ledger"}},
                "imports":{"queue":{"database":"warehouse","retention":"9d"}},"events":{"stream":{"retention":"8d"}}}"#,
        ),
        app("shop", r#","needs":{"db":{"postgres":{}},"invoices":{"queue":{"name":"invoices"}},"events":{"stream":{"retention":"6d"}}}"#),
        app("notify", r#","processes":{"web":{},"worker":{},"prepare":{"once":true},"publish":{"once":true}},"needs":{"invoices":{"queue":{"name":"invoices"}}}"#),
        app("reports", r#","processes":{"web":{},"worker":{}},"needs":{"invoices":{"queue":{"name":"invoices"}}}"#),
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
    .map(|share| (Category::RelationalDatabase, Member::Postgres, vec![share]));
    let definition = decode(&text)?;
    let Resources { instances, .. } = resolved(&definition, Os::Linux).map_err(Failure::Declaration)?;
    let got = instances.iter().map(|instance| (instance.category, instance.placed, instance.shares.clone())).sorted().collect::<Vec<_>>();
    assert_eq!(got, want.into_iter().sorted().collect::<Vec<_>>());
    let bindings = Bindings::new(&instances);
    let movers = [named("uploads")?, named("transcoded")?, named("invoices")?, of("api", "events")?, of("billing", "events")?, of("shop", "events")?, of("api", "archive")?];
    assert_eq!(
        movers.map(|work| bindings.work_database(&work).map(|share| share.spelling.as_str())),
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
            let databases = bindings.needed(app).into_iter().flat_map(|instance| &instance.shares).map(|share| share.spelling.as_str()).sorted_unstable().collect::<Vec<_>>();
            (app.id.name().as_ref(), databases)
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
#[case::stream_database_past_57(vec![("portfolio".to_owned(), format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(48)))], vec![("portfolio".to_owned(), "s".repeat(48), 57)])]
#[case::stream_database_of_57(vec![("portfolio".to_owned(), format!(r#"{{"{}":{{"stream":{{}}}}}}"#, "s".repeat(47)))], vec![])]
#[case::queue_database_past_57(vec![("portfolio".to_owned(), format!(r#"{{"{}":"queue"}}"#, "q".repeat(48)))], vec![("portfolio".to_owned(), "q".repeat(48), 57)])]
#[case::queue_database_of_57(vec![("portfolio".to_owned(), format!(r#"{{"{}":"queue"}}"#, "q".repeat(47)))], vec![])]
#[case::sender_role_past_63(
    vec![
        ("media".to_owned(), r#"{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#.to_owned()),
        ("m".repeat(56), r#"{"uploads":{"queue":{"name":"uploads"}}}"#.to_owned()),
    ],
    vec![("m".repeat(56), "uploads".to_owned(), 63)]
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
fn name_past_the_limit_of_its_database_or_its_role_is_refused(#[case] apps: Vec<(String, String)>, #[case] refused: Vec<(String, String, usize)>) -> Result<(), Refusal> {
    let want = refused
        .iter()
        .map(|(app, key, limit)| Ok(Refusal::Unhonored { subject: Box::new(Subject::Owner(of(app, key)?)), field: Field::Name, by: By::Limit(*limit), within: Box::new(Subject::Local) }))
        .collect::<Result<Vec<_>, Refusal>>()?;
    let text = document(apps.iter().map(|(name, needs)| app(name, &format!(r#","needs":{needs}"#))));
    assert_refusals(&text, planned, &want, "PostgreSQL database and sender role limits");
    Ok(())
}

// --- [STRUCTURES]

#[rstest]
#[case::node_package(r#"{"node":{"folder":"./apps/portfolio"}}"#, r#","structure":"./sql""#, vec![], Some("apps/portfolio/sql"), &[])]
#[case::python_project_under_the_fields_form(
    r#"{"python":{"folder":"./services/billing"}}"#,
    r#","structure":{"folder":"./db/schema","allow":["alter-column-type"]}"#,
    vec![],
    Some("services/billing/db/schema"),
    &[SchemaRisk::AlterColumnType]
)]
#[case::rust_crate(r#"{"rust":{"folder":"./crates/api"}}"#, r#","structure":"./schema""#, vec![], Some("crates/api/schema"), &[])]
#[case::dotnet_project_from_its_project_files_folder(r#"{"dotnet":{"project":"./apps/api/Api.csproj"}}"#, r#","structure":"./sql""#, vec![], Some("apps/api/sql"), &[])]
#[case::image_from_the_definitions_folder(
    r#"{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}"#,
    r#","structure":"./db/legacy""#,
    vec![],
    Some("./db/legacy"),
    &[]
)]
#[case::pinned_and_unpinned_extensions_without_structure(
    r#"{"node":{"folder":"./apps/portfolio"}}"#,
    r#","extensions":["pg_trgm",{"name":"vector","version":"1.0.0"}]"#,
    vec![Extension::Name("pg_trgm".to_owned()), Extension::Version { name: "vector".to_owned(), version: "1.0.0".to_owned() }],
    None,
    &[]
)]
fn database_structure_resolves_from_its_app_or_definition_and_keeps_settings(
    #[case] source: &str,
    #[case] postgres: &str,
    #[case] extensions: Vec<Extension>,
    #[case] folder: Option<&str>,
    #[case] allow: &[SchemaRisk],
) -> Result<(), Failure> {
    let text = document([format!(r#"{{"id":"app:portfolio","source":{source},"needs":{{"db":{{"postgres":{{"settings":{{"statement_timeout":"3s","jit":false}}{postgres}}}}}}}}}"#)]);
    let structure = folder.map(|folder| Folder::try_from(PathBuf::from(folder))).transpose()?.map(|folder| Structure { folder, allow: allow.iter().copied().collect() });
    let settings = BTreeMap::from([("statement_timeout".to_owned(), Setting::Text("3s".to_owned())), ("jit".to_owned(), Setting::Boolean(false))]);
    let kind = ShareKind::Database { extensions: extensions.into_iter().collect(), settings, structure, .. };
    let want = Share { owner: of("portfolio", "db")?, kind, spelling: "portfolio_db".to_owned(), replicas: 1 };
    let definition = decode(&text)?;
    let Resources { instances, .. } = resolved(&definition, Os::Linux).map_err(Failure::Declaration)?;
    assert_eq!(instances.into_iter().flat_map(|instance| instance.shares).collect::<Vec<_>>(), vec![want], "{text}");
    Ok(())
}
