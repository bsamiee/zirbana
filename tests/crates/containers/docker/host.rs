use core::{error::Error, fmt::Debug, mem::DropGuard, net::Ipv4Addr, num::NonZero, slice, time::Duration};
use std::{io, path::Path, sync::Arc};

use bollard::models::{ContainerCreateBody, HostConfig, Mount, MountType, PortMap, RestartPolicy, RestartPolicyNameEnum};
use jiff::Timestamp;
use nonempty_collections::nev;
use tar::{Builder, EntryType, Header};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::{net::TcpStream, runtime::Runtime, time::timeout};
use tokio_util::context::RuntimeExt;
use uuid::Uuid;
use zirbana_docker::containers::files::Upload;
use zirbana_docker::containers::health::Check;
use zirbana_docker::containers::published_ports;
use zirbana_docker::containers::temporary::IMAGES;
use zirbana_docker::expiry::Sweep;
use zirbana_docker::ports::{PublishedPort, publish};
use zirbana_docker::projects::plan::Step;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Label, Namespace, Owner, Project, ProjectClient, Resource};
use zirbana_docker_tests::{Call, Interception, Object, engine_socket, intercepted, own};
use zirbana_faults::{Failpoint, Fault, sweep};
use zirbana_terminal::process::Process;

// --- [MODULES] -------------------------------------------------------------------------

mod commands;
mod comparison;
mod connections;
mod expiry;
mod files;
mod health;
mod helpers;
mod images;
mod installation;
mod pause;
mod replacement;
mod reports;
mod scopes;
mod storage;
mod supervision;

// --- [VALUES] --------------------------------------------------------------------------

const BOUND: NonZero<usize> = NonZero::new(8).unwrap();
const PORT: NonZero<u16> = NonZero::new(80).unwrap();
const ENDING: Duration = Duration::from_secs(30);
const STORED: &str = "/data/orders";
const ORDERS: &[u8] = b"order 37";

// --- [TYPES] ---------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

#[derive(Debug, Clone, derive_more::Deref)]
struct Shop(ProjectClient);

impl Shop {
    fn open(purpose: &str) -> Outcome<Self> {
        let project = Project::new(Namespace::from(format!("zirbana-docker-{purpose}-{}", Uuid::new_v4().simple())), "shop");
        let key = project.namespace.key(Label::Project);
        own(None, &[project.name.as_str(), "helper"].map(|name| Object::Labelled(&key, name)))?;
        Ok(Self(Docker::connect(Host::socket(engine_socket()?))?.project(&project, BOUND)))
    }

    async fn serving(purpose: &str) -> Outcome<(Self, String)> {
        let shop = Self::open(purpose)?;
        let id = shop.install(&shop.echoing("web")).await?;
        Ok((shop, id))
    }

    fn of(&self, project: &Project) -> Self { Self(self.docker.project(project, BOUND)) }
    fn in_session(&self, home: &str, session: &str) -> Self { self.of(&self.project.clone().owned_by(Owner { home: home.to_owned(), session: session.to_owned(), engine: "engine".to_owned() })) }
    fn helpers(&self) -> Self { self.of(&Project::helper(self.project.namespace.clone())) }

    // --- [DECLARATIONS]

    fn echoing(&self, name: &str) -> ContainerSpec {
        let body = ContainerCreateBody { entrypoint: Some(words(["nc", "-lk", "-p", &PORT.to_string(), "-e", "cat"])), stop_timeout: Some(0), ..ContainerCreateBody::default() };
        let project = &self.project;
        ContainerSpec { identity: name.to_owned(), name: project.container_name(name), owner: project.owner.clone(), image: IMAGES.curl.clone(), body: body.into(), drain: Duration::ZERO, .. }
    }

    fn program(&self, name: &str, script: &str, host: HostConfig) -> ContainerSpec {
        let mut program = on(self.echoing(name), host);
        program.body.entrypoint = Some(words(shell(script)));
        program
    }

    fn service(&self, name: &str, env: Option<Vec<String>>, host: HostConfig) -> ContainerSpec {
        let ContainerSpec { image, body, drain, .. } = on(self.echoing(name), host);
        ContainerSpec { drain, ..ContainerSpec::service(&self.project, name, image, &[], ContainerCreateBody { env, ..body.0 }) }
    }

    fn storing(&self, name: &str) -> ContainerSpec {
        let data = Mount { typ: Some(MountType::VOLUME), source: Some(self.project.container_name("data")), target: Some("/data".to_owned()), ..Mount::default() };
        self.service(name, None, HostConfig { mounts: Some(vec![data]), ..HostConfig::default() })
    }

