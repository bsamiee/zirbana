use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;

use bollard::models::{ContainerInspectResponse, RestartPolicyNameEnum};
use bollard::query_parameters::InspectImageOptions;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::Digest;
use zirbana_deployment::{DriverError, applied};
use zirbana_docker::{Change, Docker, DockerError, Gate, Label, ProjectObservation, Steps, Unready, changed, observe_daemon, observe_project, planned, project, wanted};
use zirbana_document::{Document, DocumentError, Name, Os, Probe, Refusal, decoded};
use zirbana_image::{Image, ImageError, ImageSource, acquire, inspect_images, select_acquisitions};
use zirbana_plan::resolved;

use crate::support::{Cleanup, local_docker, removed, unique};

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
    let answered = inspect_images(containers.iter().map(|container| &container.image), None, BOUND)
        .await
        .into_iter()
        .map(|(reference, result)| result.map(|found| (reference, found.image)))
        .collect::<Result<std::collections::HashMap<_, _>, _>>()
        .map_err(|error| Unapplied::Read(NEVec::new(error)))?;
    let wanting = containers.iter().map(|container| {
        let image = answered.get(&container.image).ok_or_else(|| Unapplied::Imageless(container.image.clone()))?;
        Ok::<_, Unapplied>(wanted(&project, container, gateway, &image.selector(), now, &seen.containers, &BTreeMap::new())?)
    });
    let wanted = wanting.collect::<Result<Vec<_>, _>>()?;
    let sorted = |mut step: Vec<Change>| {
        step.sort_by_cached_key(|change| match change {
            Change::CreateNetwork(created) => created.name.clone(),
            Change::Group(group) => group.name().to_owned(),
            Change::Create(made) | Change::Recreate { wanted: made, .. } | Change::Start { wanted: made, .. } => made.name.clone(),
            Change::RemoveNetwork { name, id: _ }
            | Change::CreateVolume { name, body: _ }
            | Change::Update { name, .. }
            | Change::Unchanged { name }
            | Change::Probe { name, .. }
            | Change::Remove { name, .. } => name.clone(),
        });
        step
    };
    let Steps { prepared, waves, cleared, dependencies } = planned(&project, &wanted, &[], &seen)?;
    let steps = Steps { prepared: sorted(prepared), waves: waves.into_iter().map(sorted).collect(), cleared: sorted(cleared), dependencies };
    Ok(Planned { acquisitions: select_acquisitions(&steps, answered.values()), steps })
}

async fn carried(docker: &Docker, Planned { acquisitions, steps }: Planned) -> Result<(), NEVec<DriverError>> {
    applied(async |image| acquire(docker, &image).await, async |change| Box::pin(changed(docker, change)).await, BOUND, acquisitions, steps).await
}

fn running(held: &ContainerInspectResponse) -> Option<bool> { held.state.as_ref()?.running }

