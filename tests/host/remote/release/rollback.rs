use core::error::Error;

use serde_json::json;
use tokio::time::timeout;
use zirbana_placement::postgres::PORT;

use super::{WITHIN, prepared, source, succeeded};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_rollback_never_changes_a_schema() -> Result<(), Box<dyn Error>> {
    const FIRST: &str = "create table note (id int primary key);";
    const SECOND: &str = "create table note (id int primary key, body text);";
    const UNAPPLIED: &str = "create table note (id int primary key, body text, unapplied text);";
    let app = |word: &str| json!({ "id": "app:web", "source": source(), "resources": { "db": { "postgres": { "structure": { "folder": "sql", "allow": ["drop-column"] } } } }, "processes": { "serve": { "entry": ["sh", "-c", format!("echo {word}; exec sleep infinity")] } } });
    Box::pin(prepared("return-schema", (json!([app("one")]), json!([]), None), async |trial| {
        let (definition, environment, folder) = (trial.author.path().join("backend.ts"), trial.environment.to_string(), trial.author.path().join("sql"));
        fs_err::create_dir(&folder)?;
        let run = async |arguments: &[&str]| -> Result<String, Box<dyn Error>> {
            let output = timeout(WITHIN, trial.command(&trial.author, arguments).output()).await??;
            Ok(format!("{}\n{}{}", output.status, String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)))
        };
        let schema = |text: &str| fs_err::write(folder.join("note.sql"), text);
        let columns = async || -> Result<Vec<String>, Box<dyn Error>> {
            let columns = "SELECT attname::text FROM pg_attribute WHERE attrelid = 'note'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum";
            Ok(sqlx::query_scalar(columns).fetch_all(&mut trial.database(PORT).await?).await?)
        };
        for (word, text) in [("one", FIRST), ("two", SECOND), ("three", SECOND)] {
            schema(text)?;
            fs_err::write(&definition, ["one", "two", "three"].iter().fold(fs_err::read_to_string(&definition)?, |held, earlier| held.replace(&format!("echo {earlier};"), &format!("echo {word};"))))?;
            succeeded(timeout(WITHIN, trial.command(&trial.author, &["apply", &environment]).output()).await??)?;
        }
        let first = trial.state().await?.history().last().map(|committed| committed.release.revision.id.to_string()).ok_or("no first release")?;
        let mut changed = Vec::new();
        for (case, reviewed, later, returning) in [
            ("the files of the target release are checked out", FIRST, FIRST, &["rollback", "--apply", "--to", &first, &environment][..]),
            ("the files hold an edit nobody applied", UNAPPLIED, UNAPPLIED, &["rollback", "--apply", &environment]),
            ("the files changed after the rollback was saved", SECOND, UNAPPLIED, &["apply", "--plan", "back.json"]),
        ] {
            schema(reviewed)?;
            run(&["rollback", "--out", "back.json", &environment]).await?;
            schema(later)?;
            let applied = columns().await?;
            let answer = run(returning).await?;
            let found = columns().await?;
            if found != applied {
                changed.push(format!("{case}: {applied:?} became {found:?} after {answer}"));
            }
        }
        assert!(changed.is_empty(), "{changed:#?}");
        Ok(())
    }))
    .await
}
