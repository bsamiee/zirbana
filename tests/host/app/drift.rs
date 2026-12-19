use core::error::Error;
use core::num::NonZero;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;

use bollard::models::{ContainerUpdateBody, RestartPolicy, RestartPolicyNameEnum};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions};
use futures::TryStreamExt;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use tokio::process::Command;
use zirbana_docker::{Change, Docker, DockerError, Held, Holder, Project, Steps, Wanted, inspect_container, network, observe_daemon, observe_project, planned, project, reached, wanted};
use zirbana_document::{Container, DocumentError, Keep, Name, Os, Refusal, Restart, Start, decoded};
use zirbana_image::{Image, ImageSource, select_acquisitions};
use zirbana_plan::resolved;

use crate::support::endpoint::docker_socket;
use crate::support::{Cleanup, unique};

const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

const DIGEST: &str = "sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

#[derive(Debug, thiserror::Error)]
enum Unplanned {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("the resolver refused the document: {0:?}")]
    Resolved(NEVec<Refusal>),
    #[error("{0} containers where the document declares one")]
    Containers(usize),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error("Docker could not be read: {0:?}")]
    Read(NEVec<DockerError>),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn local(backend: &Name) -> io::Result<Project> { Ok(project(backend, &Name::try_new("local").map_err(io::Error::other)?)) }

async fn cli(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("docker").args(arguments).env("DOCKER_HOST", format!("unix://{}", docker_socket()?.display())).stderr(Stdio::inherit()).output().await?;
    output.status.exit_ok().map_err(io::Error::other)?;
    Ok(String::from_utf8(output.stdout).map_err(io::Error::other)?.trim_end().to_owned())
}

