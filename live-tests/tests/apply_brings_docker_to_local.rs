use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;

use bollard::models::{ContainerInspectResponse, RestartPolicyNameEnum};
use bollard::query_parameters::{RemoveImageOptions, WaitContainerOptions};
use futures::TryStreamExt as _;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::Digest;
use tokio::process::Command;
use zirbana_docker::{Change, Docker, DockerError, ProjectObservation, Steps, changed, observe_daemon, observe_project, planned, project, reached, wanted};
use zirbana_document::{Document, DocumentError, Name, Os, Refusal, decoded};
use zirbana_drivers::DriverError;
use zirbana_executor::applied;
use zirbana_image::{AuthConfig, Image, ImageError, ImageSource, acquire, read_manifests, resolve_images, select_acquisitions};
use zirbana_plan::resolved;

use crate::support::endpoint::guested;

const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

const BOUND: NonZero<usize> = NonZero::new(2).unwrap();

#[derive(Debug, thiserror::Error)]
enum Unapplied {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("the resolver refused the document: {0:?}")]
    Resolved(NEVec<Refusal>),
    #[error("the project's containers were not observed: {0:?}")]
    Observed(NEVec<DockerError>),
    #[error("the registry read failed: {0:?}")]
    Read(NEVec<ImageError>),
    #[error("drivers failed: {0:?}")]
    Drivers(NEVec<DriverError>),
    #[error("the first plan acquires {0:?}, where its containers name one image")]
    Unacquired(Vec<Image>),
    #[error(transparent)]
    Engine(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("`images` gave no image of `{0}`")]
    Imageless(oci_spec::distribution::Reference),
}

async fn cli(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("docker").args(arguments).env("DOCKER_HOST", format!("unix://{}", guested().await?.display())).stderr(Stdio::inherit()).output().await?;
    output.status.exit_ok().map_err(io::Error::other)?;
    String::from_utf8(output.stdout).map_err(io::Error::other)
}

#[derive(Debug, Default, PartialEq)]
struct Planned {
    acquisitions: Vec<Image>,
    steps: Steps,
}

