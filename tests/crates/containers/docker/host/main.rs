#![feature(default_field_values)]

use core::error::Error;
use core::fmt::Debug;
use core::num::NonZero;
use core::slice;
use core::time::Duration;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::Arc;

use bollard::models::{ContainerCreateBody, ExecConfig};
use bollard::query_parameters::{EventsOptions, WaitContainerOptions};
use futures::{Stream, StreamExt, TryStreamExt};
use http::Method;
use jiff::Timestamp;
use nonempty_collections::{NEVec, nev};
use oci_spec::image::{ConfigBuilder, Platform};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::Runtime;
use tokio::time::timeout;
use tokio_util::context::RuntimeExt;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::containers::exec::Attached;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::Check;
use zirbana_docker::containers::helpers::IMAGES;
use zirbana_docker::containers::ports::published;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::images::Image;
use zirbana_docker::projects::plan::{Change, Plan};
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Label, Namespace, Project};
use zirbana_docker_tests::{Object, own};
use zirbana_faults::{Fault, Line, sweep, wire};
use zirbana_registry::Layout;
use zirbana_registry::layout::{Kind, Layer};

mod comparison;
mod conflicts;
mod expiry;
mod files;
mod health;
mod helpers;
mod images;
mod replacement;
mod scopes;
mod statistics;
mod storage;

// --- [VALUES] --------------------------------------------------------------------------

const BOUND: NonZero<usize> = NonZero::new(8).unwrap();
const PORT: NonZero<u16> = NonZero::new(80).unwrap();
const ENDING: Duration = Duration::from_secs(30);
const STORED: &str = "/data/orders";
const ORDERS: &[u8] = b"order 37";

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

fn shown(failures: impl Into<Vec<DockerError>>) -> Box<dyn Error> { format!("{:?}", failures.into()).into() }

fn refusal<T: Debug>(answer: Result<T, NEVec<DockerError>>) -> Outcome<DockerError> {
    match answer.map_err(|failures| <[DockerError; 1]>::try_from(Vec::from(failures))) {
        Err(Ok([failure])) => Ok(failure),
        other => Err(format!("one refusal was expected: {other:?}").into()),
    }
}

// --- [ENGINE]

fn engine() -> Outcome<Docker> { Ok(Docker::connect(Host::socket(Path::new(SYSTEM_SOCKET)))?) }

fn project(purpose: &str) -> Outcome<Project> {
    let project = Project::new(Namespace::from(format!("zirbana-docker-{purpose}-{}", Uuid::new_v4().simple())), "shop");
    let key = project.namespace.key(Label::Project);
    own(None, &[project.name.as_str(), "helper"].map(|name| Object::Labelled(&key, name)))?;
    Ok(project)
}

fn cut(folder: &Path, line: &Arc<Line>) -> Outcome<(Docker, AbortOnDropHandle<io::Result<()>>)> {
    let socket = folder.join(Uuid::new_v4().simple().to_string());
    let wire = wire::http(&socket, Path::new(SYSTEM_SOCKET), line, |method, _| !matches!(*method, Method::GET | Method::HEAD))?;
    Ok((Docker::connect(Host::socket(&socket))?, wire))
}

async fn until_killed<T>(line: &Line, work: impl Future<Output = T>) -> Outcome<Option<T>> {
    let process = Runtime::new()?;
    let ended = if line.lives() { line.until_killed(work).await } else { process.wrap(line.until_killed(work)).await };
    process.shutdown_background();
    Ok(ended)
}

async fn at_each_write(fault: Fault, trial: impl AsyncFn(&Arc<Line>) -> Outcome<()>) -> Outcome<()> {
    sweep(fault, 4, async |line| Box::pin(trial(line)).await).await.map(drop).map_err(|broken| broken.to_string().into())
}

fn changes(engine: &Docker, project: &Project, actions: &[&str]) -> impl Stream<Item = Result<(String, String), bollard::errors::Error>> + use<> {
    let label = format!("{}={project}", project.namespace.key(Label::Project));
    let filters = HashMap::from([("event".to_owned(), actions.iter().map(|&action| action.to_owned()).collect()), ("label".to_owned(), vec![label])]);
    let options = EventsOptions { since: Some(Timestamp::now().as_second().to_string()), filters: Some(filters), ..EventsOptions::default() };
    engine.api().events(Some(options)).try_filter_map(async |event| Ok(event.action.zip(event.actor.and_then(|actor| actor.attributes?.remove("name")))))
}