async fn search(docker: &Docker, case: &str) -> Result<(Name, Wanted, Image), Unplanned> {
    let document =
        format!(r#"{{"schema":"{}","backend":"zirbana-trial-{case}","local":{{"containers":[{{"id":"container:search","image":"{BASE}","command":["sleep","3600"]}}]}}}}"#, env!("CARGO_PKG_VERSION"));
    let document = decoded(document.as_bytes())?;
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let resources = resolved(&document, system).map_err(Unplanned::Resolved)?;
    let [container] = <[Container<Keep<Start, Restart, NonZero<u16>>>; 1]>::try_from(resources.containers).map_err(|containers| Unplanned::Containers(containers.len()))?;
    let gateway = observe_daemon(docker).await?.gateway;
    let image = Image::from_reference(&container.image.whole(), DIGEST);
    let search = wanted(&local(&document.backend)?, &container, gateway, &image.selector(), Timestamp::now(), &[], &BTreeMap::new())?;
    Ok((document.backend.clone(), search, image))
}

async fn plan(docker: &Docker, backend: &Name, search: &Wanted) -> Result<Result<Steps, NEVec<Held>>, Unplanned> {
    let project = local(backend)?;
    let seen = observe_project(docker, &project, NonZero::<usize>::MIN).await.map_err(Unplanned::Read)?;
    Ok(match planned(&project, slice::from_ref(search), &[], &seen).map(Ok) {
        Err(DockerError::Held(held)) => Err(held),
        other => other?,
    })
}

async fn started(docker: &Docker, backend: &Name, search: &Wanted) -> Result<(), Unplanned> {
    docker.create_image(Some(CreateImageOptions { from_image: Some(BASE.to_owned()), ..CreateImageOptions::default() }), None, None).try_for_each(async |_| Ok(())).await?;
    docker.create_network(network(&local(backend)?)).await?;
    docker.create_container(Some(CreateContainerOptions { name: Some(search.name.clone()), ..CreateContainerOptions::default() }), search.body.clone()).await?;
    docker.start_container(&search.name, None).await?;
    Ok(())
}

async fn around(case: &str, change: impl AsyncFnOnce(&Wanted) -> io::Result<String>) -> Result<(String, String, [Result<Steps, NEVec<Held>>; 2]), Unplanned> {
    let docker = reached(&docker_socket()?)?;
    let (backend, search, _) = search(&docker, case).await?;
    let name = network(&local(&backend)?).name;
    let cleanup = Cleanup::named(&docker, vec![search.name.clone()], vec![name], Vec::new(), Vec::new());
    let planned = async {
        started(&docker, &backend, &search).await?;
        let before = plan(&docker, &backend, &search).await?;
        let printed = change(&search).await?;
        let id = inspect_container(&docker, &search.name).await?.and_then(|container| container.id).ok_or_else(|| DockerError::Unanswered { subject: search.name.clone() })?;
        Ok::<_, Unplanned>((printed, id, [before, plan(&docker, &backend, &search).await?]))
    }
    .await;
    let cleaned = cleanup.closed().await;
    let planned = planned?;
    cleaned?;
    Ok(planned)
}

async fn recreated(case: &str, copied: &[&str]) -> Result<(String, String, [Result<Steps, NEVec<Held>>; 2]), Unplanned> {
    around(case, async |search| {
        cli(&["rm", "--force", "--volumes", &search.name]).await?;
        let labels = search.body.labels.iter().flatten().filter(|(key, _)| copied.contains(&key.as_str()));
        let labels = labels.flat_map(|(key, value)| ["--label".to_owned(), format!("{key}={value}")]).collect::<Vec<_>>();
        let network = format!("zirbana.zirbana-trial-{case}.local");
        let logs = search.body.host_config.iter().flat_map(|host| host.log_config.iter());
        let logs = logs.flat_map(|logs| {
            iter::chain(
                logs.typ.iter().map(|driver| ["--log-driver".to_owned(), driver.clone()]),
                logs.config.iter().flatten().map(|(option, value)| ["--log-opt".to_owned(), format!("{option}={value}")]),
            )
        });
        let logs = logs.flatten().collect::<Vec<_>>();
        let hosts = search.body.host_config.iter().flat_map(|host| host.extra_hosts.iter().flatten()).flat_map(|entry| ["--add-host", entry.as_str()]);
        let fixed = ["run", "--detach", "--name", &search.name, "--network", &network, "--network-alias", "search", "--restart", "unless-stopped", "--stop-timeout", "10", "--no-healthcheck"];
        let image = search.body.image.as_deref().unwrap_or(BASE);
        let arguments = iter::chain(fixed, iter::chain(&labels, &logs).map(String::as_str)).chain(hosts).chain(["--env", "EXTRA=1", image, "sleep", "3600"]);
        cli(&arguments.collect::<Vec<_>>()).await
    })
    .await
}

fn kept(case: &str) -> Steps { Steps { waves: vec![vec![Change::Unchanged { name: format!("zirbana.zirbana-trial-{case}.local.search") }]], ..Steps::default() } }

fn recreate(search: Wanted, id: String) -> Result<(Result<Steps, NEVec<Held>>, Option<Vec<Image>>), OciSpecError> {
    const PULLED: &str = "docker.io/library/busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    let pulled = Image { name: PULLED.to_owned(), digest: DIGEST.parse()?, source: ImageSource { reference: PULLED.to_owned(), signer: None } };
    Ok((Ok(Steps { waves: vec![vec![Change::Recreate { id, wanted: Box::new(search) }]], ..Steps::default() }), Some(vec![pulled])))
}

#[tokio::test]
async fn restart_policy_changed_by_hand_is_planned_as_an_update() -> Result<(), Box<dyn Error>> {
    let case = unique("hand-update");
    let (_, id, [before, after]) = around(&case, async |search| cli(&["update", "--restart", "no", &search.name]).await).await?;
    assert_eq!(before, Ok(kept(&case)), "the container as the engine creates it is planned unchanged");
    let policy = RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), maximum_retry_count: Some(0) };
    let update =
        Change::Update { id, name: format!("zirbana.zirbana-trial-{case}.local.search"), body: Box::new(ContainerUpdateBody { restart_policy: Some(policy), ..ContainerUpdateBody::default() }) };
    assert_eq!(after, Ok(Steps { waves: vec![vec![update]], ..Steps::default() }), "`docker update --restart no` is planned as an update back to `unless-stopped`");
    Ok(())
}

#[tokio::test]
async fn memory_limit_set_by_hand_is_planned_as_a_recreate() -> Result<(), Box<dyn Error>> {
    let case = unique("hand-limit");
    let (_, id, [before, after]) = around(&case, async |search| cli(&["update", "--memory", "64m", "--memory-swap", "64m", &search.name]).await).await?;
    assert_eq!(before, Ok(kept(&case)), "the container as the engine creates it is planned unchanged");
    let (_, search, image) = search(&reached(&docker_socket()?)?, &case).await?;
    let acquired = after.as_ref().ok().map(|steps| select_acquisitions(steps, [&image]));
    assert_eq!((after, acquired), recreate(search, id)?, "a limit Docker holds and no row wants, which no update clears, is planned as a recreate of its pulled image");
    Ok(())
}

