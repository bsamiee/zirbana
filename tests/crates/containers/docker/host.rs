use core::sync::atomic::{AtomicUsize, Ordering};
use core::{error::Error, fmt::Debug, future::ready, mem::DropGuard, net::Ipv4Addr, num::NonZero, slice, time::Duration};
use std::{collections::HashMap, io, path::Path, sync::Arc};

use bollard::models::{ContainerCreateBody, ExecConfig};
use bollard::query_parameters::EventsOptions;
use futures::{Stream, StreamExt, TryStreamExt};
use http::{Method, Uri};
use jiff::Timestamp;
use nonempty_collections::nev;
use serde_json::{Value, json};
use tar::{Builder, EntryType, Header};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::{net::TcpStream, runtime::Runtime, time::timeout};
use tokio_util::context::RuntimeExt;
use uuid::Uuid;
use zirbana_docker::containers::attachment::Attached;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::Check;
use zirbana_docker::containers::published_ports;
use zirbana_docker::containers::temporary::IMAGES;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::projects::plan::Change;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Label, Namespace, Project, ProjectClient, Resource};
use zirbana_docker_tests::{Object, Proxy, engine_socket, own};
use zirbana_faults::{Failpoint, Fault, sweep};

// --- [MODULES] -------------------------------------------------------------------------

mod comparison;
mod conflicts;
mod connections;
mod expiry;
mod files;
mod health;
mod helpers;
mod images;
mod interaction;
mod pause;
mod replacement;
mod scopes;
mod statistics;
mod storage;
mod streams;
mod supervision;

// --- [VALUES] --------------------------------------------------------------------------

const BOUND: NonZero<usize> = NonZero::new(8).unwrap();
const PORT: NonZero<u16> = NonZero::new(80).unwrap();
const ENDING: Duration = Duration::from_secs(30);
const STORED: &str = "/data/orders";
const ORDERS: &[u8] = b"order 37";

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

fn refusal<T: Debug>(answer: Result<T, DockerError>) -> Outcome<DockerError> {
    match answer {
        Err(DockerError::Independent(failures)) => Err(format!("one refusal was expected: {failures:?}").into()),
        Err(refusal) => Ok(refusal),
        Ok(done) => Err(format!("a refusal was expected: {done:?}").into()),
    }
}

// --- [ENGINE]

fn engine() -> Outcome<Docker> { Ok(Docker::connect(Host::socket(engine_socket()?))?) }

fn project(purpose: &str) -> Outcome<ProjectClient> {
    let project = Project::new(Namespace::from(format!("zirbana-docker-{purpose}-{}", Uuid::new_v4().simple())), "shop");
    let key = project.namespace.key(Label::Project);
    own(None, &[project.name.as_str(), "helper"].map(|name| Object::Labelled(&key, name)))?;
    Ok(engine()?.project(&project, BOUND))
}

fn behind(engine: &ProjectClient, point: &Arc<Failpoint>, is_effect: impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static) -> Outcome<(ProjectClient, Proxy)> {
    let proxy = Proxy::new(engine.host().local_socket().ok_or("the engine has no local socket")?, point, is_effect)?;
    Ok((ProjectClient { docker: Docker::connect(Host::socket(&proxy.socket))?, ..engine.clone() }, proxy))
}

