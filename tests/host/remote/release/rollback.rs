use core::assert_matches;
use core::error::Error;
use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bollard::models::ExecConfig;
use hyper::{Method, Uri};
use rstest::rstest;
use rustix::process::Signal;
use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::reference::{Address, Segment};
use zirbana::{decoding::read, literal, names::Name};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::definition::Definition;
use zirbana_deployment::host::{Host, Run};
use zirbana_deployment::releases::rollback::{self, RestoreError};
use zirbana_faults::{Fault, Line};
use zirbana_provisioning::record::Record;

use super::placement;
use crate::support::machine::{Machine, WITHIN, app, unrouted, with};
use crate::support::{interrupt_worker, succeeded};

// --- [TYPES] ---------------------------------------------------------------------------

struct Version {
    api: &'static str,
    web: Option<&'static [(&'static str, u8)]>,
    is_killed: bool,
    returns: &'static [(&'static str, usize, bool)],
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn creates_migration(method: &Method, uri: &Uri) -> bool {
    *method == Method::POST && uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains(".app.web.migrate"))
}

async fn rollback_plan(host: &Host, release: Uuid) -> Result<rollback::Rollback, DeploymentError> {
    let run = Run::new("rollback", host.started);
    let definition = Definition::load(&run, host).await?;
    Box::pin(rollback::plan(&run, definition.document(), &literal!(Name, "production"), host, Some(release))).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_app_returns_to_a_release_unless_one_of_its_own_tasks_ran_since() -> Result<(), Box<dyn Error>> {
    let versions = [
        Version { api: "a", web: Some(&[("migrate", 0)]), is_killed: false, returns: &[] },
        Version { api: "b", web: Some(&[("migrate", 1)]), is_killed: false, returns: &[("api", 0, true), ("web", 0, false)] },
        Version { api: "b", web: Some(&[]), is_killed: false, returns: &[("web", 0, false)] },
        Version { api: "b", web: Some(&[("migrate", 0)]), is_killed: false, returns: &[("web", 2, false)] },
        Version { api: "b", web: Some(&[]), is_killed: false, returns: &[("web", 2, false), ("web", 3, true)] },
        Version { api: "b", web: Some(&[("migrate", 0)]), is_killed: true, returns: &[("web", 2, false), ("web", 3, true)] },
        Version { api: "b", web: Some(&[("migrate", 0), ("verify", 1)]), is_killed: false, returns: &[("web", 3, false), ("web", 4, false)] },
        Version { api: "b", web: None, is_killed: false, returns: &[("web", 4, false)] },
    ];
    let storage = json!({ "mounts": { "/history": "volume:history" } });
    let apps = |index: usize, Version { api, web, .. }: &Version| {
        let web = web.map(|tasks| {
            let tasks = tasks.iter().map(|&(name, status)| {
                let script = format!("echo '{}' >> /history/tasks && exit {status}", json!([index, name]));
                (name.to_owned(), with(json!({ "entry": ["sh", "-c", script], "run": "release" }), &storage))
            });
            let processes = iter::once(("serve".to_owned(), unrouted(&index.to_string()))).chain(tasks).collect();
            app("web", &json!({}), &Value::Object(processes))
        });
        Value::Array(web.into_iter().chain([app("api", &json!({}), &json!({ "serve": with(unrouted(api), &storage) }))]).collect())
    };
    let machine = Machine::with_engine("return-tasks").await?;
    let (mut releases, mut effects) = (BTreeMap::new(), Vec::new());
    let migration = "app:web/process:migrate".parse::<Address>()?;
    let reader = machine.project.container_name("app.api.serve.1");
    for (index, version) in versions.iter().enumerate() {
        let placed = with(json!({ "volumes": [{ "id": "volume:history" }] }), &version.web.map_or(Value::Null, |_| placement()));
        machine.define(&apps(index, version), &placed)?;
        let tasks = version.web.unwrap_or_default();
        let failed = tasks.iter().find(|(_, status)| *status != 0);
        let web = version.web.is_some() && !version.is_killed && failed.is_none();
        let api = versions.iter().take(index).next_back().is_none_or(|previous| previous.api != version.api);
        let published = web.then_some("web").into_iter().chain(api.then_some("api")).collect::<BTreeSet<_>>();
        if version.is_killed {
            let line = Arc::new(Line::new(Fault::KilledBefore, 0));
            machine.through(&line, creates_migration)?;
            assert!(interrupt_worker(&line, &mut machine.engine(&["apply", "production"]), Signal::KILL).await?, "the release ends before its migration starts");
            machine.reconnect()?;
        } else {
            let report = machine.apply().await?;
            assert_eq!(report.released.iter().map(String::as_str).collect::<BTreeSet<_>>(), published, "version {index}: {report:?}");
            match failed {
                Some((name, _)) => {
                    let task = format!("app:web/process:{name}");
                    assert!(!report.failures.is_empty(), "{report:?}");
                    assert!(report.withheld.get("app:web/process:serve").is_some_and(|needs| needs.keys().eq([&task])), "{report:?}");
                }
                None => report.whole()?,
            }
            effects.extend(tasks.iter().map(|&(name, _)| (index, name.to_owned())));
        }
        let command = ExecConfig { cmd: Some(["cat", "/history/tasks"].map(str::to_owned).into()), ..ExecConfig::default() };
        let writes = String::from_utf8(machine.docker.output(&reader, command).await?)?;
        let ran = writes.lines().map(|line| read::<(usize, String)>(line.as_bytes())).collect::<Result<Vec<_>, _>>()?;
        assert_eq!(ran, effects, "version {index}");
        let state = machine.state().await?;
        for app in published {
            let address = Address::from(Segment::App(Name::try_new(app)?)).child(Segment::Release);
            let release = state.record(&address).and_then(Record::basis).ok_or_else(|| format!("missing {address} for version {index}"))?;
            releases.insert((app, index), release);
        }
        for &(app, to, is_allowed) in version.returns {
            let target = *releases.get(&(app, to)).ok_or_else(|| format!("{app} has no release in version {to}"))?;
            if is_allowed {
                let mut rollback = machine.engine(&["rollback", "production", "--to", &target.to_string(), "--json"]);
                let plan: rollback::Rollback = read(succeeded(timeout(WITHIN, rollback.output()).await??)?.as_bytes())?;
                assert_eq!(plan.apps().get(&Name::try_new(app)?).and_then(|app| app.to), Some(target));
            } else {
                let refused = rollback_plan(&machine.host()?, target).await;
                assert_matches!(refused, Err(DeploymentError::Foreign(error)) if matches!(error.downcast_ref(), Some(RestoreError::UnresolvedEffects(owner)) if **owner == migration));
            }
        }
    }
    Ok(())
}

#[rstest]
#[case::it_left_the_definition("return-finished", json!({}), 0)]
#[case::it_became_a_process("return-changed", json!({ "migrate": unrouted("running") }), 1)]
#[tokio::test]
async fn a_rollback_runs_no_task_again_that_its_release_finished(#[case] case: &str, #[case] beside: Value, #[case] started: usize) -> Result<(), Box<dyn Error>> {
    let version = |word: &str, tasks: Value| json!([app("web", &json!({}), &with(tasks, &json!({ "serve": unrouted(word) })))]);
    let first = version("one", json!({ "migrate": { "entry": ["sh", "-c", "echo first"], "run": "release" } }));
    let (machine, line) = (Machine::with_engine(case).await?, Arc::new(Line::intact()));
    machine.through(&line, creates_migration)?;
    let run = async |arguments: &[&str]| -> Result<usize, Box<dyn Error>> {
        let before = line.met();
        succeeded(timeout(WITHIN, machine.engine(arguments).output()).await??)?;
        Ok(line.met() - before)
    };
    machine.define(&first, &placement())?;
    assert_eq!(run(&["apply", "production"]).await?, 1, "the first release migrates");
    machine.define(&version("two", beside), &placement())?;
    assert_eq!(run(&["apply", "production"]).await?, started, "the second release states no task");
    assert_eq!(run(&["rollback", "--apply", "production"]).await?, 0, "the migration of the first release has run");
    Ok(())
}

#[tokio::test]
async fn a_rollback_never_changes_a_schema() -> Result<(), Box<dyn Error>> {
    const FIRST: &str = "create table note (id int primary key);";
    const SECOND: &str = "create table note (id int primary key, body text);";
    const UNAPPLIED: &str = "create table note (id int primary key, body text, unapplied text);";
    let machine = Machine::with_engine("return-schema").await?;
    let resources = json!({ "db": { "postgres": { "structure": { "folder": "sql", "allow": ["drop-column"] } } } });
    let (environment, folder) = ("production", machine.author.path().join("sql"));
    fs_err::create_dir(&folder)?;
    let run = async |arguments: &[&str]| -> Result<_, Box<dyn Error>> { Ok(timeout(WITHIN, machine.engine(arguments).output()).await??) };
    let schema = |text: &str| fs_err::write(folder.join("note.sql"), text);
    let columns = async || -> Result<Vec<String>, Box<dyn Error>> {
        let columns = "SELECT attname::text FROM pg_attribute WHERE attrelid = 'note'::regclass AND attnum > 0 AND NOT attisdropped ORDER BY attnum";
        Ok(sqlx::query_scalar(columns).fetch_all(&mut machine.postgres("web_db").await?).await?)
    };
    for (word, text) in [("one", FIRST), ("two", SECOND), ("three", SECOND)] {
        schema(text)?;
        machine.define(&json!([app("web", &resources, &json!({ "serve": unrouted(word) }))]), &placement())?;
        machine.converge().await?;
    }
    let first = machine.state().await?.history().last().ok_or("no first release")?.release.revision.id;
    let applied = columns().await?;
    assert_eq!(applied, ["id", "body"]);
    schema(FIRST)?;
    let database = "app:web/database:db".parse::<Address>()?;
    let refused = rollback_plan(&machine.host()?, first).await;
    assert_matches!(refused, Err(DeploymentError::Foreign(error)) if matches!(error.downcast_ref(), Some(RestoreError::Schema(owner)) if **owner == database));
    assert_eq!(columns().await?, applied);

    schema(UNAPPLIED)?;
    succeeded(run(&["rollback", "--apply", environment]).await?)?;
    assert_eq!(columns().await?, applied);

    schema(SECOND)?;
    succeeded(run(&["rollback", "--out", "back.json", environment]).await?)?;
    schema(UNAPPLIED)?;
    succeeded(run(&["apply", "--plan", "back.json"]).await?)?;
    assert_eq!(columns().await?, applied);
    Ok(())
}
