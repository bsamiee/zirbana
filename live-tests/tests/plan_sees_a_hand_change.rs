//! Trial 02 of `docs/ARCHITECTURE.md` section 09, its plan half: a container of `local` the engine created, changed by hand, is planned as
//! that change from what the Docker driver observes by label and lists by name (decisions 212, 213, and 218): an update by hand as an update, a
//! memory limit set by hand as a recreate, a container made again by hand under the project's label alone as a recreate, one made again under
//! every label as unchanged, since its labels are the record, and a name held by a container with no label refused at planning.
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. Each case creates the network and the
//! one container of its backend `zirbana-trial-<case>` from the planner's own bodies, as `apply` creates them, makes its change with the
//! `docker` program, and removes that container, named `zirbana.zirbana-trial-<case>.local.search`, and that network before it asserts.

#![feature(exit_status_error)]

use core::error::Error;
use core::{iter, slice};
use std::io;
use std::process::Stdio;

use bollard::models::{ContainerUpdateBody, RestartPolicy, RestartPolicyNameEnum};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, RemoveContainerOptions};
use futures::TryStreamExt as _;
use nonempty_collections::{NEVec, nev};
use tokio::process::Command;
use zirbana_document::{Container, DocumentError, decoded};
use zirbana_drivers::docker::{DriverError, observed, reached};
use zirbana_planner::docker::{Change, HeldError, Steps, Wanted, network, planned, wanted};
use zirbana_resolver::{Keep, Os, resolved};
use zirbana_types::{Name, Refusal};

/// The image every case runs, pinned by digest, so `plan` needs no registry (decision 217).
const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

/// The digest `BASE` pins.
const DIGEST: &str = "sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