#[tokio::test]
async fn apply_creates_recreates_updates_and_removes_until_its_plan_is_empty() -> Result<(), Box<dyn Error>> {
    const TAG: &str = "busybox:1.37.0-uclibc";
    let case = unique("apply");
    let docker = local_docker().await?;
    let cleanup = Cleanup::labelled(&docker, Label::Project, format!("zirbana-trial-{case}.local"), None);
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
    let (first, second, last) = (local(&case, &first)?, local(&case, &second)?, local(&case, "")?);
    let name = |container: &str| format!("zirbana.zirbana-trial-{case}.local.{container}");
    let probe = Gate { within: "20s".parse()?, probe: Probe::Exec(nev!["true".to_owned()]) };
    let unchanged = |containers: &[&str], id: &str| {
        let wave = containers
            .iter()
            .map(|&container| match container {
                "search" => Change::Probe { name: name(container), id: id.to_owned(), gate: Box::new(probe.clone()) },
                _ => Change::Unchanged { name: name(container) },
            })
            .collect();
        Planned { acquisitions: Vec::new(), steps: Steps { waves: vec![wave], ..Steps::default() } }
    };
    let inspected = async |container: &str| docker.inspect_container(&name(container), None).await;
    let apply = async |document: &Document| carried(&docker, plan(&docker, document).await?).await.map_err(Unapplied::Drivers);
    let run = Box::pin(async {
        carried(&docker, plan(&docker, &first).await?).await.map_err(Unapplied::Drivers)?;
        let made = (inspected("search").await?, inspected("cache").await?, inspected("temp").await?);
        let after_first = plan(&docker, &first).await?;
        docker.start_container(&name("temp"), None).await?;
        apply(&second).await?;
        let (search, cache) = (inspected("search").await?, inspected("cache").await?);
        let ProjectObservation { containers: held_second, .. } =
            observe_project(&docker, &project(&first.backend, &Name::try_new("local").map_err(io::Error::other)?), BOUND).await.map_err(Unapplied::Observed)?;
        let after_second = (plan(&docker, &second).await?, search, cache, held_second.into_iter().filter_map(|held| held.name).collect::<Vec<_>>());
        apply(&last).await?;
        let ProjectObservation { containers, networks, .. } =
            observe_project(&docker, &project(&first.backend, &Name::try_new("local").map_err(io::Error::other)?), BOUND).await.map_err(Unapplied::Observed)?;
        let networks = networks.iter().filter(|held| held.labels.as_ref().and_then(|labels| labels.get("zirbana.project")).is_some_and(|project| *project == format!("zirbana-trial-{case}.local")));
        Ok::<_, Unapplied>((made, after_first, after_second, plan(&docker, &last).await?, containers.len(), networks.count()))
    })
    .await;
    let cleaned = cleanup.closed().await;
    let ((made_search, made_cache, made_temp), first_plan, (second_plan, search, cache, mut names), last_plan, containers, networks) = run?;
    cleaned?;
    assert_eq!(first_plan, unchanged(&["cache", "old", "search", "temp"], made_search.id.as_deref().ok_or("missing search container")?), "only the declared readiness probe remains");
    let made = [&made_search, &made_cache, &made_temp].map(running);
    assert_eq!(made, [Some(true), Some(false), Some(false)], "`'boot'` is started once created, and `'manual'` and ephemeral left stopped");
    assert_eq!(made_temp.host_config.and_then(|host| host.auto_remove), Some(true), "an ephemeral container is removed at its stop");
    assert_eq!(second_plan, unchanged(&["cache", "search"], search.id.as_deref().ok_or("missing replacement")?), "the probe must target the replacement");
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
async fn apply_names_and_stops_a_container_whose_gate_fails() -> Result<(), Box<dyn Error>> {
    let case = unique("apply-unready");
    let (docker, name) = (local_docker().await?, format!("zirbana.zirbana-trial-{case}.local.search"));
    let cleanup = Cleanup::labelled(&docker, Label::Project, format!("zirbana-trial-{case}.local"), None);
    let document = local(&case, &format!(r#"{{"id":"container:search","image":"{BASE}","command":["sleep","3600"],"keep":{{"ready":{{"exec":["false"],"within":"3s"}},"stop":{{"within":"1s"}}}}}}"#))?;
    let run = async {
        let applied = carried(&docker, plan(&docker, &document).await?).await;
        Ok::<_, Unapplied>((applied, running(&docker.inspect_container(&name, None).await?)))
    }
    .await;
    let cleaned = cleanup.closed().await;
    let (applied, runs) = run?;
    cleaned?;
    let failures = applied.err().ok_or("apply passed a container whose `ready` fails")?;
    assert!(
        matches!(failures.split_first(), (DriverError::Docker(DockerError::Unready { name: target, reason: Unready::Failed { command, status: 1, .. } }), [])
        if target == &name && command == "false"),
        "{failures:?}"
    );
    assert_eq!(runs, Some(false), "the failed gate stops the created container");
    Ok(())
}

#[tokio::test]
async fn pull_that_finds_another_digest_than_the_plans_fails_naming_its_image_and_that_digest() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let moved = format!("sha256:{}", "0".repeat(64)).parse::<Digest>()?;
    let failures = acquire(&docker, &Image { name: BASE.to_owned(), digest: moved.clone(), source: ImageSource { reference: BASE.to_owned(), signer: None } })
        .await
        .err()
        .ok_or("a pull Docker holds at no such digest passed")?;
    let words = format!("`{BASE}` is no longer at {moved}, the digest `plan` read for it");
    assert_eq!(failures.iter().map(ToString::to_string).collect::<Vec<_>>(), [words], "the pulled digest is checked against the plan's, and its failure names the image and the plan's digest");
    Ok(())
}

#[tokio::test]
async fn image_written_with_no_tag_resolves_to_latest_by_digest() -> Result<(), Box<dyn Error>> {
    const REPOSITORY: &str = "hello-world";
    let case = unique("apply-untagged");
    let docker = local_docker().await?;
    let cleanup = Cleanup::labelled(&docker, Label::Project, format!("zirbana-trial-{case}.local"), None);
    let document = local(&case, &format!(r#"{{"id":"container:search","image":"{REPOSITORY}","keep":{{"start":"manual","restart":"never"}}}}"#))?;
    let reference = format!("{REPOSITORY}:latest").parse::<oci_spec::distribution::Reference>()?;
    let latest = inspect_images([&reference], None, BOUND).await.into_iter().next().ok_or("the registry returned no manifest for latest")?.1?.image;
    let run = async {
        carried(&docker, plan(&docker, &document).await?).await.map_err(Unapplied::Drivers)?;
        let container = docker.inspect_container(&format!("zirbana.zirbana-trial-{case}.local.search"), None).await?;
        let pulled = docker.inspect_image(&latest.name, None::<InspectImageOptions>).await?;
        Ok::<_, Unapplied>((container.image, pulled.id))
    }
    .await;
    let cleaned = cleanup.closed().await;
    let (container, latest) = run?;
    cleaned?;
    assert!(latest.is_some() && container == latest, "a container declaring {REPOSITORY} uses the image at latest");
    Ok(())
}

#[tokio::test]
async fn plan_whose_containers_removed_themselves_since_is_carried_out() -> Result<(), Box<dyn Error>> {
    let case = unique("apply-gone");
    let docker = local_docker().await?;
    let cleanup = Cleanup::labelled(&docker, Label::Project, format!("zirbana-trial-{case}.local"), None);
    let name = |container: &str| format!("zirbana.zirbana-trial-{case}.local.{container}");
    let row = |container: &str, env: &str| format!(r#"{{"id":"container:{container}","image":"{BASE}","command":["true"],"env":{{{env}}},"lifetime":"ephemeral"}}"#);
    let (first, second) = (local(&case, &[row("changed", ""), row("dropped", "")].join(","))?, local(&case, &row("changed", r#""EXTRA":"1""#))?);
    let exited = async |container: &str| {
        let name = name(container);
        docker.start_container(&name, None).await?;
        removed(&docker, vec![name]).await.map_err(Unapplied::from)
    };
    let run = async {
        carried(&docker, plan(&docker, &first).await?).await.map_err(Unapplied::Drivers)?;
        let planned = plan(&docker, &second).await?;
        exited("changed").await?;
        exited("dropped").await?;
        carried(&docker, planned).await.map_err(Unapplied::Drivers)?;
        let ProjectObservation { containers: held, .. } =
            observe_project(&docker, &project(&first.backend, &Name::try_new("local").map_err(io::Error::other)?), BOUND).await.map_err(Unapplied::Observed)?;
        Ok::<_, Unapplied>(held.into_iter().map(|held| (held.name, held.config.and_then(|config| config.env).unwrap_or_default().contains(&"EXTRA=1".to_owned()))).collect::<Vec<_>>())
    }
    .await;
    let cleaned = cleanup.closed().await;
    let held = run?;
    cleaned?;
    assert_eq!(held, [(Some(format!("/{}", name("changed"))), true)], "a recreate of a container gone since `plan` creates it, and a removal of one finds it removed");
    Ok(())
}
