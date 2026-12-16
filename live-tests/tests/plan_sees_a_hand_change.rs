use core::error::Error;
use core::num::NonZero;
use core::{iter, slice};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;

use bollard::models::{ContainerUpdateBody, ResourcesUlimits, RestartPolicy, RestartPolicyNameEnum};
use bollard::query_parameters::{CreateContainerOptions, CreateImageOptions, RemoveContainerOptions};
use futures::TryStreamExt as _;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::OciSpecError;
use tokio::process::Command;
use zirbana_docker::{Change, Docker, DockerError, Held, Holder, Project, Steps, Wanted, network, observe_daemon, observe_project, planned, project, reached, wanted};
use zirbana_document::{Container, DocumentError, Keep, Name, Os, Refusal, Restart, Start, decoded};
use zirbana_image::{AuthConfig, Authenticated, Image, ImageError, ImageSource, resolve_images, select_acquisitions};
use zirbana_plan::resolved;

use crate::support::endpoint::guested;
use crate::support::inner;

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
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error("Docker could not be read: {0:?}")]
    Read(NEVec<DockerError>),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("`images` gave no image of `{0}`")]
    Imageless(oci_spec::distribution::Reference),
    #[error(transparent)]
    Digest(#[from] OciSpecError),
}

fn local(backend: &Name) -> io::Result<Project> { Ok(project(backend, &Name::try_new("local").map_err(io::Error::other)?)) }

