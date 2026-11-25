//! Apply of `local` on real Docker: the planner's steps, carried out by the executor through the Docker driver in their order and under a bound,
//! pull an image by its tag at the digest `plan` read, create the project's network and its containers, start each whose `start` is `'boot'`,
//! recreate, update in place, and remove what the document no longer holds, a running ephemeral container among them, and leave a plan with
//! nothing to do, a pull that finds another digest than the plan's fails naming both, an image written with no tag is pulled at `latest` alone,
//! a plan whose containers removed themselves since it was made is carried out, and a removal waits out a stop that outlasts the client's own
//! timeout (decisions 213, 216 to 219, 380, 398, 401, 405, 406, and 428).
//! The order and the bound of the executor's steps are tested with no Docker in `tests/src/executor.rs`.
//!
//! Docker of this computer is the daemon of the `docker` program's current context, a Lima guest's on a Mac. Each case's backend is
//! `zirbana-trial-<case>`, so its containers are `zirbana.zirbana-trial-<case>.local.<name>` and its network `zirbana.zirbana-trial-<case>.local`,
//! and each case removes every container and network of its project before it asserts. The case that pulls by tag removes `TAG` before and
//! after it, and the case of an image with no tag removes every image of its repository before and after it.

#![feature(exit_status_error)]

use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;

