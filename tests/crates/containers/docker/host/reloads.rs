use core::{assert_matches, future::ready};

use nonempty_collections::nev;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::io::sink;
use zirbana_docker::projects::plan::Change;
use zirbana_docker::{
    ContainerSpec, DockerError, Project,
    containers::files::{FileUpdate, Upload, UploadChange},
    containers::is_running,
};
use zirbana_service_manager::supervision::{Reload, Signal};

use super::{Outcome, echoing, engine, planned, project, refusal, shell, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

const KEY: &str = "/etc/key";

fn keyed(text: &str, on_change: UploadChange) -> Vec<Upload> { vec![Upload { path: KEY.to_owned(), bytes: text.as_bytes().to_vec().into(), on_change, .. }] }

fn reloading(project: &Project, text: &str, command: &str) -> ContainerSpec {
    let reload = Reload::Command(nev!["sh".to_owned(), "-c".to_owned(), command.to_owned()]);
    ContainerSpec { uploads: keyed(text, UploadChange::Reload), reload, ..echoing(project, "web") }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_reload_whose_claim_ended_leaves_the_program_alone() -> Outcome<()> {
    const NOTE: &str = "echo reloaded >>/tmp/reloads";
    let (engine, project) = (engine()?, project("reload")?);
    let id = engine.converge(&reloading(&project, "first", NOTE)).await.map_err(shown)?;
    let fenced = engine.clone().fenced(|| Box::pin(ready(Err("the claim ended".into()))));
    assert_matches!(refusal(fenced.converge(&reloading(&project, "second", NOTE)).await)?, DockerError::Fenced(_));
    assert_eq!(String::from_utf8(engine.output(&id, shell("cat /etc/key; cat /tmp/reloads 2>/dev/null || :")).await?)?, "first");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_program_that_ends_on_its_new_file_runs_again_with_the_former_one(#[values("no", "unless-stopped")] restart: &str) -> Outcome<()> {
    const SERVE: &str = "load() { ! grep -q broken /etc/key || exit 1; cp /etc/key /tmp/loaded; }; trap load HUP; load; while :; do sleep 1 & wait; done";
    const RELOAD: &str = "until cmp -s /etc/key /tmp/loaded; do kill -HUP 1; sleep 0.1; done";
    let (engine, project) = (engine()?, project("reload")?);
    let spec = |text: &str| with_settings(reloading(&project, text, RELOAD), json!({ "Entrypoint": ["sh", "-c", SERVE], "HostConfig": { "RestartPolicy": { "Name": restart } } }));
    let id = engine.converge(&spec("first")?).await.map_err(shown)?;
    let refused = refusal(engine.converge(&spec("broken")?).await)?;
    assert!(engine.container(&id).await?.as_ref().is_some_and(is_running), "{refused:?}");
    assert_eq!(engine.output(&id, shell("cat /etc/key")).await?, b"first", "{refused:?}");
    assert_matches!(planned(&engine, &spec("first")?).await?, Change::Keep { files: None, run: None, .. });
    Ok(())
}

#[tokio::test]
async fn a_removal_from_a_paused_container_is_only_reported_when_the_file_is_gone() -> Outcome<()> {
    let (engine, project) = (engine()?, project("reload")?);
    let id = engine.converge(&ContainerSpec { uploads: keyed("first", UploadChange::Recreate), ..echoing(&project, "web") }).await.map_err(shown)?;
    engine.api().pause_container(&id).await?;
    let updated = engine.update_files(&project.namespace, &id, &FileUpdate { removed: [KEY.to_owned()].into(), .. }).await;
    let is_gone = engine.download_archive(&id, KEY, &mut sink()).await.is_err();
    assert_eq!(updated.is_ok(), is_gone, "{updated:?}");
    Ok(())
}

#[tokio::test]
async fn a_file_that_starts_to_need_a_reload_is_planned_once() -> Outcome<()> {
    let (engine, project) = (engine()?, project("reload")?);
    let spec = |on_change| ContainerSpec { uploads: keyed("first", on_change), ..echoing(&project, "web") };
    engine.converge(&spec(UploadChange::Keep)).await.map_err(shown)?;
    engine.converge(&spec(UploadChange::Reload)).await.map_err(shown)?;
    assert_matches!(planned(&engine, &spec(UploadChange::Reload)).await?, Change::Keep { files: None, run: None, .. });
    Ok(())
}

#[rstest]
#[case::the_first_process_ignores_it(json!({}), "exec sleep 600", false)]
#[case::an_init_hands_it_to_a_program_that_would_end(json!({ "Init": true }), "exec sleep 600", false)]
#[case::the_first_process_handles_it(json!({}), "trap : HUP; while :; do sleep 1 & wait; done", true)]
#[case::a_program_behind_an_init_handles_it(json!({ "Init": true }), "trap : HUP; while :; do sleep 1 & wait; done", true)]
#[tokio::test]
async fn a_file_changes_only_when_the_program_handles_the_signal_to_reload_it(#[case] host: Value, #[case] script: &str, #[case] is_handled: bool) -> Outcome<()> {
    let (engine, project) = (engine()?, project("reload")?);
    let spec = |text: &str| {
        let uploads = keyed(text, UploadChange::Reload);
        with_settings(ContainerSpec { uploads, ..echoing(&project, "web") }, json!({ "Entrypoint": ["sh", "-c", script], "HostConfig": host }))
    };
    let id = engine.converge(&spec("first")?).await.map_err(shown)?;
    let changed = engine.converge(&spec("second")?).await;
    assert_eq!(engine.output(&id, shell("cat /etc/key")).await?, if is_handled { b"second".as_slice() } else { b"first" }, "{changed:?}");
    if is_handled {
        assert_eq!(changed.map_err(shown)?, id);
    } else {
        assert_matches!(refusal(changed)?, DockerError::IgnoredSignal { signal: Signal::Hup, .. });
    }
    Ok(())
}
