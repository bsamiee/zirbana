use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::process::Output;
use std::sync::Arc;

use bollard::models::ContainerSummaryStateEnum::RUNNING;
use hyper::Method;
use rustix::process::{Pid, Signal, kill_process};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::timeout;
use zirbana_deployment::ownership::labelled;
use zirbana_docker::{Docker, Host, Label};
use zirbana_faults::{Broken, Fault, Line, sweep, wire};

use crate::support::BUSYBOX;
use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;

// --- [FIXTURES] ------------------------------------------------------------------------

fn serving(name: &str, revision: &str) -> Value {
    json!({
        "id": format!("container:{name}"), "image": BUSYBOX, "env": { "REVISION": revision }, "command": ["sh", "-c", "touch /tmp/ready; exec sleep 600"],
        "keep": { "ready": { "exec": ["test", "-e", "/tmp/ready"], "within": "20s" }, "stop": { "signal": "KILL" } }
    })
}

async fn held(docker: &Docker, trial: &Checkout) -> Result<BTreeMap<String, (String, bool, String)>, Box<dyn Error>> {
    let listed = docker.project_containers(&trial.project).await?.into_iter().map(|held| {
        let name = held.names?.into_iter().next()?.trim_start_matches('/').to_owned();
        Some((name, (labelled(held.labels.as_ref(), Label::Name)?.to_owned(), held.state == Some(RUNNING), held.id?)))
    });
    Ok(listed.collect::<Option<_>>().ok_or("Docker omitted a name, an ID or a label")?)
}

async fn applied(trial: &Checkout) -> Result<(), Box<dyn Error>> {
    let Output { status, stderr, .. } = trial.engine(&["apply"])?.output().await?;
    status.success().ok_or_else(|| format!("{status}\n{}", String::from_utf8_lossy_owned(stderr)).into())
}

async fn cut(line: &Arc<Line>, run: impl AsyncFn(&mut Command) -> Result<(), Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let Host::Socket(engine) = docker.host() else { return Err("the engine has no local socket".into()) };
    let trial = Checkout::new(&docker, "cut")?;
    trial.define(&json!({ "local": { "containers": [serving("web", "first"), serving("gone", "first")] } }))?;
    applied(&trial).await?;

    trial.define(&json!({ "local": { "containers": [serving("web", "second"), serving("new", "first")] } }))?;
    let socket = trial.home.path().join("docker.sock");
    let proxy = wire::http(&socket, engine, line, |method, _| *method != Method::GET && *method != Method::HEAD)?;
    run(trial.engine(&["apply"])?.env("DOCKER_HOST", format!("unix://{}", socket.display()))).await?;
    drop(proxy);
    let during = held(&docker, &trial).await?;
    assert!(during.values().any(|(identity, is_running, _)| *is_running && identity == "container:web"), "nothing serves: {during:?}");

    applied(&trial).await?;
    let after = held(&docker, &trial).await?;
    let wanted = ["new", "web"].map(|name| (trial.project.container_name(name), (format!("container:{name}"), true)));
    assert_eq!(after.iter().map(|(name, (identity, is_running, _))| (name.clone(), (identity.clone(), *is_running))).collect::<BTreeMap<_, _>>(), wanted.into(), "the next apply finishes the change");
    applied(&trial).await?;
    assert_eq!(held(&docker, &trial).await?, after, "a repeated apply changes nothing");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_apply_killed_after_any_docker_write_leaves_what_served_and_the_next_one_finishes_it() -> Result<(), Broken<Box<dyn Error>>> {
    sweep(Fault::KilledAfter, 4, async |line| {
        cut(line, async |command| {
            drop(line.until_killed(command.output()).await);
            Ok(())
        })
        .await
    })
    .await
    .map(drop)
}

#[tokio::test]
async fn an_apply_interrupted_at_any_docker_write_ends_soon_and_leaves_what_served() -> Result<(), Broken<Box<dyn Error>>> {
    sweep(Fault::Dropped, 4, async |line| {
        cut(line, async |command| {
            let mut apply = command.spawn()?;
            let pid = apply.id().and_then(|id| Pid::from_raw(id.cast_signed())).ok_or("the engine has no process ID")?;
            if line.until_killed(apply.wait()).await.is_none() {
                kill_process(pid, Signal::INT)?;
                timeout(Duration::from_secs(20), apply.wait()).await??;
            }
            Ok(())
        })
        .await
    })
    .await
    .map(drop)
}
