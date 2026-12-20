use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_document::catalog::Member;
use zirbana_document::catalog::postgres::{Extension, Structure};
use zirbana_document::category::Category;
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::host::Os;
use zirbana_document::identity::{Id, Owner};
use zirbana_document::names::{Folder, Name};
use zirbana_document::service::Request;
use zirbana_plan::connection::{Binding, bindings};
use zirbana_plan::instances::Instance;
use zirbana_plan::resources::{Resources, resolved};
use zirbana_plan::shares::{Home, Share, ShareKind, Work};

use super::{Failure, app};
use crate::document::{assert_refusals, checked, decode};

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: &[(&str, &str)]) -> String {
    let apps = apps.iter().map(|(name, needs)| app(name, &format!(r#","needs":{needs}"#))).collect::<Vec<_>>();
    format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(","))
}

fn planned(text: &str) -> Result<Result<Resources, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| resolved(&document, Os::Linux)))
}

fn of(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id::try_from(Name::try_new(app)?)?, key: key.parse()? }) }

// --- [HOMES]

#[test]
fn each_queue_commits_in_its_home_and_each_stream_in_a_database_of_its_own() -> Result<(), Failure> {
    fn named(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }
    fn here<const S: usize>(name: Owner, retention: &str, senders: [Owner; S]) -> Result<Work, Refusal> {
        Ok(Work { name, home: Home::Here { retention: retention.parse()?, senders: BTreeMap::from(senders.map(|sender| (sender, 1))) } })
    }
    fn there(name: Owner, receiver: &str) -> Result<Work, Refusal> { Ok(Work { name, home: Home::There(Id::try_from(Name::try_new(receiver)?)?) }) }
    fn database<const Q: usize, const T: usize>(owner: Owner, spelling: &str, queues: [Result<Work, Refusal>; Q], streams: [Result<Work, Refusal>; T]) -> Result<Share, Refusal> {
        let (queues, streams) = (queues.into_iter().collect::<Result<_, _>>()?, streams.into_iter().collect::<Result<_, _>>()?);
        Ok(Share { owner, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams, .. }, spelling: spelling.to_owned(), replicas: 1 })
    }
    let text = document(&[
        (
            "api",
            r#"{"db":{"postgres":{}},"archive":{"postgres":{}},"uploads":{"queue":{"name":"uploads","retention":"3d","from":"db"}},
                "transcoded":{"receive":{"queue":{"queue":{"name":"transcoded","retention":"1d"}},"database":"db"}},"events":{"stream":{"retention":"5d"}}}"#,
        ),
        (
            "media",
            r#"{"uploads":{"receive":{"queue":{"queue":{"name":"uploads","retention":"3d"}}}},"transcoded":{"queue":{"name":"transcoded","retention":"1d"}},
                "jobs":{"queue":{"retention":"2d"}}}"#,
        ),
        (
            "billing",
            r#"{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"invoices":{"receive":{"queue":{"queue":{"name":"invoices"}},"database":"ledger"}},
                "imports":{"queue":{"database":"warehouse","retention":"9d"}}}"#,
        ),
        ("shop", r#"{"db":{"postgres":{}},"invoices":{"queue":{"name":"invoices"}}}"#),
        ("notify", r#"{"invoices":{"queue":{"name":"invoices"}}}"#),
    ]);
    let want = BTreeSet::from([
        database(of("api", "db")?, "api_db", [here(named("transcoded")?, "1d", [of("media", "transcoded")?]), there(named("uploads")?, "media")], [])?,
        database(of("api", "archive")?, "api_archive", [], [])?,
        database(of("api", "events")?, "api_events", [], [here(of("api", "events")?, "5d", [])])?,
        database(of("media", "uploads")?, "media_uploads", [here(named("uploads")?, "3d", [])], [])?,
        database(of("media", "jobs")?, "media_jobs", [here(of("media", "jobs")?, "2d", [])], [])?,
        database(of("billing", "ledger")?, "billing_ledger", [here(named("invoices")?, "7d", [of("notify", "invoices")?])], [])?,
        database(of("billing", "warehouse")?, "billing_warehouse", [here(of("billing", "imports")?, "9d", [])], [])?,
        database(of("shop", "db")?, "shop_db", [there(named("invoices")?, "billing")], [])?,
    ]);
    let definition = decode(&text)?;
    let Resources { instances, .. } = resolved(&definition, Os::Linux).map_err(Failure::Declaration)?;
    let got = instances
        .iter()
        .flat_map(|instance| {
            assert_eq!((instance.category, instance.placed), (Category::RelationalDatabase, Member::Postgres));
            assert_eq!(instance.shares.len(), 1, "a database must not share a server by default");
            instance.shares.iter().cloned()
        })
        .collect::<BTreeSet<_>>();
    assert_eq!(got, want, "queue delivery uses the receiver's database and grants only the participating senders");
    assert_eq!(instances.len(), want.len(), "every database retains its own instance");
    let bound = definition
        .apps
        .iter()
        .flat_map(|app| {
            bindings(app, &instances).map(move |(key, _, outcome)| {
                let binding = outcome.unwrap_or_else(|error| panic!("{app:?}.{key}: {error}"));
                let Binding::Service(service) = binding else { panic!("expected service for {key}: {binding:?}") };
                (format!("{}.{key}", app.id.name()), service.share.owner.to_string())
            })
        })
        .collect::<BTreeMap<_, _>>();
    let expected = BTreeMap::from(
        [
            ("api.archive", "api.archive"),
            ("api.db", "api.db"),
            ("api.events", "api.events"),
            ("api.transcoded", "api.db"),
            ("api.uploads", "api.db"),
            ("billing.imports", "billing.warehouse"),
            ("billing.invoices", "billing.ledger"),
            ("billing.ledger", "billing.ledger"),
            ("billing.warehouse", "billing.warehouse"),
            ("media.jobs", "media.jobs"),
            ("media.transcoded", "api.db"),
            ("media.uploads", "media.uploads"),
            ("notify.invoices", "billing.ledger"),
            ("shop.db", "shop.db"),
            ("shop.invoices", "shop.db"),
        ]
        .map(|(request, database)| (request.to_owned(), database.to_owned())),
    );
    assert_eq!(bound, expected);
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
    let apps = apps.iter().map(|(name, needs)| (name.as_str(), needs.as_str())).collect::<Vec<_>>();
    assert_refusals(&document(&apps), planned, &want, "a queue's or stream's own database past 57, or a sender's role past 63, refused by its owner");
    Ok(())
}