use bollard::models::{ContainerCreateBody, ContainerInspectResponse, RestartPolicyNameEnum};
use bollard::query_parameters::{RemoveImageOptions, WaitContainerOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use nonempty_collections::{NEVec, nev};
use tokio::process::Command;
use zirbana_document::{Document, DocumentError, decoded};
use zirbana_drivers::docker::{Docker, DriverError, changed, digest, observed, reached};
use zirbana_executor::applied;
use zirbana_planner::docker::{Change, HeldError, Image, Route, Steps, planned, wanted};
use zirbana_resolver::resolved;
use zirbana_types::{Os, Refusal};

/// An image pinned by digest, which `plan` reads with no registry.
const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

/// Changes of one step carried out at once.
const BOUND: NonZero<usize> = NonZero::new(2).unwrap();

/// What a case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Unapplied {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("the resolver refused the document: {0:?}")]
    Resolved(NEVec<Refusal>),
    #[error(transparent)]
    Wanted(#[from] serde_json::Error),
    #[error("a container outside the project holds a wanted name: {0:?}")]
    Held(NEVec<HeldError>),
    #[error("apply failed: {0:?}")]
    Applied(NEVec<DriverError>),
    #[error("the first plan pulls no image")]
    Unpulled,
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
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> io::Result<PathBuf> {
    let host = cli(&["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).await?;
    let host = host.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// A document of backend `zirbana-trial-<case>` whose `local` holds these containers.
fn local(case: &str, containers: &str) -> Result<Document, DocumentError> {
    decoded(format!(r#"{{"schema":"{}","backend":"zirbana-trial-{case}","local":{{"containers":[{containers}]}}}}"#, env!("CARGO_PKG_VERSION")).as_bytes())
}

/// The steps of a document's `local`, from the digest of each image, what is wanted, and what the driver observes, each step in one order, and
/// failing where a container outside the project holds a wanted name.
async fn plan(docker: &Docker, document: &Document) -> Result<Steps, Unapplied> {
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let containers = resolved(document, system).map_err(Unapplied::Resolved)?.containers;
    let wanted = stream::iter(containers)
        .then(async |container| Ok::<_, Unapplied>(wanted(&document.backend, &container, ContainerCreateBody::default(), system, &digest(docker, &container.image).await?, None)?))
        .try_collect::<Vec<_>>()
        .await?;
    let (held, networks, listed, volumes) = observed(docker, &document.backend).await?;
    // The changes of one step in one order, by the image or name each acts on, since no line orders the changes of a step.
    let sorted = |mut step: Vec<Change>| {
        step.sort_by_cached_key(|change| match change {
            Change::CreateNetwork(created) => created.name.clone(),
            Change::Create(made) | Change::Recreate(made) => made.name.clone(),
            Change::Pull(Image { name, digest: _, routes: _ })
            | Change::RemoveNetwork { name }
            | Change::CreateVolume { name, body: _ }
            | Change::Update { name, body: _ }
            | Change::Unchanged { name }
            | Change::Remove { name } => name.clone(),
        });
        step
    };
    let Steps { prepared, wanted: kept, pooled, cleared } = planned(&document.backend, &wanted, &[], &held, &networks, &listed, &volumes).map_err(Unapplied::Held)?;
    Ok(Steps { prepared: sorted(prepared), wanted: sorted(kept), pooled: sorted(pooled), cleared: sorted(cleared) })
}

/// Removes every container and network of backend `zirbana-trial-<case>` by its project label, and each container named under its project.
async fn cleared(case: &str) -> io::Result<()> {
    let label = format!("label=zirbana.project=zirbana-trial-{case}.local");
    let named = format!("name=^/zirbana\\.zirbana-trial-{case}\\.local\\.");
    let containers = [cli(&["ps", "--all", "--quiet", "--filter", &label]).await?, cli(&["ps", "--all", "--quiet", "--filter", &named]).await?].concat();
    // A container of the project is listed by both filters.
    let containers = containers.split_whitespace().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
    if !containers.is_empty() {
        cli(&[["rm", "--force", "--volumes"].as_slice(), &containers].concat()).await?;
    }
    let networks = cli(&["network", "ls", "--quiet", "--filter", &label]).await?;
    let networks = networks.split_whitespace().collect::<Vec<_>>();
    if !networks.is_empty() {
        cli(&[["network", "rm"].as_slice(), &networks].concat()).await?;
    }
    Ok(())
}

/// Whether a held container runs.
fn running(held: &ContainerInspectResponse) -> Option<bool> { held.state.as_ref()?.running }

#[tokio::test]
async fn apply_creates_recreates_updates_and_removes_until_its_plan_is_empty() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply";
    // An image by its tag alone, which no other case reads, so `plan` asks its registry for its digest and `apply` pulls it.
    const TAG: &str = "busybox:1.37.0-uclibc";
    let docker = reached(&socket().await?)?;
    let unpulled = async || match docker.remove_image(TAG, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await {
        Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    };
    unpulled().await?;
    cleared(CASE).await?;
    let first = format!(
        r#"{{"id":"container:search","image":"{TAG}","command":["sleep","3600"],"keep":{{"ready":{{"exec":["true"],"within":"20s"}}}}}},
        {{"id":"container:cache","image":"{TAG}","command":["sleep","3600"],"keep":{{"start":"manual","restart":"always"}}}},
        {{"id":"container:old","image":"{TAG}","command":["sleep","3600"]}},
        {{"id":"container:temp","image":"{TAG}","command":["sleep","3600"],"lifetime":"ephemeral","keep":{{"restart":"never"}}}}"#
    );
    let second = format!(
        r#"{{"id":"container:search","image":"{TAG}","command":["sleep","3600"],"env":{{"EXTRA":"1"}},"keep":{{"ready":{{"exec":["true"],"within":"20s"}}}}}},
        {{"id":"container:cache","image":"{TAG}","command":["sleep","3600"],"keep":{{"start":"manual","restart":"never"}}}}"#
    );
    let (first, second, last) = (local(CASE, &first)?, local(CASE, &second)?, local(CASE, "")?);
    let name = |container: &str| format!("zirbana.zirbana-trial-{CASE}.local.{container}");
    let unchanged = |containers: &[&str]| Steps { wanted: containers.iter().map(|container| Change::Unchanged { name: name(container) }).collect(), ..Steps::default() };
    let inspected = async |container: &str| docker.inspect_container(&name(container), None).await;
    let apply = async |document: &Document| applied(|change| changed(&docker, change), BOUND, plan(&docker, document).await?).await.map_err(Unapplied::Applied);
    let run = Box::pin(async {
        let steps = plan(&docker, &first).await?;
        let read = steps.prepared.iter().find_map(|change| match change {
            Change::Pull(Image { name: _, digest, routes: _ }) => Some(digest.clone()),
            Change::CreateNetwork(_)
            | Change::RemoveNetwork { name: _ }
            | Change::CreateVolume { name: _, body: _ }
            | Change::Create(_)
            | Change::Recreate(_)
            | Change::Update { name: _, body: _ }
            | Change::Unchanged { name: _ }
            | Change::Remove { name: _ } => None,
        });
        let read = read.ok_or(Unapplied::Unpulled)?;
        applied(|change| changed(&docker, change), BOUND, steps).await.map_err(Unapplied::Applied)?;
        let pulled = docker.inspect_image(TAG).await?.repo_digests.unwrap_or_default();
        let made = (inspected("search").await?, inspected("cache").await?, inspected("temp").await?);
        let after_first = plan(&docker, &first).await?;
        // Started by hand, so its removal stops it first and Docker removes it at that stop (decision 406).
        cli(&["start", &name("temp")]).await?;
        apply(&second).await?;
        let (search, cache) = (inspected("search").await?, inspected("cache").await?);
        let (held_second, _, _, _) = observed(&docker, &first.backend).await?;
        let after_second = (plan(&docker, &second).await?, search, cache, held_second.into_iter().filter_map(|held| held.name).collect::<Vec<_>>());
        apply(&last).await?;
        let (containers, networks, _, _) = observed(&docker, &first.backend).await?;
        let networks = networks.iter().filter(|held| held.labels.as_ref().and_then(|labels| labels.get("zirbana.project")).is_some_and(|project| *project == format!("zirbana-trial-{CASE}.local")));
        Ok::<_, Unapplied>((read, pulled, made, after_first, after_second, plan(&docker, &last).await?, containers.len(), networks.count()))
    })
    .await;
    let (removed, unpulled) = (cleared(CASE).await, unpulled().await);
    let (read, pulled, (made_search, made_cache, made_temp), first_plan, (second_plan, search, cache, mut names), last_plan, containers, networks) = run?;
    removed?;
    unpulled?;
    assert!(pulled.iter().any(|held| held.ends_with(&format!("@{read}"))), "DESIGN [217]: {TAG} pulled at {read}, the digest `plan` read, where Docker holds {pulled:?}");
    assert_eq!(first_plan, unchanged(&["cache", "old", "search", "temp"]), "a plan after the first apply has nothing to do");
    let made = [&made_search, &made_cache, &made_temp].map(running);
    assert_eq!(made, [Some(true), Some(false), Some(false)], "DESIGN [405] and [406]: `'boot'` is started once created, and `'manual'` and ephemeral left stopped");
    assert_eq!(made_temp.host_config.and_then(|host| host.auto_remove), Some(true), "DESIGN [406]: an ephemeral container is removed at its stop");
    assert_eq!(second_plan, unchanged(&["cache", "search"]), "a plan after the second apply has nothing to do");
    names.sort();
    assert_eq!(
        names,
        [format!("/{}", name("cache")), format!("/{}", name("search"))],
        "DESIGN [213] and [219]: `old` and the running `temp` are removed, and the recreate leaves no container beside `search`"
    );
    assert!(search.id != made_search.id, "DESIGN [213]: `search` is a new container, where it holds the id {:?}", search.id);
    assert_eq!(cache.id, made_cache.id, "DESIGN [218]: `cache` is updated in place, the container the first apply made");
    let env = search.config.and_then(|config| config.env).unwrap_or_default();
    assert!(env.contains(&"EXTRA=1".to_owned()), "DESIGN [213]: the recreated `search` runs its new variable, where it holds {env:?}");
    assert_eq!(search.state.and_then(|state| state.running), Some(true), "DESIGN [213] and [405]: the recreated `search` is started under its name");
    let policy = cache.host_config.and_then(|host| host.restart_policy).and_then(|policy| policy.name);
    assert_eq!(policy, Some(RestartPolicyNameEnum::NO), "DESIGN [218]: `cache` is updated in place to `restart: 'never'`");
    assert_eq!(last_plan, Steps::default(), "a plan after the last apply has nothing to do");
    assert_eq!((containers, networks), (0, 0), "DESIGN [219] and [380]: a document holding no container leaves no container and no network of its project");
    Ok(())
}

#[tokio::test]
async fn apply_fails_naming_a_started_container_that_is_not_ready_and_leaves_it() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply-unready";
    let (docker, name) = (reached(&socket().await?)?, format!("zirbana.zirbana-trial-{CASE}.local.search"));
    cleared(CASE).await?;
    let document = local(CASE, &format!(r#"{{"id":"container:search","image":"{BASE}","command":["sleep","3600"],"keep":{{"ready":{{"exec":["false"],"within":"3s"}}}}}}"#))?;
    let run = async {
        let applied = applied(|change| changed(&docker, change), BOUND, plan(&docker, &document).await?).await;
        Ok::<_, Unapplied>((applied, running(&docker.inspect_container(&name, None).await?)))
    }
    .await;
    let removed = cleared(CASE).await;
    let (applied, runs) = run?;
    removed?;
    let failures = applied.err().ok_or("apply passed a container whose `ready` fails")?;
    let words = format!("`{name}` is not ready by its `keep.ready`: Docker reported it no `healthy` within its `within`");
    assert_eq!(failures.iter().map(ToString::to_string).collect::<Vec<_>>(), [words], "DESIGN [411]: a gate that fails names the thing and `keep.ready`");
    assert_eq!(runs, Some(true), "DESIGN [411]: the container whose gate failed is left as it is, running");
    Ok(())
}

#[tokio::test]
async fn pull_that_finds_another_digest_than_the_plans_fails_naming_its_image_and_that_digest() -> Result<(), Box<dyn Error>> {
    let docker = reached(&socket().await?)?;
    let moved = format!("sha256:{}", "0".repeat(64));
    let failures = Box::pin(changed(&docker, Change::Pull(Image { name: BASE.to_owned(), digest: moved.clone(), routes: nev![Route::Registry(BASE.to_owned())] })))
        .await
        .err()
        .ok_or("a pull Docker holds at no such digest passed")?;
    let words = format!("`{BASE}` is no longer at {moved}, the digest `plan` read for it");
    assert_eq!(
        failures.iter().map(ToString::to_string).collect::<Vec<_>>(),
        [words],
        "DESIGN [401]: the pulled digest is checked against the plan's, and its failure names the image and the plan's digest"
    );
    Ok(())
}

#[tokio::test]
async fn image_written_with_no_tag_is_pulled_at_latest_alone() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply-untagged";
    // A repository of ten tags of a few kilobytes each, every one of which Docker pulls for a reference with no tag and no digest (moby
    // `api/swagger.yaml`, `fromImage`), and whose `latest` serves each architecture of a Mac's guest and of a Linux computer.
    const REPOSITORY: &str = "hello-world";
    let docker = reached(&socket().await?)?;
    let reference = format!("reference={REPOSITORY}");
    let unpulled = async || {
        let images = cli(&["images", "--quiet", "--filter", &reference]).await?;
        let images = images.split_whitespace().collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>();
        if !images.is_empty() {
            cli(&[["rmi", "--force"].as_slice(), &images].concat()).await?;
        }
        io::Result::Ok(())
    };
    unpulled().await?;
    cleared(CASE).await?;
    let document = local(CASE, &format!(r#"{{"id":"container:search","image":"{REPOSITORY}","keep":{{"start":"manual","restart":"never"}}}}"#))?;
    let run = async {
        applied(|change| changed(&docker, change), BOUND, plan(&docker, &document).await?).await.map_err(Unapplied::Applied)?;
        Ok::<_, Unapplied>(cli(&["images", "--format", "{{.Repository}}:{{.Tag}}", "--filter", &reference]).await?)
    }
    .await;
    let (removed, unpulled) = (cleared(CASE).await, unpulled().await);
    let tags = run?;
    removed?;
    unpulled?;
    assert_eq!(tags.lines().collect::<Vec<_>>(), [format!("{REPOSITORY}:latest")], "the one tag `plan` read the digest of, where Docker holds the tags {tags:?}");
    Ok(())
}

#[tokio::test]
async fn plan_whose_containers_removed_themselves_since_is_carried_out() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply-gone";
    let docker = reached(&socket().await?)?;
    cleared(CASE).await?;
    let name = |container: &str| format!("zirbana.zirbana-trial-{CASE}.local.{container}");
    // Two ephemeral containers that run `true`, which `apply` leaves stopped, and Docker removes at the exit of a start by hand (decision 406).
    let row = |container: &str, env: &str| format!(r#"{{"id":"container:{container}","image":"{BASE}","command":["true"],"env":{{{env}}},"lifetime":"ephemeral"}}"#);
    let (first, second) = (local(CASE, &[row("changed", ""), row("dropped", "")].join(","))?, local(CASE, &row("changed", r#""EXTRA":"1""#))?);
    // Starts a container by hand and waits until Docker removed it at its exit, a wait that finds it removed already among them.
    let exited = async |container: &str| {
        cli(&["start", &name(container)]).await?;
        match docker.wait_container(&name(container), Some(WaitContainerOptions { condition: "removed".to_owned() })).try_collect::<Vec<_>>().await {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(Unapplied::Docker(error)),
        }
    };
    let run = async {
        applied(|change| changed(&docker, change), BOUND, plan(&docker, &first).await?).await.map_err(Unapplied::Applied)?;
        // Made before the exits, a recreate of `changed` and a removal of `dropped`.
        let steps = plan(&docker, &second).await?;
        exited("changed").await?;
        exited("dropped").await?;
        applied(|change| changed(&docker, change), BOUND, steps).await.map_err(Unapplied::Applied)?;
        let (held, _, _, _) = observed(&docker, &first.backend).await?;
        Ok::<_, Unapplied>(held.into_iter().map(|held| (held.name, held.config.and_then(|config| config.env).unwrap_or_default().contains(&"EXTRA=1".to_owned()))).collect::<Vec<_>>())
    }
    .await;
    let removed = cleared(CASE).await;
    let held = run?;
    removed?;
    assert_eq!(held, [(Some(format!("/{}", name("changed"))), true)], "a recreate of a container gone since `plan` creates it, and a removal of one finds it removed");
    Ok(())
}

#[tokio::test]
async fn removal_waits_out_a_stop_past_the_clients_timeout() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply-slow-stop";
    // A client that waits 2 seconds for the head of an answer, below the 4 seconds Docker waits out the stop of a process that ignores `TERM`, as
    // `sleep` running as PID 1 does, before it answers (decision 403).
    let docker = reached(&socket().await?)?.with_timeout(Duration::from_secs(2));
    cleared(CASE).await?;
    let slow = local(CASE, &format!(r#"{{"id":"container:slow","image":"{BASE}","command":["sleep","60"],"keep":{{"stop":{{"within":"4s"}}}}}}"#))?;
    let run = async {
        applied(|change| changed(&docker, change), BOUND, plan(&docker, &slow).await?).await.map_err(Unapplied::Applied)?;
        applied(|change| changed(&docker, change), BOUND, plan(&docker, &local(CASE, "")?).await?).await.map_err(Unapplied::Applied)?;
        let (held, _, _, _) = observed(&docker, &slow.backend).await?;
        Ok::<_, Unapplied>(held.into_iter().map(|held| held.name).collect::<Vec<_>>())
    }
    .await;
    let removed = cleared(CASE).await;
    let held = run?;
    removed?;
    assert_eq!(held, Vec::<Option<String>>::new(), "the removal of a container whose stop outlasts the client's timeout ends with the container gone");
    Ok(())
}
