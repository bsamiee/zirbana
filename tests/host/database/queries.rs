use core::error::Error;
use core::time::Duration;

use jiff::Timestamp;
use serde_json::json;
use sysexits::ExitCode;
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::errors::Subject;
use zirbana_configuration::queries::QueryError;
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::configuration;
use zirbana_deployment::host::{Host, Run, processors};
use zirbana_deployment::requests::defined;
use zirbana_postgres::PostgresError;
use zirbana_postgres::statements::{DescribeError, Position};

use crate::support::services::LocalServices;
use crate::support::{home, own_home, session};

// --- [FIXTURES] ------------------------------------------------------------------------

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
const SDK: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../sdks/typescript/zirbana");

fn refusal(failure: &DeploymentError) -> Option<(String, &str, &str, Option<Position>)> {
    let DeploymentError::At { subject: Subject::Declared(app), source } = failure else { return None };
    match source.as_ref() {
        DeploymentError::During { source: deref!(DeploymentError::Postgres(PostgresError::Statement(DescribeError::Rejected { name, position, error }))), .. } =>
            Some((app.to_string(), name, error.code(), *position)),
        DeploymentError::Foreign(refused) => match refused.downcast_ref()? {
            QueryError::RepeatedColumn { file, column } => Some((app.to_string(), &file.query, column, None)),
            QueryError::RepeatedName { .. } | QueryError::UnsupportedType { .. } | QueryError::MissingDriver => None,
        },
        _ => None,
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_generation_reports_every_wrong_file_and_changes_none() -> Result<(), Box<dyn Error>> {
    const APPS: [&str; 2] = ["catalog", "shop"];
    const EXACT: &str = "SELECT name FROM title WHERE name = $1";
    const SIMILAR: &str = "SELECT name\nFROM title\nWHERE name % $1";
    let (services, short) = (LocalServices::new("generation").await?, home()?);
    let host = &Host { home: short.path().to_owned(), ..services.host.clone() };
    own_home(&services.docker, &host.home)?;
    let mut leases = session(&host.home).await?;
    fs_err::create_dir(host.root.join("node_modules"))?;
    fs_err::os::unix::fs::symlink(SDK, host.root.join("node_modules/zirbana"))?;
    fs_err::copy(format!("{ROOT}/tests/host/fixtures/generation.ts"), host.root.join("backend.ts"))?;
    for folder in APPS.map(|app| host.root.join(app)) {
        ["sql", "queries"].into_iter().try_for_each(|name| fs_err::create_dir_all(folder.join(name)))?;
        fs_err::write(folder.join("package.json"), json!({"type": "module"}).to_string())?;
        fs_err::write(folder.join("sql/title.sql"), "CREATE TABLE title (name text NOT NULL);")?;
    }
    let search = |app: &str, sql: &str| fs_err::write(host.root.join(app).join("queries/search.sql"), sql);
    let files = || APPS.into_iter().map(|app| fs_err::read_to_string(host.root.join(app).join("zirbana/queries.ts"))).collect::<std::io::Result<Vec<_>>>();
    let generated = async || {
        let run = Run::new("generate", Timestamp::now());
        let writing = defined(&run, host, async |_, definition| {
            let document = definition.document();
            Box::pin(configuration::write(document, &document.apps, host, processors())).await
        });
        Box::pin(writing).await
    };

    search("catalog", EXACT)?;
    search("shop", EXACT)?;
    generated().await?;
    let before = files()?;

    let absent = host.root.join("shop/queries/absent.sql");
    fs_err::write(&absent, "SELECT name\nFROM author")?;
    search("catalog", "SELECT name, upper(name) AS name FROM title")?;
    search("shop", SIMILAR)?;
    let failure = generated().await.err();
    let refusals = match &failure {
        Some(DeploymentError::Failed(failures)) => failures.iter().filter_map(refusal).collect(),
        _ => Vec::new(),
    };
    let expected = [
        ("app:shop".to_owned(), "absent", "42P01", Some(Position { line: 2, column: 6 })),
        ("app:shop".to_owned(), "search", "42883", Some(Position { line: 3, column: 12 })),
        ("app:catalog".to_owned(), "search", "name", None),
    ];
    assert_eq!(refusals, expected, "a table that is absent, an operator of an extension that shop does not declare and a repeated column: {failure:?}");
    let mut engine = Command::new(&host.engine.path);
    let offline = engine.arg("generate").current_dir(&host.root).env("HOME", &host.home).env("DOCKER_HOST", "unix:///absent.sock").kill_on_drop(true).output().await?;
    assert_eq!(ExitCode::try_from(offline.status).ok(), Some(ExitCode::Unavailable), "without Docker: {}", String::from_utf8_lossy(&offline.stderr));
    assert_eq!(files()?, before, "files after the refusals and without Docker");

    fs_err::remove_file(absent)?;
    search("catalog", SIMILAR)?;
    search("shop", EXACT)?;
    generated().await?;
    let after = files()?;
    assert_eq!(after.iter().zip(&before).map(|(now, former)| now != former).collect::<Vec<_>>(), [true, false], "apps whose file changed once every file is repaired");
    Ok(timeout(Duration::from_secs(90), leases.wait()).await??.exit_ok()?)
}