/// The steps of a plan, or each wanted name a container outside the project holds.
type Planned = Result<Steps, NEVec<HeldError>>;

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Unplanned {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("the resolver refused the document: {0:?}")]
    Resolved(NEVec<Refusal>),
    #[error("{0} containers where the document declares one")]
    Containers(usize),
    #[error(transparent)]
    Wanted(#[from] serde_json::Error),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// Runs the `docker` program, its errors written where the case's are, returning what it printed, and failing where it exits other than 0.
async fn cli(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("docker").args(arguments).stderr(Stdio::inherit()).output().await?;
    output.status.exit_ok().map_err(io::Error::other)?;
    Ok(String::from_utf8(output.stdout).map_err(io::Error::other)?.trim_end().to_owned())
}

/// What the planner wants for the container `search` of backend `zirbana-trial-<case>`, running `BASE`.
fn search(case: &str) -> Result<(Name, Wanted), Unplanned> {
    let document =
        format!(r#"{{"schema":"{}","backend":"zirbana-trial-{case}","local":{{"containers":[{{"id":"container:search","image":"{BASE}","command":["sleep","3600"]}}]}}}}"#, env!("CARGO_PKG_VERSION"));
    let document = decoded(document.as_bytes())?;
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let resources = resolved(&document, system).map_err(Unplanned::Resolved)?;
    let [container] = <[Container<Keep>; 1]>::try_from(resources.containers).map_err(|containers| Unplanned::Containers(containers.len()))?;
    Ok((document.backend.clone(), wanted(&document.backend, &container, system, DIGEST, None)?))
}

/// Creates the network and the container `search` of backend `zirbana-trial-<case>` from the planner's bodies, makes a change by hand, and
/// returns what the change printed and the plan before and after it, with that container and network removed.
///
/// Docker of this computer is the daemon at the socket of the `docker` program's current context.
async fn around(case: &str, change: impl AsyncFnOnce(&Wanted) -> io::Result<String>) -> Result<(String, [Planned; 2]), Unplanned> {
    let host = cli(&["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).await?;
    let socket = host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?;
    let (docker, (backend, search)) = (reached(socket.as_ref())?, search(case)?);
    let plan = async || {
        let (containers, networks, listed) = observed(&docker, &backend).await?;
        Ok::<_, Unplanned>(planned(&backend, slice::from_ref(&search), &containers, &networks, &listed))
    };
    docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
    let project = network(&backend);
    let name = project.name.clone();
    docker.create_network(project).await?;
    let planned = async {
        docker.create_container(Some(CreateContainerOptions { name: Some(search.name.clone()), ..CreateContainerOptions::default() }), search.body.clone()).await?;
        let before = plan().await?;
        let printed = change(&search).await?;
        Ok::<_, Unplanned>((printed, [before, plan().await?]))
    }
    .await;
    let removed = docker.remove_container(&search.name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await;
    let unnetworked = docker.remove_network(&name).await;
    let planned = planned?;
    removed?;
    unnetworked?;
    Ok(planned)
}

/// Makes the container `search` of backend `zirbana-trial-<case>` again by hand with `EXTRA=1` and these of its labels, as the engine's body
/// states it otherwise, and returns the id Docker gives it and the plan before and after.
async fn recreated(case: &str, copied: &[&str]) -> Result<(String, [Planned; 2]), Unplanned> {
    around(case, async |search| {
        cli(&["rm", "--force", &search.name]).await?;
        let labels = search.body.labels.iter().flatten().filter(|(key, _)| copied.contains(&key.as_str()));
        let labels = labels.flat_map(|(key, value)| ["--label".to_owned(), format!("{key}={value}")]).collect::<Vec<_>>();
        let network = format!("zirbana.zirbana-trial-{case}.local");
        let fixed = ["create", "--name", &search.name, "--network", &network, "--network-alias", "search", "--restart", "unless-stopped", "--log-driver", "local", "--stop-timeout", "10"];
        cli(&iter::chain(fixed, labels.iter().map(String::as_str)).chain(["--env", "EXTRA=1", BASE, "sleep", "3600"]).collect::<Vec<_>>()).await
    })
    .await
}

/// The plan of a container the engine created, before any change by hand.
fn kept(case: &str) -> Steps { Steps { wanted: vec![Change::Unchanged { name: format!("zirbana.zirbana-trial-{case}.local.search") }], ..Steps::default() } }

#[tokio::test]
async fn restart_policy_changed_by_hand_is_planned_as_an_update() -> Result<(), Box<dyn Error>> {
    let (_, [before, after]) = around("hand-update", async |search| cli(&["update", "--restart", "no", &search.name]).await).await?;
    assert_eq!(before, Ok(kept("hand-update")), "the container as the engine creates it is planned unchanged");
    let policy = RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), maximum_retry_count: Some(0) };
    let update = Change::Update { name: "zirbana.zirbana-trial-hand-update.local.search".to_owned(), body: ContainerUpdateBody { restart_policy: Some(policy), ..ContainerUpdateBody::default() } };
    assert_eq!(after, Ok(Steps { wanted: vec![update], ..Steps::default() }), "`docker update --restart no` is planned as an update back to `unless-stopped` (DESIGN 08.2[02] and [218])");
    Ok(())
}

#[tokio::test]
async fn memory_limit_set_by_hand_is_planned_as_a_recreate() -> Result<(), Box<dyn Error>> {
    let (_, [before, after]) = around("hand-limit", async |search| cli(&["update", "--memory", "64m", "--memory-swap", "64m", &search.name]).await).await?;
    assert_eq!(before, Ok(kept("hand-limit")), "the container as the engine creates it is planned unchanged");
    let ((_, search), pull) = (search("hand-limit")?, Change::Pull { image: BASE.to_owned(), digest: DIGEST.to_owned() });
    assert_eq!(
        after,
        Ok(Steps { prepared: vec![pull], wanted: vec![Change::Recreate(search)], cleared: vec![] }),
        "DESIGN [218]: a limit Docker holds and no row wants, which no update clears, is planned as a recreate"
    );
    Ok(())
}

#[tokio::test]
async fn container_made_again_by_hand_under_its_project_label_alone_is_planned_as_a_recreate() -> Result<(), Box<dyn Error>> {
    let (_, [before, after]) = recreated("hand-owned", &["zirbana.project", "zirbana.name"]).await?;
    assert_eq!(before, Ok(kept("hand-owned")), "the container as the engine creates it is planned unchanged");
    let ((_, search), pull) = (search("hand-owned")?, Change::Pull { image: BASE.to_owned(), digest: DIGEST.to_owned() });
    assert_eq!(
        after,
        Ok(Steps { prepared: vec![pull], wanted: vec![Change::Recreate(search)], cleared: vec![] }),
        "a container made again by hand lacks the config-hash label, so the wanted body is created again (DESIGN [213] and [218])"
    );
    Ok(())
}

#[tokio::test]
async fn container_made_again_by_hand_under_every_label_is_planned_as_unchanged() -> Result<(), Box<dyn Error>> {
    let (_, [before, after]) = recreated("hand-labelled", &["zirbana.project", "zirbana.name", "zirbana.config-hash", "zirbana.image", "zirbana.lifetime"]).await?;
    assert_eq!(before, Ok(kept("hand-labelled")), "the container as the engine creates it is planned unchanged");
    assert_eq!(
        after,
        Ok(kept("hand-labelled")),
        "a container's labels are its record, and the plan reads its configuration from its config-hash label alone, so `EXTRA=1` under copied labels is unseen"
    );
    Ok(())
}

#[tokio::test]
async fn name_made_again_by_hand_with_no_label_fails_the_plan_naming_its_holder() -> Result<(), Box<dyn Error>> {
    let (id, [before, after]) = recreated("hand-bare", &[]).await?;
    assert_eq!(before, Ok(kept("hand-bare")), "the container as the engine creates it is planned unchanged");
    let held = HeldError { name: "zirbana.zirbana-trial-hand-bare.local.search".to_owned(), id: id.get(..12).unwrap_or(&id).to_owned() };
    assert_eq!(after, Err(nev![held]), "a wanted name held by a container with no project label fails `plan`, naming that container, and the engine removes and renames nothing it did not make");
    Ok(())
}
