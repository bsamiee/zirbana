use core::error::Error;
use core::iter;
use std::collections::BTreeMap;

use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana_placement::postgres::PORT;

use super::{Trial, WITHIN, creates_application, prepared, source, succeeded};

// --- [TYPES] ---------------------------------------------------------------------------

struct Version {
    api: &'static str,
    migration: Option<&'static str>,
    is_killed: bool,
    returns: &'static [(&'static str, usize, bool)],
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_app_returns_to_a_release_unless_one_of_its_own_tasks_ran_since() -> Result<(), Box<dyn Error>> {
    let versions = [
        Version { api: "a", migration: Some("echo first"), is_killed: false, returns: &[] },
        Version { api: "b", migration: Some("exit 1"), is_killed: false, returns: &[("api", 0, true)] },
        Version { api: "b", migration: None, is_killed: false, returns: &[("web", 0, false)] },
        Version { api: "b", migration: Some("echo repaired"), is_killed: false, returns: &[("web", 2, false)] },
        Version { api: "b", migration: None, is_killed: false, returns: &[("web", 2, false), ("web", 3, true)] },
        Version { api: "b", migration: Some("echo later"), is_killed: true, returns: &[("web", 2, false), ("web", 3, true)] },
    ];
    let serve = |word: &str| json!({ "entry": ["sh", "-c", format!("echo {word}; exec sleep infinity")] });
    let apps = |index: usize, Version { api, migration, .. }: &Version| {
        let task = migration.map(|script| ("migrate".to_owned(), json!({ "entry": ["sh", "-c", script], "run": "release" })));
        let processes = iter::once(("serve".to_owned(), serve(&index.to_string()))).chain(task).collect::<serde_json::Map<_, _>>();
        json!([{ "id": "app:web", "source": source(), "processes": processes }, { "id": "app:api", "source": source(), "processes": { "serve": serve(api) } }])
    };
    let first = versions.first().map(|version| apps(0, version)).ok_or("no version")?;
    Box::pin(prepared("return-tasks", (first.clone(), json!([]), None), async |trial| {
        let (definition, environment) = (trial.author.path().join("backend.ts"), trial.environment.to_string());
        let declared = fs_err::read_to_string(&definition)?;
        let (mut releases, mut wrong) = (Vec::<BTreeMap<&str, String>>::new(), Vec::new());
        for (index, version) in versions.iter().enumerate() {
            fs_err::write(&definition, declared.replace(&first.to_string(), &apps(index, version).to_string()))?;
            if version.is_killed {
                trial.machine.written();
                trial.machine.holding.send_replace(creates_application);
                let mut controller = trial.command(&trial.author, &["apply", &environment]).spawn()?;
                timeout(WITHIN, trial.machine.application_create()).await??;
                controller.kill().await?;
                trial.machine.holding.send_replace(|_| false);
            } else {
                timeout(WITHIN, trial.command(&trial.author, &["apply", &environment]).output()).await??;
            }
            let state = trial.state().await?;
            let release = |app: &'static str| Some((app, state.record(&format!("app:{app}/release").parse().ok()?)?.standing.as_ref()?.id.to_string()));
            releases.push(["web", "api"].into_iter().filter_map(release).collect());
            for &(app, to, is_allowed) in version.returns {
                let to_release = releases.get(to).and_then(|held| held.get(app)).ok_or_else(|| format!("{app} has no release in version {to}"))?;
                let planned = timeout(WITHIN, trial.command(&trial.author, &["rollback", &environment, "--to", to_release]).output()).await??;
                let refused = String::from_utf8_lossy(&planned.stderr).contains("ran a task after that release");
                if (planned.status.success(), refused) != (is_allowed, !is_allowed) {
                    wrong.push(format!("in version {index}, {app} to version {to}, allowed should be {is_allowed}: {}{}", planned.status, String::from_utf8_lossy(&planned.stderr)));
                }
            }
        }
        assert!(wrong.is_empty(), "{wrong:#?}");
        Ok(())
    }))
    .await
}

#[tokio::test]
async fn a_rollback_runs_no_task_again_that_its_release_finished() -> Result<(), Box<dyn Error>> {
    let serve = |word: &str| json!({ "entry": ["sh", "-c", format!("echo {word}; exec sleep infinity")] });
    let app = |processes: Value| json!([{ "id": "app:web", "source": source(), "processes": processes }]);
    let first = app(json!({ "serve": serve("one"), "migrate": { "entry": ["sh", "-c", "echo first"], "run": "release" } }));
    let second = app(json!({ "serve": serve("two") }));
    Box::pin(prepared("return-finished", (first.clone(), json!([]), None), async |trial| {
        let (definition, environment) = (trial.author.path().join("backend.ts"), trial.environment.to_string());
        let run = async |trial: &mut Trial, arguments: &[&str]| -> Result<usize, Box<dyn Error>> {
            succeeded(timeout(WITHIN, trial.command(&trial.author, arguments).output()).await??)?;
            Ok(trial.machine.written().iter().filter(|write| creates_application(write) && write.contains(".app.web.migrate")).count())
        };
        assert_eq!(run(trial, &["apply", &environment]).await?, 1, "the first release migrates");
        fs_err::write(&definition, fs_err::read_to_string(&definition)?.replace(&first.to_string(), &second.to_string()))?;
        assert_eq!(run(trial, &["apply", &environment]).await?, 0, "the second release states no task");
        assert_eq!(run(trial, &["rollback", "--apply", &environment]).await?, 0, "the migration of the first release has run");
        Ok(())
    }))
    .await
}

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
