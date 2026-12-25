#![feature(default_field_values)]

use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::io;
use std::path::Path;
use std::sync::Arc;

use bollard::models::ContainerCreateBody;
use bollard::query_parameters::WaitContainerOptions;
use http::Method;
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;
use zirbana_docker::client::hosts::SYSTEM_SOCKET;
use zirbana_docker::containers::helpers::IMAGES;
use zirbana_docker::{ContainerSpec, Docker, DockerError, Host, Label, Namespace, Project};
use zirbana_docker_tests::{Object, own};
use zirbana_faults::{Fault, Line, sweep, wire};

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

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

const BOUND: NonZero<usize> = NonZero::new(8).unwrap();
const PORT: NonZero<u16> = NonZero::new(80).unwrap();
const ENDING: Duration = Duration::from_secs(30);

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

async fn swept(fault: Fault, trial: impl AsyncFn(&Arc<Line>) -> Outcome<()>) -> Outcome<()> { sweep(fault, 4, trial).await.map(drop).map_err(|broken| broken.to_string().into()) }

fn echoing(project: &Project, name: &str) -> ContainerSpec {
    let entrypoint = Some(["nc", "-lk", "-p", &PORT.to_string(), "-e", "cat"].map(str::to_owned).into());
    let body = ContainerCreateBody { entrypoint, stop_timeout: Some(0), ..ContainerCreateBody::default() };
    ContainerSpec { project: project.clone(), identity: name.to_owned(), name: project.container_name(name), image: IMAGES.curl.clone(), body, drain: Duration::ZERO, .. }
}

fn shown(failures: impl Into<Vec<DockerError>>) -> Box<dyn Error> { format!("{:?}", failures.into()).into() }

async fn removed(engine: &Docker, container: &str) -> Outcome<()> {
    match timeout(ENDING, engine.wait_exit(container, Some(WaitContainerOptions { condition: "removed".to_owned() }))).await? {
        Err(DockerError::Engine(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. })) => Ok(()),
        ended => Ok(ended.map(drop)?),
    }
}
