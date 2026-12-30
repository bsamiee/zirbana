use core::sync::atomic::{AtomicUsize, Ordering};
use core::{assert_matches, future::ready, time::Duration};
use std::collections::BTreeSet;
use std::io;

use nonempty_collections::nev;
use rstest::rstest;
use serde_json::json;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::health::Probe;
use zirbana_docker::containers::{Container, Revision};
use zirbana_docker::projects::plan::{Change, Plan, Policy};
use zirbana_docker::{ContainerSpec, DockerError, Project, Resource};
use zirbana_faults::Failpoint;
use zirbana_service_manager::supervision::{Reload, Signal};

use super::files::revisions;
use super::{BOUND, ENDING, Outcome, check, cut, echoing, engine, planned, project, refusal, shell, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

const IDLE: &str = "exec sleep 600";
const SERVE: &str = "load() { ! grep -q broken /etc/key || exit 1; cp /etc/key /tmp/loaded; }; trap load HUP; load; while :; do sleep 1 & wait; done";
const RELOAD: &str = "until cmp -s /etc/key /tmp/loaded; do kill -HUP 1; sleep 0.1; done";
const LOAD: &str = "cp /etc/key /tmp/loaded; ! grep -q broken /tmp/loaded";

fn keyed(project: &Project, name: &str, text: &str) -> ContainerSpec {
    let key = Upload { path: "/etc/key".to_owned(), bytes: text.as_bytes().to_vec().into(), on_change: UploadChange::Reload, .. };
    ContainerSpec { uploads: vec![key], ..echoing(project, name) }
}

fn reloading(project: &Project, text: &str, command: &str) -> ContainerSpec {
    ContainerSpec { reload: Reload::Command(nev!["sh".to_owned(), "-c".to_owned(), command.to_owned()]), ..keyed(project, "web", text) }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_reload_sends_no_write_after_its_fence_closed() -> Outcome<()> {
    let (engine, project, home) = (engine()?, project("reload")?, TempDir::new_in("/tmp")?);
    let id = engine.converge(&reloading(&project, "first", LOAD)).await.map_err(shown)?;
    for admitted in 0.. {
        let (writes, asked, text) = (Failpoint::off(), AtomicUsize::new(0), admitted.to_string());
        let (docker, _wire) = cut(home.path(), &writes)?;
        let fenced = docker.fenced(move || Box::pin(ready((asked.fetch_add(1, Ordering::Relaxed) < admitted).then_some(()).ok_or_else(|| io::Error::other("the claim ended")))));
        let next = reloading(&project, &text, LOAD);
        let reloaded = fenced.converge(&next).await;
        fenced.finished().await;
        if reloaded.is_ok() {
            assert!(admitted > 0, "a reload writes nothing");
            break;
        }
        assert_matches!(refusal(reloaded)?, DockerError::Fenced(_), "after {admitted} writes");
        assert_eq!(writes.calls(), admitted, "writes that reached Docker");
        assert_eq!(engine.converge(&next).await.map_err(shown)?, id, "the next owner goes on in the same container");
        assert_eq!(engine.output(&id, shell("cat /etc/key /tmp/loaded")).await?, text.repeat(2).as_bytes(), "the next owner after {admitted} writes");
    }
    Ok(())
}

#[rstest]
#[case::and_ends(SERVE, RELOAD, "no")]
#[case::and_ends_until_docker_restarts_it(SERVE, RELOAD, "unless-stopped")]
#[case::and_ends_once_the_former_one_is_back(
    "load() { [ -z \"$refused\" ] || exit 1; if grep -q broken /etc/key; then refused=1; else cp /etc/key /tmp/loaded; fi; }; trap load HUP; load; while :; do sleep 1 & wait; done",
    "kill -HUP 1; sleep 1; ! grep -q broken /etc/key",
    "no"
)]
#[tokio::test]
async fn a_program_that_refuses_its_new_file_runs_on_with_the_former_one(#[case] program: &str, #[case] reload: &str, #[case] restart: &str) -> Outcome<()> {
    let (engine, project) = (engine()?, project("reload")?);
    let spec = |text: &str| with_settings(reloading(&project, text, reload), json!({ "Entrypoint": ["sh", "-c", program], "HostConfig": { "RestartPolicy": { "Name": restart } } }));
    engine.converge(&spec("first")?).await.map_err(shown)?;
    engine.converge(&spec("second")?).await.map_err(shown)?;
    let refused = refusal(engine.converge(&spec("broken")?).await)?;
    let web = engine.container(&project.container_name("web")).await?;
    assert!(web.as_ref().is_some_and(Container::is_running), "nothing runs after {refused:?}: {:?}", web.map(|web| web.state));
    assert_eq!(engine.output(&project.container_name("web"), shell("cat /etc/key /tmp/loaded")).await?, b"secondsecond", "{refused:?}");
    assert_matches!(planned(&engine, &spec("second")?).await?, Change::Keep { files: None, run: None, .. });
    Ok(())
}