// --- [STRUCTURES]

#[rstest]
#[case::node_package(r#"{"node":{"folder":"./apps/portfolio"}}"#, r#"{"structure":"./sql"}"#, &[], Some("apps/portfolio/sql"), &[])]
#[case::python_project_under_the_fields_form(
    r#"{"python":{"folder":"./services/billing"}}"#,
    r#"{"structure":{"folder":"./db/schema","allow":["<hazard>"]}}"#,
    &[],
    Some("services/billing/db/schema"),
    &["<hazard>"]
)]
#[case::rust_crate(r#"{"rust":{"folder":"./crates/api"}}"#, r#"{"structure":"./schema"}"#, &[], Some("crates/api/schema"), &[])]
#[case::dotnet_project_from_its_project_files_folder(r#"{"dotnet":{"project":"./apps/api/Api.csproj"}}"#, r#"{"structure":"./sql"}"#, &[], Some("apps/api/sql"), &[])]
#[case::image_from_the_definitions_folder(
    r#"{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}"#,
    r#"{"structure":"./db/legacy"}"#,
    &[],
    Some("./db/legacy"),
    &[]
)]
#[case::no_structure_beside_its_extensions(r#"{"node":{"folder":"./apps/portfolio"}}"#, r#"{"extensions":["vector"]}"#, &["vector"], None, &[])]
fn structure_folder_is_read_from_its_apps_folder_or_from_the_definitions_where_its_source_names_none(
    #[case] source: &str,
    #[case] postgres: &str,
    #[case] extensions: &[&str],
    #[case] folder: Option<&str>,
    #[case] allow: &[&str],
) -> Result<(), Failure> {
    let text = format!(r#"{{"schema":"<version>","backend":"studio","apps":[{{"id":"app:portfolio","source":{source},"needs":{{"db":{{"postgres":{postgres}}}}}}}]}}"#);
    let structure = folder.map(|folder| Folder::try_from(PathBuf::from(folder))).transpose()?.map(|folder| Structure { folder, allow: allow.iter().map(|&hazard| hazard.to_owned()).collect() });
    let kind = ShareKind::Database { extensions: extensions.iter().map(|&name| Extension::from(name)).collect(), structure: structure.clone(), .. };
    let want = Share { owner: of("portfolio", "db")?, kind, spelling: "portfolio_db".to_owned(), replicas: 1 };
    let definition = decode(&text)?;
    let Resources { instances, .. } = resolved(&definition, Os::Linux).map_err(Failure::Declaration)?;
    let structures = definition
        .apps
        .iter()
        .flat_map(|app| app.given())
        .map(|(_, need)| match need.request.into_owned() {
            Request::Postgres(postgres) => postgres.structure,
            other => panic!("unexpected app-file input: {other:?}"),
        })
        .collect::<Vec<_>>();
    assert_eq!(structures, [structure], "the app and service see the same schema directory");
    assert_eq!(instances.into_iter().flat_map(|Instance { shares, .. }| shares).collect::<Vec<_>>(), vec![want], "{text}");
    Ok(())
}
