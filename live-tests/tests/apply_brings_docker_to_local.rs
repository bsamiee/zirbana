//! Apply of `local` on real Docker: the planner's steps, carried out by the executor through the Docker driver in their order and under a bound,
//! pull an image by its tag at the digest `plan` read, create the project's network and its containers, start each whose `start` is `'boot'`,
//! recreate, update, and remove what the document no longer holds, and leave a plan with nothing to do (decisions 213, 216 to 219, 380, 398,
//! 405, and 428).
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. Each case's backend is
//! `zirbana-trial-<case>`, so its containers are `zirbana.zirbana-trial-<case>.local.<name>` and its network `zirbana.zirbana-trial-<case>.local`,
//! and each case removes every container and network of its project before it asserts. The case that pulls by tag removes `TAG` before and
//! after it.

use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;
use std::path::PathBuf;

use bollard::errors::Error as DockerError;
use bollard::models::{ContainerInspectResponse, RestartPolicyNameEnum};
use bollard::query_parameters::{CreateImageOptions, RemoveImageOptions};
use futures::{StreamExt as _, TryStreamExt as _, stream};
use tokio::process::Command;
use zirbana_document::{Document, decoded};
use zirbana_drivers::docker::{Docker, DriverError, changed, digest, observed, reached};
use zirbana_executor::applied;
use zirbana_planner::docker::{Change, HeldError, planned, wanted};
use zirbana_resolver::{Os, resolved};

/// An image by its tag alone, which no other case reads, so `plan` asks its registry for its digest and `apply` pulls it.
const TAG: &str = "busybox:1.37.0-uclibc";

/// An image pinned by digest, which `plan` reads with no registry.
const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