    // --- [OBSERVATIONS]

    async fn settled(&self, spec: &ContainerSpec) -> Outcome<String> {
        let id = self.install(spec).await?;
        let again = self.plan(&spec.clone().into(), &self.observe().await?)?;
        let step = again.step(&Resource::Container(spec.name.clone()));
        step.is_some_and(Step::is_unchanged).then_some(id).ok_or_else(|| format!("a second plan would go on: {step:?}").into())
    }

    async fn port(&self, container: &str) -> Outcome<u16> {
        published_ports(self.container(container).await?.as_slice()).into_iter().next().map(NonZero::get).ok_or_else(|| "Docker published no port".into())
    }

    async fn client(&self, container: &str) -> Outcome<TcpStream> {
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, self.port(container).await?)).await?;
        echoed(&mut client).await?;
        Ok(client)
    }

    async fn printing(&self, container: &str, script: &str) -> Outcome<Process<DockerError>> {
        let mut running = self.commands(container).open(shell(script)).await?;
        timeout(ENDING, running.read_u8()).await??;
        Ok(running)
    }

    async fn removed(&self, container: &str) -> Outcome<()> { Ok(timeout(4 * ENDING, self.wait_removed(container)).await??) }

    async fn remove_expired(&self, deadlines: &Path, now: Timestamp) -> Result<(), DockerError> {
        Sweep { engines: slice::from_ref(&self.docker), namespace: &self.project.namespace, home: "ours", deadlines, now, bound: BOUND }.remove_expired().await
    }

    // --- [INTERRUPTIONS]

    fn cut(&self, point: &Arc<Failpoint>, is_effect: impl Fn(&Call) -> bool + Clone + Send + Sync + 'static) -> Result<Cut, DockerError> {
        let (engine, wire) = intercepted(self, point, is_effect)?;
        Ok(Cut { shop: Self(engine), point: Arc::clone(point), wire })
    }
}

#[derive(derive_more::Deref)]
struct Cut {
    #[deref]
    shop: Shop,
    point: Arc<Failpoint>,
    wire: Interception,
}

impl Cut {
    async fn run<T>(&self, program: impl Future<Output = T>) -> Outcome<Option<T>> {
        let program = Box::pin(self.point.run(program));
        let process = self.point.is_crash().then(Runtime::new).transpose()?.map(|runtime| DropGuard::new(runtime, Runtime::shutdown_background));
        Ok(match process {
            Some(runtime) => runtime.wrap(program).await,
            None => program.await,
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CHECKS]

async fn at_each_write(fault: Fault, trial: impl AsyncFn(&Arc<Failpoint>) -> Outcome<()>) -> Outcome<()> {
    sweep(fault, 4, async |point| Box::pin(trial(point)).await).await.map_err(|broken| broken.to_string().into())
}

fn refusal<T: Debug>(answer: Result<T, DockerError>) -> Outcome<DockerError> {
    match answer {
        Err(DockerError::Independent(failures)) => Err(format!("one refusal was expected: {failures:?}").into()),
        Err(refusal) => Ok(refusal),
        Ok(done) => Err(format!("a refusal was expected: {done:?}").into()),
    }
}

async fn echoed(client: &mut TcpStream) -> io::Result<()> {
    client.write_all(ORDERS).await?;
    let mut answer = [0; ORDERS.len()];
    client.read_exact(&mut answer).await?;
    (answer == *ORDERS).ok_or_else(|| io::Error::other(format!("the server answered {}", answer.escape_ascii())))
}

// --- [SETTINGS]

fn words<const COUNT: usize>(command: [&str; COUNT]) -> Vec<String> { command.map(str::to_owned).into() }
fn published(port: Option<u16>) -> PortMap { publish([PublishedPort::tcp(PORT, Ipv4Addr::LOCALHOST.into(), port.and_then(NonZero::new))]) }
fn restarting(name: RestartPolicyNameEnum) -> RestartPolicy { RestartPolicy { name: Some(name), ..RestartPolicy::default() } }
fn check(script: &str) -> Check { Check::Command(nev!["sh".to_owned(), "-c".to_owned(), script.to_owned()]) }
const fn shell(script: &str) -> [&str; 3] { ["sh", "-c", script] }

fn on(mut spec: ContainerSpec, host: HostConfig) -> ContainerSpec {
    spec.body.host_config = Some(host);
    spec
}

// --- [FILES]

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
