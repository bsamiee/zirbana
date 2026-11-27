use std::collections::BTreeSet;

use jiff::ToSpan as _;
use rstest::rstest;
use zirbana_catalog::{Category, Member};
use zirbana_resolver::{Home, Instance, Resources, Share, ShareKind, Work, resolved};
use zirbana_types::{By, Duration, Field, Id, Name, Os, Owner, Refusal, Subject};

use crate::document::{assert_refusals, checked};

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("refused: {0:?}")]
    Planned(nonempty_collections::NEVec<Refusal>),
}

fn document(apps: &[(&str, &str)]) -> String {
    let apps = apps.iter().map(|(name, needs)| format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}},"needs":{needs}}}"#)).collect::<Vec<_>>();
    format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(","))
}

fn planned(text: &str) -> Result<Result<Resources, nonempty_collections::NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| resolved(&document, Os::Linux)))
}

fn of(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: key.parse()? }) }

fn named(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }

fn database(owner: Owner, work: impl IntoIterator<Item = Work>, senders: impl IntoIterator<Item = Owner>) -> Share {
    Share { owner, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, work: work.into_iter().collect(), senders: senders.into_iter().collect() } }
}

#[test]
fn each_queue_commits_in_its_home_and_each_stream_in_a_database_of_its_own() -> Result<(), Failure> {
    fn homed(name: Owner, days: i64) -> Result<Work, Refusal> { Ok(Work { name, stream: false, home: Home::Here(Duration::try_from(days.days())?) }) }
    const fn sent(name: Owner, home: Owner) -> Work { Work { name, stream: false, home: Home::There(home) } }
    fn shares(resources: Resources) -> Result<Vec<Share>, Vec<Instance>> {
        match <[Instance; 1]>::try_from(resources.instances) {
            Ok([Instance { category: Category::RelationalDatabase, mut shares, placed: Member::Postgres }]) => {
                shares.sort();
                Ok(shares)
            }
            Ok(other) => Err(other.into()),
            Err(other) => Err(other),
        }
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
    let events = Work { name: of("api", "events")?, stream: true, home: Home::There(of("api", "events")?) };
    let mut want = vec![
        database(of("api", "db")?, [homed(named("transcoded")?, 1)?, sent(named("uploads")?, of("media", "uploads")?), events], [of("media", "transcoded")?]),
        database(of("api", "events")?, [Work { name: of("api", "events")?, stream: true, home: Home::Here(Duration::try_from(5.days())?) }], []),
        database(of("media", "uploads")?, [homed(named("uploads")?, 3)?], []),
        database(of("media", "jobs")?, [homed(of("media", "jobs")?, 2)?], []),
        database(of("billing", "ledger")?, [homed(named("invoices")?, 7)?, sent(of("billing", "imports")?, of("billing", "warehouse")?)], [of("notify", "invoices")?]),
        database(of("billing", "warehouse")?, [sent(named("invoices")?, of("billing", "ledger")?), homed(of("billing", "imports")?, 9)?], []),
        database(of("shop", "db")?, [sent(named("invoices")?, of("billing", "ledger")?)], []),
    ];
    want.sort();
    let got = planned(&text)?.map_err(Failure::Planned)?;
    assert_eq!(shares(got), Ok(want), "each database holds the work it homes and the work it sends, and names each queue it receives");
    Ok(())
}

#[test]
fn database_of_an_app_naming_no_queue_holds_no_row() -> Result<(), Failure> {
    let got = planned(&document(&[("api", r#"{"db":{"postgres":{}},"cache":"cache"}"#)]))?.map_err(Failure::Planned)?;
    let databases = got.instances.into_iter().flat_map(|instance| instance.shares).filter(|share| matches!(share.kind, ShareKind::Database { .. })).collect::<Vec<_>>();
    assert_eq!(databases, vec![database(of("api", "db")?, [], [])], "an app naming no queue");
    Ok(())
}

fn stream(key: &str) -> String { format!(r#"{{"{key}":{{"stream":{{}}}}}}"#) }

fn private(key: &str) -> String { format!(r#"{{"{key}":"queue"}}"#) }

fn receiving(key: &str) -> String { format!(r#"{{"db":{{"postgres":{{}}}},"{key}":{{"receive":{{"queue":{{"queue":{{"name":"uploads"}}}}}}}}}}"#) }

fn sending(key: &str, database: bool) -> String {
    let db = if database { r#""db":{"postgres":{}},"# } else { "" };
    format!(r#"{{{db}"{key}":{{"queue":{{"name":"uploads"}}}}}}"#)
}

#[rstest]
#[case::stream_past_57(vec![("portfolio".to_owned(), stream(&"s".repeat(48)))], vec![("portfolio".to_owned(), "s".repeat(48), 57)])]
#[case::stream_of_57(vec![("portfolio".to_owned(), stream(&"s".repeat(47)))], vec![])]
#[case::queue_database_past_57(vec![("portfolio".to_owned(), private(&"q".repeat(48)))], vec![("portfolio".to_owned(), "q".repeat(48), 57)])]
#[case::queue_database_of_57(vec![("portfolio".to_owned(), private(&"q".repeat(47)))], vec![])]
#[case::sender_role_past_63(
    vec![("media".to_owned(), receiving("inbox")), ("m".repeat(56), sending("uploads", false))],
    vec![("m".repeat(56), "uploads".to_owned(), 63)]
)]
#[case::sender_role_of_63(vec![("media".to_owned(), receiving("inbox")), ("m".repeat(55), sending("uploads", false))], vec![])]
#[case::receiver_holding_a_database_past_63(vec![("media".to_owned(), receiving(&"i".repeat(60)))], vec![])]
#[case::sender_holding_a_database_past_63(vec![("media".to_owned(), receiving("inbox")), ("api".to_owned(), sending(&"u".repeat(60), true))], vec![])]
fn name_past_the_limit_of_its_database_or_its_role_is_refused(#[case] apps: Vec<(String, String)>, #[case] refused: Vec<(String, String, usize)>) -> Result<(), Failure> {
    let want =
        refused.iter().map(|(app, key, limit)| Ok(Refusal::Unhonored { subject: Subject::Owner(of(app, key)?), field: Field::Name, by: By::Limit(*limit) })).collect::<Result<Vec<_>, Refusal>>()?;
    let apps = apps.iter().map(|(name, needs)| (name.as_str(), needs.as_str())).collect::<Vec<_>>();
    assert_refusals(&document(&apps), planned, &want, "a database or role name past its limit, refused by its owner");
    Ok(())
}