async fn remove_expired(engine: &Docker, project: &Project, deadlines: &Path, now: Timestamp) -> Result<(), NEVec<DockerError>> {
    Sweep { engines: slice::from_ref(engine), namespace: &project.namespace, home: "ours", deadlines, now, bound: BOUND }.remove_expired().await
}

// --- [CONTAINERS]

fn echoing(project: &Project, name: &str) -> ContainerSpec {
    let entrypoint = Some(["nc", "-lk", "-p", &PORT.to_string(), "-e", "cat"].map(str::to_owned).into());
    let body = ContainerCreateBody { entrypoint, stop_timeout: Some(0), ..ContainerCreateBody::default() };
    ContainerSpec { project: project.clone(), identity: name.to_owned(), name: project.container_name(name), image: IMAGES.curl.clone(), body, drain: Duration::ZERO, .. }
}

fn stated(spec: ContainerSpec, fields: &Value) -> Outcome<ContainerSpec> {
    let body = serde_json::to_value(&spec.body)?;
    let merged = [&body, fields].into_iter().filter_map(Value::as_object).flatten().map(|(field, value)| (field.clone(), value.clone())).collect::<Value>();
    Ok(ContainerSpec { body: serde_path_to_error::deserialize(merged)?, ..spec })
}

fn check(script: &str) -> Check { Check::Command(nev!["sh".to_owned(), "-c".to_owned(), script.to_owned()]) }

fn shell(script: &str) -> ExecConfig { ExecConfig { cmd: Some(["sh", "-c", script].map(str::to_owned).into()), ..ExecConfig::default() } }

fn orders() -> Upload { Upload { path: STORED.to_owned(), bytes: ORDERS.to_vec().into(), .. } }

async fn planned(engine: &Docker, spec: &ContainerSpec) -> Outcome<Change> {
    let observed = engine.observe_project(&spec.project, BOUND).await.map_err(shown)?;
    let mut steps = Plan::new(&spec.project, core::slice::from_ref(spec), &[], &observed)?.steps;
    steps.pop().map(|step| step.change).ok_or_else(|| "the plan leaves its container out".into())
}

async fn port(engine: &Docker, container: &str) -> Outcome<u16> {
    published(engine.container(container).await?.as_slice()).into_iter().next().map(NonZero::get).ok_or_else(|| "Docker published no port".into())
}

async fn echoed(client: &mut TcpStream) -> io::Result<()> {
    client.write_all(ORDERS).await?;
    let mut answer = [0; ORDERS.len()];
    client.read_exact(&mut answer).await?;
    (answer == *ORDERS).ok_or_else(|| io::Error::other(format!("the server answered {}", answer.escape_ascii())))
}

async fn printing(engine: &Docker, container: &str, script: &str) -> Outcome<Attached> {
    let mut running = engine.attach_exec(container, shell(script)).await?;
    timeout(ENDING, running.output.next()).await?.ok_or("the script ended before it printed")??;
    Ok(running)
}

async fn removed(engine: &Docker, container: &str) -> Outcome<()> {
    match timeout(ENDING, engine.wait_exit(container, Some(WaitContainerOptions { condition: "removed".to_owned() }))).await? {
        Err(DockerError::Engine(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. })) => Ok(()),
        ended => Ok(ended.map(drop)?),
    }
}

// --- [IMAGES]

async fn packed(repository: &str, platform: Platform, volumes: &[&str]) -> Outcome<Layout> {
    own(None, &[Object::Image(repository)])?;
    let (volumes, labels) = (volumes.iter().map(|&path| path.to_owned()).collect::<Vec<_>>(), HashMap::from([(repository.to_owned(), String::new())]));
    let config = ConfigBuilder::default().cmd(["/none".to_owned()]).volumes(volumes).labels(labels).build()?;
    Ok(Layout::pack([(Kind::Image(platform, Box::new(config)), |_: &mut Layer<'_>| Ok(()))]).await?)
}

async fn imported(engine: &Docker, repository: &str, volumes: &[&str]) -> Outcome<(Platform, Image)> {
    let platform = engine.daemon().await?.platform;
    let image = engine.import_image(&packed(repository, platform.clone(), volumes).await?, &platform).await?;
    engine.tag_image(image.id.as_ref(), &format!("docker.io/{repository}:first")).await?;
    Ok((platform, image))
}
