//! Trial 02 of `docs/ARCHITECTURE.md` section 09, its plan half: a container of `local` the engine created, changed by hand, is planned as
//! that change from what the Docker driver observes by label (decisions 212, 213, and 218).
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. Each case creates the network and the
//! one container of its backend `zirbana-trial-<case>` from the planner's own bodies, as `apply` creates them, makes its change with the
//! `docker` program, and removes that container, named `zirbana.zirbana-trial-<case>.local.search`, and that network before it asserts.

use core::error::Error;
use core::slice;
use std::io;
use std::path::PathBuf;

use bollard::Docker;
use bollard::models::{ContainerUpdateBody, RestartPolicy, RestartPolicyNameEnum};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, RemoveContainerOptions};
use futures::TryStreamExt as _;
use rstest::rstest;
use tokio::process::Command;
use zirbana_document::{Container, decoded};
use zirbana_drivers::docker::{observed, reached};
use zirbana_planner::docker::{Change, Wanted, network, planned, wanted};
use zirbana_resolver::{Keep, Os, resolved};
use zirbana_types::Name;

/// The image every case runs, pinned by digest, so `plan` needs no registry (decision 217).
const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

/// What a case's change is made through.
type Changed = Result<(), Box<dyn Error>>;

/// Runs the `docker` program, failing where it exits other than 0.
async fn cli(arguments: &[&str]) -> Changed {
    let output = Command::new("docker").args(arguments).output().await?;
    output.status.success().ok_or_else(|| format!("docker {} ended with {}: {}", arguments.join(" "), output.status, String::from_utf8_lossy(&output.stderr)).into())
}

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> Result<PathBuf, Box<dyn Error>> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout)?.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// What the planner wants for the container `search` of backend `zirbana-trial-<case>`, running `BASE`.
fn search(case: &str) -> Result<(Name, Wanted), Box<dyn Error>> {
    let document =
        format!(r#"{{"schema":"{}","backend":"zirbana-trial-{case}","local":{{"containers":[{{"id":"container:search","image":"{BASE}","command":["sleep","3600"]}}]}}}}"#, env!("CARGO_PKG_VERSION"));
    let document = decoded(document.as_bytes())?;
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let resources = resolved(&document, system).map_err(|refusals| format!("refused at resolve: {refusals:?}"))?;
    let [container] = <[Container<Keep>; 1]>::try_from(resources.containers).map_err(|containers| format!("{} containers where the document declares one", containers.len()))?;
    let digest = BASE.rsplit_once('@').map(|(_, digest)| digest).ok_or("the base names no digest")?;
    Ok((document.backend.clone(), wanted(&document.backend, &container, system, digest)?))
}

/// What the planner plans from what the driver observes of a backend.
async fn plan(docker: &Docker, backend: &Name, search: &Wanted) -> Result<Vec<Change>, Box<dyn Error>> { Ok(planned(backend, slice::from_ref(search), &observed(docker, backend).await?)) }

/// Creates the network and the container `search` of backend `zirbana-trial-<case>` from the planner's bodies, makes a change by hand, and
/// returns the plan before and after it, with that container and network removed.
async fn around(case: &str, change: impl AsyncFnOnce(&Wanted) -> Changed) -> Result<[Vec<Change>; 2], Box<dyn Error>> {
    let (docker, (backend, search)) = (reached(&socket().await?)?, search(case)?);
    docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
    let project = network(&backend);
    let name = project.name.clone();
    docker.create_network(project).await?;
    let planned = async {
        docker.create_container(Some(CreateContainerOptions { name: Some(search.name.clone()), ..CreateContainerOptions::default() }), search.body.clone()).await?;
        let before = plan(&docker, &backend, &search).await?;
        change(&search).await?;
        Ok::<_, Box<dyn Error>>([before, plan(&docker, &backend, &search).await?])
    }
    .await;
    let removed = docker.remove_container(&search.name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await;
    let unnetworked = docker.remove_network(&name).await;
    let planned = planned?;
    removed?;
    unnetworked?;
    Ok(planned)
}

#[tokio::test]
async fn restart_policy_changed_by_hand_is_planned_as_an_update() -> Result<(), Box<dyn Error>> {
    let [before, after] = around("hand-update", async |search| cli(&["update", "--restart", "no", &search.name]).await).await?;
    let name = "zirbana.zirbana-trial-hand-update.local.search".to_owned();
    assert_eq!(before, [Change::Unchanged { name: name.clone() }], "the container as the engine creates it is planned unchanged");
    let policy = RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), maximum_retry_count: Some(0) };
    assert_eq!(
        after,
        [Change::Update { name, body: ContainerUpdateBody { restart_policy: Some(policy), ..ContainerUpdateBody::default() } }],
        "`docker update --restart no` is planned as an update back to `unless-stopped` (DESIGN 08.2[02] and [218])"
    );
    Ok(())
}

// Run on 2026-11-24 under Colima's Docker 29.5.2: the container made again with its project and name labels is planned as a recreate, the
// one made again with every label planned unchanged, since the plan compares its config-hash label and never its variables, and the one made
// again with no label planned as a create of a name Docker already holds, since observation finds a container by its project label alone.
#[rstest]
#[case::copying_every_label("hand-labelled", &["zirbana.project", "zirbana.name", "zirbana.config-hash", "zirbana.image", "zirbana.lifetime"])]
#[case::copying_its_project_and_name("hand-owned", &["zirbana.project", "zirbana.name"])]
#[case::copying_no_label("hand-bare", &[])]
#[tokio::test]
async fn container_created_again_by_hand_with_another_variable_is_planned_as_a_recreate(#[case] case: &str, #[case] copied: &[&str]) -> Result<(), Box<dyn Error>> {
    let [before, after] = around(case, async |search| {
        cli(&["rm", "--force", &search.name]).await?;
        let labels =
            search.body.labels.iter().flatten().filter(|(key, _)| copied.contains(&key.as_str())).flat_map(|(key, value)| ["--label".to_owned(), format!("{key}={value}")]).collect::<Vec<_>>();
        let network = format!("zirbana.zirbana-trial-{case}.local");
        let fixed = ["create", "--name", &search.name, "--network", &network, "--network-alias", "search", "--restart", "unless-stopped", "--log-driver", "local", "--stop-timeout", "10"];
        let arguments = fixed.into_iter().chain(labels.iter().map(String::as_str)).chain(["--env", "EXTRA=1", BASE, "sleep", "3600"]).collect::<Vec<_>>();
        cli(&arguments).await
    })
    .await?;
    let name = format!("zirbana.zirbana-trial-{case}.local.search");
    assert_eq!(before, [Change::Unchanged { name }], "the container as the engine creates it is planned unchanged");
    let (_, search) = search(case)?;
    assert_eq!(after, [Change::Recreate(search)], "a container made again by hand with `EXTRA=1` is planned as the wanted body created again (DESIGN [213] and [218])");
    Ok(())
}