/// Changes of one step carried out at once.
const BOUND: NonZero<usize> = NonZero::new(2).unwrap();

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> Result<PathBuf, Box<dyn Error>> {
    let output = Command::new("docker").args(["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).output().await?;
    output.status.success().ok_or_else(|| io::Error::other(format!("docker context inspect ended with {}: {}", output.status, String::from_utf8_lossy(&output.stderr))))?;
    let host = str::from_utf8(&output.stdout)?.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// Runs the `docker` program, returning what it printed, failing where it exits other than 0.
async fn cli(arguments: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = Command::new("docker").args(arguments).output().await?;
    output.status.success().ok_or_else(|| format!("docker {} ended with {}: {}", arguments.join(" "), output.status, String::from_utf8_lossy(&output.stderr)))?;
    Ok(String::from_utf8(output.stdout)?)
}

/// A document of backend `zirbana-trial-<case>` whose `local` holds these containers.
fn local(case: &str, containers: &str) -> Result<Document, Box<dyn Error>> {
    Ok(decoded(format!(r#"{{"schema":"{}","backend":"zirbana-trial-{case}","local":{{"containers":[{containers}]}}}}"#, env!("CARGO_PKG_VERSION")).as_bytes())?)
}

/// The steps of a document's `local`, from the digest of each image, what is wanted, and what the driver observes, each step in one order, or
/// each wanted name a container outside the project holds.
async fn planned_of(docker: &Docker, document: &Document) -> Result<Result<[Vec<Change>; 3], Vec<HeldError>>, Box<dyn Error>> {
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let containers = resolved(document, system).map_err(|refusals| format!("refused at resolve: {refusals:?}"))?.containers;
    let wanted = stream::iter(containers)
        .then(async |container| Ok::<_, Box<dyn Error>>(wanted(&document.backend, &container, system, &digest(docker, &container.image).await?, None)?))
        .try_collect::<Vec<_>>()
        .await?;
    let (held, networks, listed) = observed(docker, &document.backend).await?;
    Ok(planned(&document.backend, &wanted, &held, &networks, &listed).map(|steps| steps.map(sorted)).map_err(|held| held.into_iter().collect()))
}

/// The steps of a document's `local`, failing where a container outside the project holds a wanted name.
async fn plan(docker: &Docker, document: &Document) -> Result<[Vec<Change>; 3], Box<dyn Error>> { Ok(planned_of(docker, document).await?.map_err(|held| format!("refused: {held:?}"))?) }

/// The changes of one step in one order, by the image or name each acts on, since no line orders the changes of a step.
fn sorted(mut step: Vec<Change>) -> Vec<Change> {
    step.sort_by_cached_key(|change| match change {
        Change::Pull { image, digest: _ } => image.clone(),
        Change::CreateNetwork(network) => network.name.clone(),
        Change::Create(wanted) | Change::Recreate(wanted) => wanted.name.clone(),
        Change::RemoveNetwork { name } | Change::Update { name, body: _ } | Change::Unchanged { name } | Change::Remove { name } => name.clone(),
    });
    step
}

/// Applies a document's `local`, joining every failure of the step that failed.
async fn apply(docker: &Docker, document: &Document) -> Result<(), Box<dyn Error>> {
    let steps = plan(docker, document).await?;
    applied(docker, steps, BOUND).await.map_err(|failures| format!("apply failed: {failures:?}").into())
}

/// Removes every container and network of backend `zirbana-trial-<case>` by its project label, and each container named under its project.
async fn cleared(case: &str) -> Result<(), Box<dyn Error>> {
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

/// Removes an image, where Docker holds it.
async fn unpulled(docker: &Docker, image: &str) -> Result<(), DockerError> {
    match docker.remove_image(image, Some(RemoveImageOptions { force: true, ..RemoveImageOptions::default() }), None).await {
        Ok(_) | Err(DockerError::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
        Err(error) => Err(error),
    }
}

/// What Docker holds under a container's name.
async fn held(docker: &Docker, name: &str) -> Result<ContainerInspectResponse, DockerError> { docker.inspect_container(name, None).await }

/// Whether a held container runs.
fn running(held: &ContainerInspectResponse) -> Option<bool> { held.state.as_ref()?.running }

#[tokio::test]
async fn apply_creates_recreates_updates_and_removes_until_its_plan_is_empty() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply";
    let docker = reached(&socket().await?)?;
    unpulled(&docker, TAG).await?;
    cleared(CASE).await?;
    let first = format!(
        r#"{{"id":"container:search","image":"{TAG}","command":["sleep","3600"],"keep":{{"ready":{{"exec":["true"],"within":"20s"}}}}}},
        {{"id":"container:cache","image":"{TAG}","command":["sleep","3600"],"keep":{{"start":"manual","restart":"always"}}}},
        {{"id":"container:old","image":"{TAG}","command":["sleep","3600"]}}"#
    );
    let second = format!(
        r#"{{"id":"container:search","image":"{TAG}","command":["sleep","3600"],"env":{{"EXTRA":"1"}},"keep":{{"ready":{{"exec":["true"],"within":"20s"}}}}}},
        {{"id":"container:cache","image":"{TAG}","command":["sleep","3600"],"keep":{{"start":"manual","restart":"never"}}}}"#
    );
    let (first, second, last) = (local(CASE, &first)?, local(CASE, &second)?, local(CASE, "")?);
    let name = |container: &str| format!("zirbana.zirbana-trial-{CASE}.local.{container}");
    let unchanged = |containers: &[&str]| [vec![], containers.iter().map(|container| Change::Unchanged { name: name(container) }).collect(), vec![]];
    let run = Box::pin(async {
        apply(&docker, &first).await?;
        let pulled = docker.inspect_image(TAG).await?.repo_digests.unwrap_or_default();
        let after_first = (plan(&docker, &first).await?, running(&held(&docker, &name("search")).await?), running(&held(&docker, &name("cache")).await?));
        apply(&docker, &second).await?;
        let (search, cache) = (held(&docker, &name("search")).await?, held(&docker, &name("cache")).await?);
        let (held_second, _, _) = observed(&docker, &first.backend).await?;
        let after_second = (plan(&docker, &second).await?, search, cache, held_second.into_iter().filter_map(|held| held.name).collect::<Vec<_>>());
        apply(&docker, &last).await?;
        let (containers, networks, _) = observed(&docker, &first.backend).await?;
        Ok::<_, Box<dyn Error>>((pulled, after_first, after_second, plan(&docker, &last).await?, containers.len(), networks.len()))
    })
    .await;
    let (removed, unpulled) = (cleared(CASE).await, unpulled(&docker, TAG).await);
    let (pulled, (first_plan, search_runs, cache_runs), (second_plan, search, cache, mut names), last_plan, containers, networks) = run?;
    removed?;
    unpulled?;
    let wanted = digest(&docker, TAG).await?;
    assert!(pulled.iter().any(|held| held.ends_with(&format!("@{wanted}"))), "DESIGN [217]: {TAG} pulled at {wanted}, the digest `plan` read, where Docker holds {pulled:?}");
    assert_eq!(first_plan, unchanged(&["cache", "old", "search"]), "a plan after the first apply has nothing to do");
    assert_eq!((search_runs, cache_runs), (Some(true), Some(false)), "DESIGN [405]: `'boot'` is started once created, and `'manual'` left stopped");
    assert_eq!(second_plan, unchanged(&["cache", "search"]), "a plan after the second apply has nothing to do");
    names.sort();
    assert_eq!(names, [format!("/{}", name("cache")), format!("/{}", name("search"))], "DESIGN [213] and [219]: `old` is removed, and the recreate leaves no container beside `search`");
    let env = search.config.and_then(|config| config.env).unwrap_or_default();
    assert!(env.contains(&"EXTRA=1".to_owned()), "DESIGN [213]: the recreated `search` runs its new variable, where it holds {env:?}");
    assert_eq!(search.state.and_then(|state| state.running), Some(true), "DESIGN [213] and [405]: the recreated `search` is started under its name");
    let policy = cache.host_config.and_then(|host| host.restart_policy).and_then(|policy| policy.name);
    assert_eq!(policy, Some(RestartPolicyNameEnum::NO), "DESIGN [218]: `cache` is updated in place to `restart: 'never'`");
    assert_eq!(last_plan, [vec![], vec![], vec![]], "a plan after the last apply has nothing to do");
    assert_eq!((containers, networks), (0, 0), "DESIGN [219] and [380]: a document holding no container leaves no container and no network of its project");
    Ok(())
}

#[tokio::test]
async fn name_docker_holds_outside_the_project_fails_the_plan_and_its_holder_is_left_as_it_is() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply-held";
    let (docker, name) = (reached(&socket().await?)?, format!("zirbana.zirbana-trial-{CASE}.local.search"));
    cleared(CASE).await?;
    docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
    let document = local(CASE, &format!(r#"{{"id":"container:search","image":"{BASE}","command":["sleep","3600"]}}"#))?;
    let run = async {
        let id = cli(&["create", "--name", &name, BASE, "sleep", "3600"]).await?.trim_end().to_owned();
        let planned = planned_of(&docker, &document).await?;
        let (held, networks) = (held(&docker, &name).await?, cli(&["network", "ls", "--quiet", "--filter", &format!("name=zirbana.zirbana-trial-{CASE}.local")]).await?);
        Ok::<_, Box<dyn Error>>((id, planned, held, networks))
    }
    .await;
    let removed = cleared(CASE).await;
    let (id, planned, held, networks) = run?;
    removed?;
    let refused = HeldError { name: name.clone(), id: id.get(..12).unwrap_or(&id).to_owned() };
    assert_eq!(planned, Err(vec![refused]), "a wanted name held by a container with no project label fails `plan`, naming that container");
    assert_eq!((held.id, held.config.and_then(|config| config.labels).unwrap_or_default().len()), (Some(id), 0), "the holder stays as it was made, with no label");
    assert_eq!(networks, "", "a refused plan changes nothing, so no network of the project exists");
    Ok(())
}

#[tokio::test]
async fn apply_fails_naming_a_started_container_that_is_not_ready_and_leaves_it() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply-unready";
    let (docker, name) = (reached(&socket().await?)?, format!("zirbana.zirbana-trial-{CASE}.local.search"));
    cleared(CASE).await?;
    let document = local(CASE, &format!(r#"{{"id":"container:search","image":"{BASE}","command":["sleep","3600"],"keep":{{"ready":{{"exec":["false"],"within":"3s"}}}}}}"#))?;
    let run = async { Ok::<_, Box<dyn Error>>((applied(&docker, plan(&docker, &document).await?, BOUND).await, running(&held(&docker, &name).await?))) }.await;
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
async fn pull_that_gives_another_digest_than_the_plan_s_fails_naming_the_image() -> Result<(), Box<dyn Error>> {
    let docker = reached(&socket().await?)?;
    let moved = "sha256:0000000000000000000000000000000000000000000000000000000000000000";
    let pulled = Box::pin(changed(&docker, Change::Pull { image: BASE.to_owned(), digest: moved.to_owned() })).await;
    assert_matches!(pulled, Err(DriverError::Moved { image, digest }) if image == BASE && digest == moved, "DESIGN [217]: Docker holds {BASE} at no digest {moved}");
    Ok(())
}