#[rstest]
#[case::and_goes_on("cp /etc/key /tmp/loaded; exec sleep 600", LOAD, true)]
#[case::and_ends(SERVE, RELOAD, false)]
#[tokio::test]
async fn a_program_that_refuses_an_update_gets_all_of_its_former_revision_back(#[case] program: &str, #[case] reload: &str, #[case] stays: bool) -> Outcome<()> {
    let (engine, project, home) = (engine()?, project("reload")?, TempDir::new_in("/tmp")?);
    let [first, second] = revisions(home.path()).await?;
    let spec = |revision: &Revision, key: &str| {
        let probe = Probe { check: Some(check("cmp -s /etc/key /tmp/loaded")), within: ENDING, .. };
        with_settings(ContainerSpec { revision: Some(revision.clone()), probe, ..reloading(&project, key, reload) }, json!({ "Entrypoint": ["sh", "-c", program] }))
    };
    let held = async |id: &str| Outcome::Ok(String::from_utf8(engine.output(id, shell("cat /app/main /etc/key /tmp/loaded; echo; ls -Ap /app")).await?)?);

    let id = engine.converge(&spec(&first, "first")?).await.map_err(shown)?;
    let refused = refusal(engine.converge(&spec(&second, "broken")?).await)?;
    let running = engine.container(&project.container_name("web")).await?.filter(Container::is_running).ok_or_else(|| format!("nothing runs after {refused:?}"))?.id;
    assert_eq!(held(&running).await?, "firstfirstfirst\ncache/\nmain\nonly-first\n", "after {refused:?}");
    assert_eq!(running == id, stays, "{running} runs in place of {id}, after {refused:?}");
    assert_matches!(planned(&engine, &spec(&first, "first")?).await?, Change::Keep { files: None, run: None, .. });

    assert_eq!(engine.converge(&spec(&second, "second")?).await.map_err(shown)?, running, "the container stays for an update its program takes");
    assert_eq!(held(&running).await?, "secondsecondsecond\ncache\nmain\nonly-second\n");
    Ok(())
}

#[tokio::test]
async fn a_file_changes_only_when_the_program_handles_the_signal_to_reload_it() -> Outcome<()> {
    const HANDLING: &str = "trap : HUP; until [ -e /tmp/crashed ]; do sleep 1 & wait; done; rm /tmp/crashed; exit 1";
    let programs = [("idle", IDLE, false), ("idle-behind-an-init", IDLE, true), ("handling", HANDLING, false), ("handling-behind-an-init", HANDLING, true)];
    let (engine, project) = (engine()?, project("reload")?);
    let apply = async |text: &str| {
        let specs = programs.map(|(name, script, init)| {
            with_settings(keyed(&project, name, text), json!({ "Entrypoint": ["sh", "-c", script], "HostConfig": { "Init": init, "RestartPolicy": { "Name": "unless-stopped" } } }))
        });
        let (specs, observed) = (specs.into_iter().collect::<Outcome<Vec<_>>>()?, engine.observe_project(&project, BOUND).await.map_err(shown)?);
        Outcome::Ok(engine.apply_plan(Plan::new(&specs, &[], &observed, &Policy::default())?, BOUND).await)
    };
    let started = apply("first").await?.map_err(shown)?;
    let ids = programs.map(|(name, ..)| started.get(&Resource::Container(project.container_name(name))).cloned().unwrap_or_default());
    let refused = apply("second").await?.err().map_or_default(Vec::from).into_iter().map(|failure| match failure {
        DockerError::IgnoredSignal { container, signal: Signal::Hup } => Ok(container),
        other => Err(other),
    });
    let [idle, idle_behind, handling, handling_behind] = &ids;
    assert_eq!(refused.collect::<Result<BTreeSet<_>, _>>()?, BTreeSet::from([idle.clone(), idle_behind.clone()]), "containers whose program would end or never notice");
    for (id, text) in [(idle, b"first".as_slice()), (idle_behind, b"first"), (handling, b"second"), (handling_behind, b"second")] {
        assert_eq!(engine.output(id, shell("cat /etc/key")).await?, text, "{programs:?} run as {ids:?}");
    }
    let begun = engine.container(handling).await?.and_then(|container| container.started);
    engine.output(handling, shell("touch /tmp/crashed")).await?;
    let restarted = async {
        while engine.container(handling).await?.is_none_or(|container| !container.is_running() || container.started == begun) {
            sleep(Duration::from_millis(100)).await;
        }
        Outcome::Ok(())
    };
    timeout(ENDING, restarted).await.map_err(|_| "Docker leaves a program down that crashed after it reloaded a file")??;
    Ok(())
}
