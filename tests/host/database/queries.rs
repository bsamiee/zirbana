use core::iter;

use sysexits::ExitCode;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{app, node, postgres};
use zirbana_postgres::statements::Position;

use crate::support::Invocation;
use crate::support::checkout::Checkout;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_generation_names_every_wrong_query_and_changes_no_file() -> Outcome {
    const APPS: [&str; 2] = ["catalog", "shop"];
    const EXACT: &str = "SELECT name FROM title WHERE name = $1";
    const SIMILAR: &str = "SELECT name\nFROM title\nWHERE name % $1";
    let trial = Checkout::new("generation").await?;
    let _session = trial.session_process().await?;
    let titles = || postgres().queries("./queries").structure("./sql");
    let [catalog, shop] = APPS.map(|name| app(name, node(format!("./{name}"))));
    trial.declare(&trial.backend().apps([catalog.resources("db", titles().extensions("pg_trgm")), shop.resources("db", titles())]))?;
    for app in APPS {
        trial.write(&format!("{app}/package.json"), r#"{ "type": "module" }"#)?;
        trial.write(&format!("{app}/sql/title.sql"), "CREATE TABLE title (name text NOT NULL);")?;
    }
    let search = |app: &str, sql: &str| trial.write(&format!("{app}/queries/search.sql"), sql);
    let files = || APPS.try_map(|app| fs_err::read_to_string(trial.root.path().join(app).join("zirbana/queries.ts")));
    let offline = async |status: ExitCode| trial.engine(&["generate"]).env("DOCKER_HOST", "unix:///absent.sock").refused(status).await.map_err(|failure| format!("without Docker: {failure}"));

    search("catalog", EXACT)?;
    search("shop", EXACT)?;
    trial.engine(&["generate"]).text().await?;
    let before = files()?;

    trial.write("shop/queries/absent.sql", "SELECT name\nFROM author")?;
    search("catalog", "SELECT name, upper(name) AS name FROM title")?;
    search("shop", SIMILAR)?;
    let told = trial.engine(&["generate"]).refused(ExitCode::DataErr).await?;
    let wrong = [["shop", "absent", &Position { line: 2, column: 6 }.to_string()], ["shop", "search", &Position { line: 3, column: 12 }.to_string()], ["catalog", "search", "`name`"]];
    let names = |[app, query, place]: &[&str; 3]| {
        let mut refusals = told.split("`app:").filter(|refusal| refusal.starts_with(app)).flat_map(str::lines);
        refusals.any(|line| [query, place].into_iter().all(|word| line.contains(*word)))
    };
    let unnamed = wrong.iter().filter(|wrong| !names(wrong)).collect::<Vec<_>>();
    assert_eq!(unnamed, [&[""; 3]; 0], "a table that is absent, an operator of an extension that shop does not declare and a repeated column: {told}");
    offline(ExitCode::DataErr).await?;

    fs_err::remove_file(trial.root.path().join("shop/queries/absent.sql"))?;
    search("catalog", SIMILAR)?;
    search("shop", EXACT)?;
    offline(ExitCode::Unavailable).await?;
    assert_eq!(files()?, before, "files after the refusals and without Docker");
    trial.engine(&["generate"]).text().await?;
    let changed = iter::zip(files()?, before).map(|(now, former)| now != former).collect::<Vec<_>>();
    assert_eq!(changed, [true, false], "apps whose file changed once every file is repaired");
    Ok(())
}
