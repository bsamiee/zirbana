//! Queue homes and stream databases (slice S9 of `docs/research/phase-06-plan.md`): the database each queue commits in, the database each stream
//! is a log in, the work schema's row of each queue and stream an app names in each of its databases, and each sender holding no PostgreSQL
//! request granted `send` and `emit` in its queue's home, written from decisions 283, 559, 560, 564, and 572 of `DESIGN.md` section 16 and
//! `docs/research/work-model.md` section 03.1 rows 01 to 03 and 06.
//!
//! Interface these tests are written against:
//! - `zirbana_resolver::ShareKind::Database { extensions, structure, work: BTreeSet<Work>, senders: BTreeSet<Owner> }`: a database, a request's
//!   or one of a stream's own or of a queue whose app holds no PostgreSQL request, each a share of the PostgreSQL instance
//! - `zirbana_resolver::Work { name: Owner, stream: bool, home: Home }` and `zirbana_resolver::Home::{Here(Duration), There(Owner)}`: a queue or
//!   a stream by its owner, homed in the database holding the row with its retention, or an outbox row of the database of that owner

use std::collections::BTreeSet;

use jiff::ToSpan as _;
use rstest::rstest;
use zirbana_catalog::{Category, Member};
use zirbana_resolver::{Home, Instance, Resources, Share, ShareKind, Work, resolved};
use zirbana_types::{By, Duration, Field, Id, Name, Os, Owner, Refusal, Subject};

use crate::document::{assert_refusals, checked};

/// What fails a case before its assertions run.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Shape(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error("refused: {0:?}")]
    Planned(nonempty_collections::NEVec<Refusal>),
}

/// A document of backend `studio` holding these apps, each `(name, needs)` on a bare node source.
fn document(apps: &[(&str, &str)]) -> String {
    let apps = apps.iter().map(|(name, needs)| format!(r#"{{"id":"app:{name}","source":{{"node":{{"folder":"./apps/{name}"}}}},"needs":{needs}}}"#)).collect::<Vec<_>>();
    format!(r#"{{"schema":"<version>","backend":"studio","apps":[{}]}}"#, apps.join(","))
}

/// What `local` resolves a document to, or every refusal of its check or of its resolving.
fn planned(text: &str) -> Result<Result<Resources, nonempty_collections::NEVec<Refusal>>, serde_path_to_error::Error<serde_json::Error>> {
    checked(text).map(|checked| checked.and_then(|document| resolved(&document, Os::Linux)))
}

/// The request of `app` under `key`.
fn of(app: &str, key: &str) -> Result<Owner, Refusal> { Ok(Owner::App { app: Id { name: Name::try_new(app)? }, key: key.parse()? }) }

/// The queue the backend owns under `name`.
fn named(name: &str) -> Result<Owner, Refusal> { Ok(Owner::Backend { name: Name::try_new(name)? }) }

/// A database share of `owner` holding these rows and admitting these senders, with no extension and no structure.
fn database(owner: Owner, work: impl IntoIterator<Item = Work>, senders: impl IntoIterator<Item = Owner>) -> Share {
    Share { owner, kind: ShareKind::Database { extensions: BTreeSet::new(), structure: None, work: work.into_iter().collect(), senders: senders.into_iter().collect() } }
}

/// Decisions 559, 560, 564, and 572 over five apps:
/// - `api` holds `db`, sends `uploads`, receives `transcoded`, and holds the stream `events`, so `db` homes `transcoded` and holds an outbox row of
///   `uploads` and of `events`, whose log is a database of its own, and admits `media`'s sender of `transcoded`, since `media` holds no database
/// - `media` holds no PostgreSQL request, so the queue it receives and the queue it holds each commit in a database of its own, holding that row
///   alone, and its send of `transcoded` goes into that queue's home under a role of its own
/// - `billing` holds two databases: `invoices` commits in `ledger` and `imports` in `warehouse`, as `database` names, and each database holds an
///   outbox row of the other's queue
/// - `shop` holds a database and sends `invoices` through its outbox, so it takes no role in the home; `notify` holds none and takes one there
#[test]
fn each_queue_commits_in_its_home_and_each_stream_in_a_database_of_its_own() -> Result<(), Failure> {
    /// A queue's row homed in the database holding it, kept for `days` days.
    fn homed(name: Owner, days: i64) -> Result<Work, Refusal> { Ok(Work { name, stream: false, home: Home::Here(Duration::try_from(days.days())?) }) }
    /// A queue's outbox row, homed in the database of `home`.
    const fn sent(name: Owner, home: Owner) -> Work { Work { name, stream: false, home: Home::There(home) } }
    /// The shares of the one instance `local` resolves to, PostgreSQL's, in one order.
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
    assert_eq!(shares(got), Ok(want), "decisions 559, 560, 564, and 572");
    Ok(())
}

/// Decision 560: a database whose app names no queue and no stream holds no row, and admits no sender.
#[test]
fn database_of_an_app_naming_no_queue_holds_no_row() -> Result<(), Failure> {
    let got = planned(&document(&[("api", r#"{"db":{"postgres":{}},"cache":"cache"}"#)]))?.map_err(Failure::Planned)?;
    let databases = got.instances.into_iter().flat_map(|instance| instance.shares).filter(|share| matches!(share.kind, ShareKind::Database { .. })).collect::<Vec<_>>();
    assert_eq!(databases, vec![database(of("api", "db")?, [], [])], "an app naming no queue");
    Ok(())
}

/// `needs` of a stream under `key`.
fn stream(key: &str) -> String { format!(r#"{{"{key}":{{"stream":{{}}}}}}"#) }

/// `needs` of a private queue under `key`.
fn private(key: &str) -> String { format!(r#"{{"{key}":"queue"}}"#) }

/// `needs` of a database `db` and the queue `uploads` received under `key`.
fn receiving(key: &str) -> String { format!(r#"{{"db":{{"postgres":{{}}}},"{key}":{{"receive":{{"queue":{{"queue":{{"name":"uploads"}}}}}}}}}}"#) }

/// `needs` of the queue `uploads` sent under `key`, beside a database `db` where `database`.
fn sending(key: &str, database: bool) -> String {
    let db = if database { r#""db":{"postgres":{}},"# } else { "" };
    format!(r#"{{{db}"{key}":{{"queue":{{"name":"uploads"}}}}}}"#)
}

/// Decisions 273, 283, 327, and 559: a database of a stream's own or of a queue's own is a database, whose owner text holds 57 bytes so its
/// mover's and its migrator's roles fit in 63, and a sender holding no PostgreSQL request takes a login role of its owner text, which holds 63;
/// a receiver and a sender holding a database take no role of their own, so their owner texts run past 63 and are kept.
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
    assert_refusals(&document(&apps), planned, &want, "decisions 273, 283, 327, and 559");
    Ok(())
}
