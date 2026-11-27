use std::collections::BTreeSet;

use nonempty_collections::NEVec;
use rstest::rstest;
use zirbana_catalog::Member;
use zirbana_resolver::{Home, Instance, Resources, Share, ShareKind, Work, resolved};
use zirbana_types::{By, Category, Field, Id, Name, Os, Owner, Refusal, Subject};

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
    fn here(name: Owner, retention: &str) -> Result<Work, Refusal> { Ok(Work { name, home: Home::Here(retention.parse()?) }) }
    fn there(name: Owner, receiver: &str) -> Result<Work, Refusal> { Ok(Work { name, home: Home::There(Id { name: Name::try_new(receiver)? }) }) }
    fn database<const Q: usize, const T: usize, const S: usize>(owner: Owner, queues: [Result<Work, Refusal>; Q], streams: [Result<Work, Refusal>; T], senders: [Owner; S]) -> Result<Share, Refusal> {
        let (queues, streams) = (queues.into_iter().collect::<Result<_, _>>()?, streams.into_iter().collect::<Result<_, _>>()?);
        Ok(Share { owner, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, queues, streams, senders: senders.into() } })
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
        database(of("api", "db")?, [here(named("transcoded")?, "1d"), there(named("uploads")?, "media")], [there(of("api", "events")?, "api")], [of("media", "transcoded")?])?,
        database(of("api", "events")?, [], [here(of("api", "events")?, "5d")], [])?,
        database(of("media", "uploads")?, [here(named("uploads")?, "3d")], [], [])?,
        database(of("media", "jobs")?, [here(of("media", "jobs")?, "2d")], [], [])?,
        database(of("billing", "ledger")?, [here(named("invoices")?, "7d"), there(of("billing", "imports")?, "billing")], [], [of("notify", "invoices")?])?,
        database(of("billing", "warehouse")?, [there(named("invoices")?, "billing"), here(of("billing", "imports")?, "9d")], [], [])?,
        database(of("shop", "db")?, [there(named("invoices")?, "billing")], [], [])?,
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
