use core::error::Error;

use serde_json::json;
use sysexits::ExitCode;
use zirbana_postgres::statements::Position;

use crate::support::checkout::Checkout;
use crate::support::{session, succeeded};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_generation_names_every_wrong_query_and_changes_no_file() -> Result<(), Box<dyn Error>> {
    const APPS: [&str; 2] = ["catalog", "shop"];
    const EXACT: &str = "SELECT name FROM title WHERE name = $1";
    const SIMILAR: &str = "SELECT name\nFROM title\nWHERE name % $1";
    let backend = Checkout::new("generation").await?;
    let _leases = session(backend.home.path()).await?;
    let root = backend.root.path();
    let app = |name: &str, extensions: &[&str]| {
        let database = json!({ "postgres": { "queries": "./queries", "structure": "./sql", "extensions": extensions } });
        json!({ "id": format!("app:{name}"), "source": { "node": { "path": format!("./{name}") } }, "resources": { "db": database } })
    };
    backend.define(&json!({ "apps": [app("catalog", &["pg_trgm"]), app("shop", &[])] }))?;
    for folder in APPS.map(|app| root.join(app)) {
        ["sql", "queries"].into_iter().try_for_each(|name| fs_err::create_dir_all(folder.join(name)))?;
        fs_err::write(folder.join("package.json"), json!({ "type": "module" }).to_string())?;
        fs_err::write(folder.join("sql/title.sql"), "CREATE TABLE title (name text NOT NULL);")?;
    }
    let search = |app: &str, sql: &str| fs_err::write(root.join(app).join("queries/search.sql"), sql);
    let files = || APPS.into_iter().map(|app| fs_err::read_to_string(root.join(app).join("zirbana/queries.ts"))).collect::<std::io::Result<Vec<_>>>();
    let generate = async || backend.engine(&["generate"]).output().await;

    search("catalog", EXACT)?;
    search("shop", EXACT)?;
    succeeded(generate().await?)?;
    let before = files()?;

    let absent = root.join("shop/queries/absent.sql");
    fs_err::write(&absent, "SELECT name\nFROM author")?;
    search("catalog", "SELECT name, upper(name) AS name FROM title")?;
    search("shop", SIMILAR)?;
    let refused = generate().await?;
    let told = String::from_utf8(refused.stderr)?;
    let wrong = [["shop", "absent", &Position { line: 2, column: 6 }.to_string()], ["shop", "search", &Position { line: 3, column: 12 }.to_string()], ["catalog", "search", "`name`"]];
    let names = |[app, query, place]: &[&str; 3]| {
        let mut refusals = told.split("`app:").filter(|refusal| refusal.starts_with(app)).flat_map(str::lines);
        refusals.any(|line| [query, place].into_iter().all(|word| line.contains(*word)))
    };
    let unnamed = wrong.iter().filter(|wrong| !names(wrong)).collect::<Vec<_>>();
    assert_eq!((refused.status.success(), unnamed), (false, Vec::new()), "a table that is absent, an operator of an extension that shop does not declare and a repeated column: {told}");
    let offline = async |expected: ExitCode| -> Result<(), Box<dyn Error>> {
        let ended = backend.engine(&["generate"]).env("DOCKER_HOST", "unix:///absent.sock").output().await?;
        assert_eq!(ExitCode::try_from(ended.status), Ok(expected), "without Docker: {}", String::from_utf8_lossy(&ended.stderr));
        Ok(())
    };
    offline(ExitCode::DataErr).await?;

    fs_err::remove_file(absent)?;
    search("catalog", SIMILAR)?;
    search("shop", EXACT)?;
    offline(ExitCode::Unavailable).await?;
    assert_eq!(files()?, before, "files after the refusals and without Docker");
    succeeded(generate().await?)?;
    let after = files()?;
    assert_eq!(after.iter().zip(&before).map(|(now, former)| now != former).collect::<Vec<_>>(), [true, false], "apps whose file changed once every file is repaired");
    Ok(())
}
