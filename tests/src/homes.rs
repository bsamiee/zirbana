use core::iter;
use std::collections::BTreeSet;
use std::path::PathBuf;

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_catalog::{Member, Structure};
use zirbana_resolver::{Home, Instance, Resources, Share, ShareKind, Work, resolved};
use zirbana_types::{By, Category, Field, Folder, Id, Name, Os, Owner, Refusal, Rule, Subject};

use crate::document::{assert_refusals, checked};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("refused: {0:?}")]
    Planned(NEVec<Refusal>),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn document(apps: &[(&str, &str)]) -> String {
    let apps = apps.iter().map(|(name, needs)| format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}},"needs":{needs}}}"#)).collect::<Vec<_>>();
    format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(","))
}

fn planned(text: &str) -> Result<Result<Resources, NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| resolved(&document, Os::Linux)))
}

fn of(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: key.parse()? }) }

// --- [HOMES]

#[test]
fn each_queue_commits_in_its_home_and_each_stream_in_a_database_of_its_own() -> Result<(), Failure> {
    fn named(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }
    fn here<const S: usize>(name: Owner, retention: &str, senders: [Owner; S]) -> Result<Work, Refusal> {
        Ok(Work { name, home: Home::Here { retention: retention.parse()?, senders: senders.into() } })
    }
    fn there(name: Owner, receiver: &str) -> Result<Work, Refusal> { Ok(Work { name, home: Home::There(Id { name: Name::try_new(receiver)? }) }) }
    fn database<const Q: usize, const T: usize>(owner: Owner, queues: [Result<Work, Refusal>; Q], streams: [Result<Work, Refusal>; T]) -> Result<Share, Refusal> {
        let (queues, streams) = (queues.into_iter().collect::<Result<_, _>>()?, streams.into_iter().collect::<Result<_, _>>()?);
        Ok(Share { owner, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams } })
    }
    let text = document(&[
        (
            "api",
            r#"{"db":{"postgres":{}},"uploads":{"queue":{"name":"uploads","retention":"3d"}},
                "transcoded":{"receive":{"queue":{"queue":{"name":"transcoded","retention":"1d"}}}},"events":{"stream":{"retention":"5d"}}}"#,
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
        database(of("api", "db")?, [here(named("transcoded")?, "1d", [of("media", "transcoded")?]), there(named("uploads")?, "media")], [there(of("api", "events")?, "api")])?,
        database(of("api", "events")?, [], [here(of("api", "events")?, "5d", [])])?,
        database(of("media", "uploads")?, [here(named("uploads")?, "3d", [])], [])?,
        database(of("media", "jobs")?, [here(of("media", "jobs")?, "2d", [])], [])?,
        database(of("billing", "ledger")?, [here(named("invoices")?, "7d", [of("notify", "invoices")?]), there(of("billing", "imports")?, "billing")], [])?,
        database(of("billing", "warehouse")?, [there(named("invoices")?, "billing"), here(of("billing", "imports")?, "9d", [])], [])?,
        database(of("shop", "db")?, [there(named("invoices")?, "billing")], [])?,
    ]);
    let Resources { containers: _, daemons: _, instances } = planned(&text)?.map_err(Failure::Planned)?;
    let got = instances.into_iter().map(|Instance { category, shares, placed }| (category, placed, shares.into_iter().collect::<BTreeSet<_>>())).collect::<Vec<_>>();
    assert_eq!(got, vec![(Category::RelationalDatabase, Member::Postgres, want)], "each database holds a row per queue and stream its app names, and a role per sender with no database");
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
    let want =
        refused.iter().map(|(app, key, limit)| Ok(Refusal::Unhonored { subject: Subject::Owner(of(app, key)?), field: Field::Name, by: By::Limit(*limit) })).collect::<Result<Vec<_>, Refusal>>()?;
    let apps = apps.iter().map(|(name, needs)| (name.as_str(), needs.as_str())).collect::<Vec<_>>();
    assert_refusals(&document(&apps), planned, &want, "a queue's or stream's own database past 57, or a sender's role past 63, refused by its owner");
    Ok(())
}

// --- [STRUCTURES]

#[rstest]
#[case::node_package(r#"{"node":{"folder":"./apps/portfolio"}}"#, r#"{"structure":"./sql"}"#, &[], Some("./apps/portfolio/sql"), &[])]
#[case::python_project_under_the_fields_form(
    r#"{"python":{"folder":"./services/billing"}}"#,
    r#"{"structure":{"folder":"./db/schema","allow":["<hazard>"]}}"#,
    &[],
    Some("./services/billing/db/schema"),
    &["<hazard>"]
)]
#[case::rust_crate(r#"{"rust":{"folder":"./crates/api"}}"#, r#"{"structure":"./migrations"}"#, &[], Some("./crates/api/migrations"), &[])]
#[case::dotnet_project_from_the_definitions_folder(r#"{"dotnet":{"project":"./apps/api/Api.csproj"}}"#, r#"{"structure":"./apps/api/sql"}"#, &[], Some("./apps/api/sql"), &[])]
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
    let structure = folder.map(|folder| Folder::try_from(PathBuf::from(folder))).transpose()?.map(|folder| Structure { folder, allow: allow.iter().map(|hazard| (*hazard).to_owned()).collect() });
    let want = Share { owner: of("portfolio", "db")?, kind: ShareKind::Database { extensions: extensions.iter().map(|extension| (*extension).to_owned()).collect(), structure, .. } };
    let Resources { containers: _, daemons: _, instances } = planned(&text)?.map_err(Failure::Planned)?;
    assert_eq!(instances.into_iter().flat_map(|Instance { category: _, shares, placed: _ }| shares).collect::<Vec<_>>(), vec![want], "{text}");
    Ok(())
}

#[rstest]
#[case::folder_alone(r#"{"structure":"./sql"}"#, &[])]
#[case::beside_an_extension_the_image_lacks(r#"{"extensions":["pg_cron"],"structure":"./sql"}"#, &["pg_cron"])]
fn structure_folder_leaving_its_apps_folder_is_refused_beside_every_other_refusal_of_its_database(#[case] postgres: &str, #[case] uncreated: &[&str]) -> Result<(), Refusal> {
    let text = format!(r#"{{"schema":"<version>","backend":"studio","apps":[{{"id":"app:portfolio","source":{{"node":{{"folder":"../outside"}}}},"needs":{{"db":{{"postgres":{postgres}}}}}}}]}}"#);
    let escaped = Refusal::Value { rule: Rule::Folder, found: "../outside/./sql".to_owned() };
    let uncreated = uncreated.iter().map(|extension| {
        Ok(Refusal::Unhonored { subject: Subject::Owner(of("portfolio", "db")?), field: Field::Entry(Box::new(("extensions", (*extension).to_owned()))), by: By::Member("postgres") })
    });
    let want = iter::once(Ok(escaped)).chain(uncreated).collect::<Result<Vec<_>, Refusal>>()?;
    assert_refusals(&text, planned, &want, "a folder its app's folder takes outside itself, named as joined, and the database kept for its other refusals");
    Ok(())
}