async fn cli(arguments: &[&str]) -> io::Result<String> {
    let output = Command::new("docker").args(arguments).env("DOCKER_HOST", format!("unix://{}", guested().await?.display())).stderr(Stdio::inherit()).output().await?;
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
    let pinned = Authenticated::Anonymous { digest: DIGEST.parse()? };
    let answered = resolve_images([(&container.image, &pinned)], Ok(AuthConfig::default()))?;
    let image = answered.get(&container.image).cloned().ok_or_else(|| Unplanned::Imageless(container.image.clone()))?;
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

async fn around(case: &str, change: impl AsyncFnOnce(&Wanted) -> io::Result<String>) -> Result<(String, [Result<Steps, NEVec<Held>>; 2]), Unplanned> {
    let docker = reached(&guested().await?)?;
    let (backend, search, _) = search(&docker, case).await?;
    let name = network(&local(&backend)?).name;
    let planned = async {
        started(&docker, &backend, &search).await?;
        let before = plan(&docker, &backend, &search).await?;
        let printed = change(&search).await?;
        Ok::<_, Unplanned>((printed, [before, plan(&docker, &backend, &search).await?]))
    }
    .await;
    let removed = docker.remove_container(&search.name, Some(RemoveContainerOptions { force: true, v: true, ..RemoveContainerOptions::default() })).await;
    let unnetworked = docker.remove_network(&name).await;
    let planned = planned?;
    removed?;
    unnetworked?;
    Ok(planned)
}

async fn recreated(case: &str, copied: &[&str]) -> Result<(String, [Result<Steps, NEVec<Held>>; 2]), Unplanned> {
    around(case, async |search| {
        cli(&["rm", "--force", &search.name]).await?;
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
        let fixed = ["run", "--detach", "--name", &search.name, "--network", &network, "--network-alias", "search", "--restart", "unless-stopped", "--stop-timeout", "10"];
        let arguments = iter::chain(fixed, iter::chain(&labels, &logs).map(String::as_str)).chain(["--env", "EXTRA=1", BASE, "sleep", "3600"]);
        cli(&arguments.collect::<Vec<_>>()).await
    })
    .await
}

fn kept(case: &str) -> Steps { Steps { waves: vec![vec![Change::Unchanged { name: format!("zirbana.zirbana-trial-{case}.local.search") }]], ..Steps::default() } }

fn recreate(search: Wanted) -> Result<(Result<Steps, NEVec<Held>>, Option<Vec<Image>>), OciSpecError> {
    const PULLED: &str = "docker.io/library/busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    let pulled = Image { name: PULLED.to_owned(), digest: DIGEST.parse()?, source: ImageSource { reference: PULLED.to_owned(), signer: None } };
    Ok((Ok(Steps { waves: vec![vec![Change::Recreate(search)]], ..Steps::default() }), Some(vec![pulled])))
}

#[tokio::test]
async fn restart_policy_changed_by_hand_is_planned_as_an_update() -> Result<(), Box<dyn Error>> {
    let (_, [before, after]) = around("hand-update", async |search| cli(&["update", "--restart", "no", &search.name]).await).await?;
    assert_eq!(before, Ok(kept("hand-update")), "the container as the engine creates it is planned unchanged");
    let policy = RestartPolicy { name: Some(RestartPolicyNameEnum::UNLESS_STOPPED), maximum_retry_count: Some(0) };
    let update = Change::Update { name: "zirbana.zirbana-trial-hand-update.local.search".to_owned(), body: ContainerUpdateBody { restart_policy: Some(policy), ..ContainerUpdateBody::default() } };
    assert_eq!(after, Ok(Steps { waves: vec![vec![update]], ..Steps::default() }), "`docker update --restart no` is planned as an update back to `unless-stopped`");
    Ok(())
}

#[tokio::test]
async fn memory_limit_set_by_hand_is_planned_as_a_recreate() -> Result<(), Box<dyn Error>> {
    let (_, [before, after]) = around("hand-limit", async |search| cli(&["update", "--memory", "64m", "--memory-swap", "64m", &search.name]).await).await?;
    assert_eq!(before, Ok(kept("hand-limit")), "the container as the engine creates it is planned unchanged");
    let (_, search, image) = search(&reached(&guested().await?)?, "hand-limit").await?;
    let acquired = after.as_ref().ok().map(|steps| select_acquisitions(steps, [&image]));
    assert_eq!((after, acquired), recreate(search)?, "a limit Docker holds and no row wants, which no update clears, is planned as a recreate of its pulled image");
    Ok(())
}

#[tokio::test]
async fn container_made_again_by_hand_under_its_project_label_alone_is_planned_as_a_recreate() -> Result<(), Box<dyn Error>> {
    let (_, [before, after]) = recreated("hand-owned", &["zirbana.project", "zirbana.name"]).await?;
    assert_eq!(before, Ok(kept("hand-owned")), "the container as the engine creates it is planned unchanged");
    let (_, search, image) = search(&reached(&guested().await?)?, "hand-owned").await?;
    let acquired = after.as_ref().ok().map(|steps| select_acquisitions(steps, [&image]));
    assert_eq!((after, acquired), recreate(search)?, "a container made again by hand lacks the config-hash label, so the wanted body is created again from its pulled image");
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
    let held = Held { name: "zirbana.zirbana-trial-hand-bare.local.search".to_owned(), holder: Holder::Container(Some(id.get(..12).unwrap_or(&id).to_owned())) };
    assert_eq!(after, Err(nev![held]), "a wanted name held by a container with no project label fails `plan`, naming that container, and the engine removes and renames nothing it did not make");
    Ok(())
}

#[tokio::test]
async fn network_name_made_by_hand_with_no_label_fails_the_plan_naming_its_holder() -> Result<(), Box<dyn Error>> {
    let docker = reached(&guested().await?)?;
    let (backend, search, _) = search(&docker, "hand-network").await?;
    let name = network(&local(&backend)?).name;
    let id = cli(&["network", "create", &name]).await?;
    let planned = plan(&docker, &backend, &search).await;
    let removed = cli(&["network", "rm", &name]).await;
    let planned = planned?;
    removed?;
    let held = Held { name, holder: Holder::Network(Some(id.get(..12).unwrap_or(&id).to_owned())) };
    assert_eq!(planned, Err(nev![held]), "a network of the project's name with no project label fails `plan`, where Docker refuses its create with 409");
    Ok(())
}

#[tokio::test]
async fn default_ulimits_of_a_daemon_change_no_plan() -> Result<(), Box<dyn Error>> {
    let docker = reached(&guested().await?)?;
    let (backend, search, _) = search(&docker, "ulimits").await?;
    let planned = inner(&docker, "zirbana-trial-ulimits", "docker:29.10.0-dind", &["--default-ulimit", "nofile=1024:2048"], async |inner| {
        started(inner, &backend, &search).await?;
        let ulimits = inner.inspect_container(&search.name, None).await?.host_config.and_then(|host| host.ulimits);
        Ok::<_, Unplanned>((ulimits, plan(inner, &backend, &search).await?))
    });
    let (ulimits, planned) = planned.await??;
    let held = ResourcesUlimits { name: Some("nofile".to_owned()), soft: Some(1024), hard: Some(2048) };
    assert_eq!(ulimits, Some(vec![held]), "Docker 29.10.0 reports its default ulimits on a container created with none");
    assert_eq!(planned, Ok(kept("ulimits")), "a resource Docker fixes at create sits in the hash, so what a daemon fills in recreates nothing");
    Ok(())
}

#[tokio::test]
async fn container_log_is_json_file_and_each_line_carries_its_name_and_labels() -> Result<(), Box<dyn Error>> {
    let (printed, [before, after]) = around("hand-log", async |search| {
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
    let want = BTreeSet::from(["tag=zirbana.zirbana-trial-hand-log.local.search", "zirbana.name=container%3Asearch", "zirbana.project=zirbana-trial-hand-log.local"]);
    assert_eq!((driver, details, text), ("json-file 50000000 5", want, "seq=1"), "`json-file` at 50 MB and five files, each line tagged with its name and labelled");
    assert_eq!([before, after], [Ok(kept("hand-log")), Ok(kept("hand-log"))], "a line written changes no plan");
    Ok(())
}