fn local(case: &str, containers: &str) -> Result<Document, DocumentError> {
    decoded(format!(r#"{{"schema":"{}","backend":"zirbana-trial-{case}","local":{{"containers":[{containers}]}}}}"#, env!("CARGO_PKG_VERSION")).as_bytes())
}

async fn plan(docker: &Docker, document: &Document) -> Result<Planned, Unapplied> {
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let containers = resolved(document, system).map_err(Unapplied::Resolved)?.containers;
    let project = project(&document.backend, &Name::try_new("local").map_err(io::Error::other)?);
    let (seen, gateway, now) = (observe_project(docker, &project, BOUND).await.map_err(Unapplied::Observed)?, observe_daemon(docker).await?.gateway, Timestamp::now());
    let pulls = read_manifests(containers.iter().map(|container| &container.image), &AuthConfig::default(), BOUND).await.map_err(Unapplied::Read)?;
    let answered = resolve_images(pulls.iter().map(|(reference, pull)| (*reference, pull)), Ok(AuthConfig::default()))?;
    let wanting = containers.iter().map(|container| {
        let image = answered.get(&container.image).ok_or_else(|| Unapplied::Imageless(container.image.clone()))?;
        Ok::<_, Unapplied>(wanted(&project, container, gateway, &image.selector(), now, &seen.containers, &BTreeMap::new())?)
    });
    let wanted = wanting.collect::<Result<Vec<_>, _>>()?;
    let sorted = |mut step: Vec<Change>| {
        step.sort_by_cached_key(|change| match change {
            Change::CreateNetwork(created) => created.name.clone(),
            Change::Create(made) | Change::Recreate(made) => made.name.clone(),
            Change::RemoveNetwork { name } | Change::CreateVolume { name, body: _ } | Change::Update { name, body: _ } | Change::Unchanged { name } | Change::Remove { name } => name.clone(),
        });
        step
    };
    let Steps { prepared, waves, cleared } = planned(&project, &wanted, &[], &seen)?;
    let steps = Steps { prepared: sorted(prepared), waves: waves.into_iter().map(sorted).collect(), cleared: sorted(cleared) };
    Ok(Planned { acquisitions: select_acquisitions(&steps, answered.values()), steps })
}

async fn carried(docker: &Docker, Planned { acquisitions, steps }: Planned) -> Result<(), NEVec<DriverError>> {
    applied(async |image| acquire(docker, &image).await, async |change| Box::pin(changed(docker, change)).await, BOUND, acquisitions, steps).await
}

async fn cleared(case: &str) -> io::Result<()> {
    let label = format!("label=zirbana.project=zirbana-trial-{case}.local");
    let named = format!("name=^/zirbana\\.zirbana-trial-{case}\\.local\\.");
    let containers = [cli(&["ps", "--all", "--quiet", "--filter", &label]).await?, cli(&["ps", "--all", "--quiet", "--filter", &named]).await?].concat();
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

fn running(held: &ContainerInspectResponse) -> Option<bool> { held.state.as_ref()?.running }

#[tokio::test]
async fn apply_creates_recreates_updates_and_removes_until_its_plan_is_empty() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply";
    const TAG: &str = "busybox:1.37.0-uclibc";
    let docker = reached(&guested().await?)?;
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
    let unchanged = |containers: &[&str]| Planned {
        acquisitions: Vec::new(),
        steps: Steps { waves: vec![containers.iter().map(|container| Change::Unchanged { name: name(container) }).collect()], ..Steps::default() },
    };
    let inspected = async |container: &str| docker.inspect_container(&name(container), None).await;
    let apply = async |document: &Document| carried(&docker, plan(&docker, document).await?).await.map_err(Unapplied::Drivers);
    let run = Box::pin(async {
        let Planned { acquisitions, steps } = plan(&docker, &first).await?;
        let read = match acquisitions.as_slice() {
            [Image { name: _, digest, routes: _ }] => digest.clone(),
            others => return Err(Unapplied::Unacquired(others.to_vec())),
        };
        carried(&docker, Planned { acquisitions, steps }).await.map_err(Unapplied::Drivers)?;
        let pulled = docker.inspect_image(TAG).await?.repo_digests.unwrap_or_default();
        let made = (inspected("search").await?, inspected("cache").await?, inspected("temp").await?);
        let after_first = plan(&docker, &first).await?;
        cli(&["start", &name("temp")]).await?;
        apply(&second).await?;
        let (search, cache) = (inspected("search").await?, inspected("cache").await?);
        let ProjectObservation { containers: held_second, networks: _, listed: _, volumes: _ } =
            observe_project(&docker, &project(&first.backend, &Name::try_new("local").map_err(io::Error::other)?), BOUND).await.map_err(Unapplied::Observed)?;
        let after_second = (plan(&docker, &second).await?, search, cache, held_second.into_iter().filter_map(|held| held.name).collect::<Vec<_>>());
        apply(&last).await?;
        let ProjectObservation { containers, networks, listed: _, volumes: _ } =
            observe_project(&docker, &project(&first.backend, &Name::try_new("local").map_err(io::Error::other)?), BOUND).await.map_err(Unapplied::Observed)?;
        let networks = networks.iter().filter(|held| held.labels.as_ref().and_then(|labels| labels.get("zirbana.project")).is_some_and(|project| *project == format!("zirbana-trial-{CASE}.local")));
        Ok::<_, Unapplied>((read, pulled, made, after_first, after_second, plan(&docker, &last).await?, containers.len(), networks.count()))
    })
    .await;
    let (removed, unpulled) = (cleared(CASE).await, unpulled().await);
    let (read, pulled, (made_search, made_cache, made_temp), first_plan, (second_plan, search, cache, mut names), last_plan, containers, networks) = run?;
    removed?;
    unpulled?;
    assert!(pulled.iter().any(|held| held.ends_with(&format!("@{read}"))), "{TAG} pulled at {read}, the digest `plan` read, where Docker holds {pulled:?}");
    assert_eq!(first_plan, unchanged(&["cache", "old", "search", "temp"]), "a plan after the first apply has nothing to do");
    let made = [&made_search, &made_cache, &made_temp].map(running);
    assert_eq!(made, [Some(true), Some(false), Some(false)], "`'boot'` is started once created, and `'manual'` and ephemeral left stopped");
    assert_eq!(made_temp.host_config.and_then(|host| host.auto_remove), Some(true), "an ephemeral container is removed at its stop");
    assert_eq!(second_plan, unchanged(&["cache", "search"]), "a plan after the second apply has nothing to do");
    names.sort();
    assert_eq!(names, [format!("/{}", name("cache")), format!("/{}", name("search"))], "`old` and the running `temp` are removed, and the recreate leaves no container beside `search`");
    assert!(search.id != made_search.id, "`search` is a new container, where it holds the id {:?}", search.id);
    assert_eq!(cache.id, made_cache.id, "`cache` is updated in place, the container the first apply made");
    let env = search.config.and_then(|config| config.env).unwrap_or_default();
    assert!(env.contains(&"EXTRA=1".to_owned()), "the recreated `search` runs its new variable, where it holds {env:?}");
    assert_eq!(search.state.and_then(|state| state.running), Some(true), "the recreated `search` is started under its name");
    let policy = cache.host_config.and_then(|host| host.restart_policy).and_then(|policy| policy.name);
    assert_eq!(policy, Some(RestartPolicyNameEnum::NO), "`cache` is updated in place to `restart: 'never'`");
    assert_eq!(last_plan, Planned::default(), "a plan after the last apply has nothing to do");
    assert_eq!((containers, networks), (0, 0), "a document holding no container leaves no container and no network of its project");
    Ok(())
}

#[tokio::test]
async fn apply_fails_naming_a_started_container_that_is_not_ready_and_leaves_it() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply-unready";
    let (docker, name) = (reached(&guested().await?)?, format!("zirbana.zirbana-trial-{CASE}.local.search"));
    cleared(CASE).await?;
    let document = local(CASE, &format!(r#"{{"id":"container:search","image":"{BASE}","command":["sleep","3600"],"keep":{{"ready":{{"exec":["false"],"within":"3s"}}}}}}"#))?;
    let run = async {
        let applied = carried(&docker, plan(&docker, &document).await?).await;
        Ok::<_, Unapplied>((applied, running(&docker.inspect_container(&name, None).await?)))
    }
    .await;
    let removed = cleared(CASE).await;
    let (applied, runs) = run?;
    removed?;
    let failures = applied.err().ok_or("apply passed a container whose `ready` fails")?;
    let words = format!("`{name}` is not ready by its `keep.ready`: Docker reported it no `healthy` within its `within`");
    assert_eq!(failures.iter().map(ToString::to_string).collect::<Vec<_>>(), [words], "a gate that fails names the thing and `keep.ready`");
    assert_eq!(runs, Some(true), "the container whose gate failed is left as it is, running");
    Ok(())
}

#[tokio::test]
async fn pull_that_finds_another_digest_than_the_plans_fails_naming_its_image_and_that_digest() -> Result<(), Box<dyn Error>> {
    let docker = reached(&guested().await?)?;
    let moved = format!("sha256:{}", "0".repeat(64)).parse::<Digest>()?;
    let failures = acquire(&docker, &Image { name: BASE.to_owned(), digest: moved.clone(), routes: nev![ImageSource::Registry { reference: BASE.to_owned(), signer: None }] })
        .await
        .err()
        .ok_or("a pull Docker holds at no such digest passed")?;
    let words = format!("`{BASE}` is no longer at {moved}, the digest `plan` read for it");
    assert_eq!(failures.iter().map(ToString::to_string).collect::<Vec<_>>(), [words], "the pulled digest is checked against the plan's, and its failure names the image and the plan's digest");
    Ok(())
}

#[tokio::test]
async fn image_written_with_no_tag_is_pulled_at_latest_alone() -> Result<(), Box<dyn Error>> {
    const CASE: &str = "apply-untagged";
    const REPOSITORY: &str = "hello-world";
    let docker = reached(&guested().await?)?;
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
        carried(&docker, plan(&docker, &document).await?).await.map_err(Unapplied::Drivers)?;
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
    let docker = reached(&guested().await?)?;
    cleared(CASE).await?;
    let name = |container: &str| format!("zirbana.zirbana-trial-{CASE}.local.{container}");
    let row = |container: &str, env: &str| format!(r#"{{"id":"container:{container}","image":"{BASE}","command":["true"],"env":{{{env}}},"lifetime":"ephemeral"}}"#);
    let (first, second) = (local(CASE, &[row("changed", ""), row("dropped", "")].join(","))?, local(CASE, &row("changed", r#""EXTRA":"1""#))?);
    let exited = async |container: &str| {
        cli(&["start", &name(container)]).await?;
        match docker.wait_container(&name(container), Some(WaitContainerOptions { condition: "removed".to_owned() })).try_collect::<Vec<_>>().await {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, message: _ }) => Ok(()),
            Err(error) => Err(Unapplied::Docker(error)),
        }
    };
    let run = async {
        carried(&docker, plan(&docker, &first).await?).await.map_err(Unapplied::Drivers)?;
        let planned = plan(&docker, &second).await?;
        exited("changed").await?;
        exited("dropped").await?;
        carried(&docker, planned).await.map_err(Unapplied::Drivers)?;
        let ProjectObservation { containers: held, networks: _, listed: _, volumes: _ } =
            observe_project(&docker, &project(&first.backend, &Name::try_new("local").map_err(io::Error::other)?), BOUND).await.map_err(Unapplied::Observed)?;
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
    let docker = reached(&guested().await?)?.with_timeout(Duration::from_secs(2));
    cleared(CASE).await?;
    let slow = local(CASE, &format!(r#"{{"id":"container:slow","image":"{BASE}","command":["sleep","60"],"keep":{{"stop":{{"within":"4s"}}}}}}"#))?;
    let run = async {
        carried(&docker, plan(&docker, &slow).await?).await.map_err(Unapplied::Drivers)?;
        carried(&docker, plan(&docker, &local(CASE, "")?).await?).await.map_err(Unapplied::Drivers)?;
        let ProjectObservation { containers: held, networks: _, listed: _, volumes: _ } =
            observe_project(&docker, &project(&slow.backend, &Name::try_new("local").map_err(io::Error::other)?), BOUND).await.map_err(Unapplied::Observed)?;
        Ok::<_, Unapplied>(held.into_iter().map(|held| held.name).collect::<Vec<_>>())
    }
    .await;
    let removed = cleared(CASE).await;
    let held = run?;
    removed?;
    assert_eq!(held, Vec::<Option<String>>::new(), "the removal of a container whose stop outlasts the client's timeout ends with the container gone");
    Ok(())
}