fn on(request: &'static str) -> impl Fn(&Method, &Uri) -> bool + Clone + Send + Sync + 'static { move |_, uri| uri.path().ends_with(request) }

fn cut(engine: &ProjectClient, point: &Arc<Failpoint>) -> Outcome<(ProjectClient, Proxy)> { behind(engine, point, |method, _| !matches!(*method, Method::GET | Method::HEAD)) }

fn run_program<T>(point: &Failpoint, work: impl Future<Output = T>) -> impl Future<Output = Outcome<Option<T>>> {
    let program = Box::pin(point.run(work));
    async move {
        let process = point.is_crash().then(Runtime::new).transpose()?.map(|runtime| DropGuard::new(runtime, Runtime::shutdown_background));
        Ok(match process {
            Some(runtime) => runtime.wrap(program).await,
            None => program.await,
        })
    }
}

async fn at_each_write(fault: Fault, trial: impl AsyncFn(&Arc<Failpoint>) -> Outcome<()>) -> Outcome<()> {
    sweep(fault, 4, async |point| Box::pin(trial(point)).await).await.map(drop).map_err(|broken| broken.to_string().into())
}

async fn at_each_closed_fence<T>(engine: &ProjectClient, work: impl AsyncFn(&ProjectClient, usize) -> Result<T, DockerError>, left: impl AsyncFn(usize) -> Outcome<()>) -> Outcome<usize> {
    let mut admitted = 0;
    loop {
        let asked = AtomicUsize::new(0);
        let fenced = engine.clone().fenced(move || Box::pin(ready((asked.fetch_add(1, Ordering::Relaxed) < admitted).ok_or_else(|| io::Error::other("the claim ended")))));
        let done = work(&fenced, admitted).await;
        fenced.finished().await;
        match done {
            Ok(_) => break Ok(admitted),
            Err(DockerError::Fenced(_)) => left(admitted).await?,
            Err(failure) => break Err(format!("the fence closed after {admitted} writes, and the work ended with {failure:?}").into()),
        }
        admitted += 1;
    }
}

fn changes(engine: &ProjectClient, actions: &[&str]) -> impl Stream<Item = Result<(String, String), bollard::errors::Error>> + use<> {
    let label = format!("{}={}", engine.project.namespace.key(Label::Project), engine.project);
    let filters = HashMap::from([("event".to_owned(), actions.iter().map(|&action| action.to_owned()).collect()), ("label".to_owned(), vec![label])]);
    let now = Timestamp::now();
    let options = EventsOptions { since: Some(format!("{}.{:09}", now.as_second(), now.subsec_nanosecond())), filters: Some(filters), ..EventsOptions::default() };
    engine.api().events(Some(options)).try_filter_map(async |event| Ok(event.action.zip(event.actor.and_then(|actor| actor.attributes?.remove("name")))))
}

async fn remove_expired(engine: &ProjectClient, deadlines: &Path, now: Timestamp) -> Result<(), DockerError> {
    Sweep { engines: slice::from_ref(&engine.docker), namespace: &engine.project.namespace, home: "ours", deadlines, now, bound: BOUND }.remove_expired().await
}

// --- [CONTAINERS]

fn echoing(project: &Project, name: &str) -> ContainerSpec {
    let entrypoint = Some(["nc", "-lk", "-p", &PORT.to_string(), "-e", "cat"].map(str::to_owned).into());
    let body = ContainerCreateBody { entrypoint, stop_timeout: Some(0), ..ContainerCreateBody::default() };
    ContainerSpec { identity: name.to_owned(), name: project.container_name(name), owner: project.owner.clone(), image: IMAGES.curl.clone(), body: body.into(), drain: Duration::ZERO, .. }
}

fn with_settings(spec: ContainerSpec, fields: Value) -> Outcome<ContainerSpec> {
    let object = |value| match value {
        Value::Object(entries) => entries,
        _ => serde_json::Map::new(),
    };
    let merged = [serde_json::to_value(spec.body)?, fields].into_iter().flat_map(object).collect::<Value>();
    Ok(ContainerSpec { body: serde_path_to_error::deserialize(merged)?, ..spec })
}

fn service(project: &Project, name: &str, settings: Value) -> Outcome<ContainerSpec> {
    let ContainerSpec { image, body, drain, .. } = with_settings(echoing(project, name), settings)?;
    Ok(ContainerSpec { drain, ..ContainerSpec::service(project, name, image, &[], body.0) })
}

fn mounted_web(project: &Project) -> Outcome<ContainerSpec> {
    service(project, "web", json!({ "HostConfig": { "Mounts": [{ "Type": "volume", "Source": project.container_name("data"), "Target": "/data" }] } }))
}

fn published() -> Value { json!({ "80/tcp": [{ "HostIp": "127.0.0.1" }] }) }

fn check(script: &str) -> Check { Check::Command(nev!["sh".to_owned(), "-c".to_owned(), script.to_owned()]) }

fn shell(script: &str) -> ExecConfig { ExecConfig { cmd: Some(["sh", "-c", script].map(str::to_owned).into()), ..ExecConfig::default() } }

fn orders() -> Upload { Upload { path: STORED.to_owned(), bytes: ORDERS.to_vec().into(), .. } }

fn archive(files: &[(&str, Option<&[u8]>)]) -> Outcome<Vec<u8>> {
    let mut packing = Builder::new(Vec::new());
    for &(path, content) in files {
        let mut header = Header::new_gnu();
        header.set_entry_type(content.map_or(EntryType::Directory, |_| EntryType::Regular));
        header.set_size(u64::try_from(content.map_or(0, <[u8]>::len))?);
        header.set_mode(0o755);
        packing.append_data(&mut header, path, content.unwrap_or_default())?;
    }
    Ok(packing.into_inner()?)
}

async fn started(purpose: &str) -> Outcome<(ProjectClient, String)> {
    let engine = project(purpose)?;
    let id = engine.install(&echoing(&engine.project, "web")).await?;
    Ok((engine, id))
}

async fn settled(engine: &ProjectClient, spec: &ContainerSpec) -> Outcome<String> {
    let id = engine.install(spec).await?;
    let again = engine.plan(&spec.clone().into(), &engine.observe().await?)?;
    match again.step(&Resource::Container(spec.name.clone())).map(|step| &step.change) {
        Some(Change::Keep { adjustments, .. }) if adjustments.is_empty() => Ok(id),
        change => Err(format!("a second plan would go on: {change:?}").into()),
    }
}

async fn port(engine: &Docker, container: &str) -> Outcome<u16> {
    published_ports(engine.container(container).await?.as_slice()).into_iter().next().map(NonZero::get).ok_or_else(|| "Docker published no port".into())
}

async fn client(engine: &Docker, container: &str) -> Outcome<TcpStream> {
    let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port(engine, container).await?)).await?;
    echoed(&mut client).await?;
    Ok(client)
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

async fn removed(engine: &Docker, container: &str) -> Outcome<()> { Ok(timeout(4 * ENDING, engine.wait_removed(container)).await??) }
