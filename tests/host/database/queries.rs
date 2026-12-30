use core::error::Error;

use serde_json::json;
use sysexits::ExitCode;
use zirbana_postgres::statements::Position;

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::{session, succeeded};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_generation_names_every_wrong_query_and_changes_no_file() -> Result<(), Box<dyn Error>> {
    const APPS: [&str; 2] = ["catalog", "shop"];
    const EXACT: &str = "SELECT name FROM title WHERE name = $1";
    const SIMILAR: &str = "SELECT name\nFROM title\nWHERE name % $1";
    let backend = Checkout::new(&local_docker().await?, "generation")?;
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
    let generate = async || backend.engine(&["generate"])?.output().await;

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
    let wrong = [["app:shop", "absent", &Position { line: 2, column: 6 }.to_string()], ["app:shop", "search", &Position { line: 3, column: 12 }.to_string()], ["app:catalog", "search", "`name`"]];
    let unnamed = wrong.iter().filter(|places| !told.lines().any(|line| places.iter().all(|place| line.contains(*place)))).collect::<Vec<_>>();
    assert_eq!((refused.status.success(), unnamed), (false, Vec::new()), "a table that is absent, an operator of an extension that shop does not declare and a repeated column: {told}");
    let offline = backend.engine(&["generate"])?.env("DOCKER_HOST", "unix:///absent.sock").output().await?;
    assert_eq!(ExitCode::try_from(offline.status), Ok(ExitCode::Unavailable), "without Docker: {}", String::from_utf8_lossy(&offline.stderr));
    assert_eq!(files()?, before, "files after the refusals and without Docker");

    fs_err::remove_file(absent)?;
    search("catalog", SIMILAR)?;
    search("shop", EXACT)?;
    succeeded(generate().await?)?;
    let after = files()?;
    assert_eq!(after.iter().zip(&before).map(|(now, former)| now != former).collect::<Vec<_>>(), [true, false], "apps whose file changed once every file is repaired");
    Ok(())
}