#[tokio::test]
async fn container_made_again_by_hand_under_its_project_label_alone_is_planned_as_a_recreate() -> Result<(), Box<dyn Error>> {
    let case = unique("hand-owned");
    let (_, id, [before, after]) = recreated(&case, &["zirbana.project", "zirbana.name"]).await?;
    assert_eq!(before, Ok(kept(&case)), "the container as the engine creates it is planned unchanged");
    let (_, search, image) = search(&reached(&docker_socket()?)?, &case).await?;
    let acquired = after.as_ref().ok().map(|steps| select_acquisitions(steps, [&image]));
    assert_eq!((after, acquired), recreate(search, id)?, "a container made again by hand lacks the config-hash label, so the wanted body is created again from its pulled image");
    Ok(())
}

#[tokio::test]
async fn extra_environment_is_planned_as_a_recreate_even_with_copied_labels() -> Result<(), Box<dyn Error>> {
    let case = unique("hand-labelled");
    let (_, id, [before, after]) = recreated(&case, &["zirbana.project", "zirbana.name", "zirbana.config-hash", "zirbana.image", "zirbana.lifetime"]).await?;
    assert_eq!(before, Ok(kept(&case)), "the container as the engine creates it is planned unchanged");
    let (_, search, image) = search(&reached(&docker_socket()?)?, &case).await?;
    let acquired = after.as_ref().ok().map(|steps| select_acquisitions(steps, [&image]));
    assert_eq!((after, acquired), recreate(search, id)?, "`EXTRA=1` is absent from the image defaults and the declaration");
    Ok(())
}

#[tokio::test]
async fn name_made_again_by_hand_with_no_label_fails_the_plan_naming_its_holder() -> Result<(), Box<dyn Error>> {
    let case = unique("hand-bare");
    let (id, _, [before, after]) = recreated(&case, &[]).await?;
    assert_eq!(before, Ok(kept(&case)), "the container as the engine creates it is planned unchanged");
    let held = Held { name: format!("zirbana.zirbana-trial-{case}.local.search"), holder: Holder::Container(Some(id.get(..12).unwrap_or(&id).to_owned())) };
    let endpoint = Held { name: format!("zirbana.zirbana-trial-{case}.local"), holder: Holder::Endpoint(id) };
    assert_eq!(after, Err(nev![held, endpoint]), "planning reports both the foreign container and its endpoint on the project's network");
    Ok(())
}

#[tokio::test]
async fn network_name_made_by_hand_with_no_label_fails_the_plan_naming_its_holder() -> Result<(), Box<dyn Error>> {
    let case = unique("hand-network");
    let docker = reached(&docker_socket()?)?;
    let (backend, search, _) = search(&docker, &case).await?;
    let name = network(&local(&backend)?).name;
    let cleanup = Cleanup::named(&docker, Vec::new(), vec![name.clone()], Vec::new(), Vec::new());
    let id = cli(&["network", "create", &name]).await?;
    let planned = plan(&docker, &backend, &search).await;
    let removed = cleanup.closed().await;
    let planned = planned?;
    removed?;
    let held = Held { name, holder: Holder::Network(Some(id.get(..12).unwrap_or(&id).to_owned())) };
    assert_eq!(planned, Err(nev![held]), "a network of the project's name with no project label fails `plan`, where Docker refuses its create with 409");
    Ok(())
}

#[tokio::test]
async fn container_log_is_json_file_and_each_line_carries_its_name_and_labels() -> Result<(), Box<dyn Error>> {
    let case = unique("hand-log");
    let (printed, _, [before, after]) = around(&case, async |search| {
        cli(&["start", &search.name]).await?;
        cli(&["exec", &search.name, "sh", "-c", "echo seq=1 > /proc/1/fd/1"]).await?;
        let driver =
            cli(&["inspect", "--format", r#"{{.HostConfig.LogConfig.Type}} {{index .HostConfig.LogConfig.Config "max-size"}} {{index .HostConfig.LogConfig.Config "max-file"}}"#, &search.name])
                .await?;
        Ok(format!("{driver}\n{}", cli(&["logs", "--details", &search.name]).await?))
    })
    .await?;
    let (driver, line) = printed.split_once('\n').ok_or_else(|| io::Error::other(format!("no log line in {printed}")))?;
    let (details, text) = line.split_once(' ').ok_or_else(|| io::Error::other(format!("no details in {line}")))?;
    let details = details.split(',').collect::<BTreeSet<_>>();
    let network = format!("zirbana-trial-{case}.local");
    let tag = format!("tag=zirbana.{network}.search");
    let project = format!("zirbana.project={network}");
    let want = BTreeSet::from([tag.as_str(), "zirbana.name=container%3Asearch", project.as_str()]);
    assert_eq!((driver, details, text), ("json-file 50000000 1", want, "seq=1"), "`json-file` at 50 MB and one file, each line tagged with its name and labelled");
    assert_eq!([before, after], [Ok(kept(&case)), Ok(kept(&case))], "a line written changes no plan");
    Ok(())
}
