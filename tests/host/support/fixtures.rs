use core::error::Error;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::Path;
use std::process::Stdio;

use bollard::query_parameters::{ListContainersOptions, ListNetworksOptions, ListVolumesOptions};
use serde_json::{Value, json};
use tokio::io::{Join, join};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::{sleep, timeout};
use zirbana_deployment::host::ownership::NAMESPACE;
use zirbana_docker::{Docker, Label};
use zirbana_fixtures::Engine;
use zirbana_leases::{Client, Lease, LeaseError};

use super::ENGINE;
use super::endpoint::docker_host;

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [ENGINES]

pub(crate) fn engine_at(home: &Path, directory: &Path) -> io::Result<Engine> {
    let environment = BTreeMap::from([("HOME".into(), home.into()), ("DOCKER_HOST".into(), docker_host()?.into())]);
    Ok(Engine { executable: ENGINE.into(), directory: directory.to_owned(), environment })
}

// --- [HOLDERS]

pub(crate) struct Holder {
    pub(crate) child: Child,
    pub(crate) client: Client<Join<ChildStdout, ChildStdin>>,
}

impl Holder {
    pub(crate) fn start(home: &Path, endpoint: &str) -> Result<Self, Box<dyn Error>> {
        let mut command = Command::new(ENGINE);
        command.args(["internal", "hold"]).current_dir(home).env("HOME", home).env("DOCKER_HOST", endpoint);
        Self::spawn(command)
    }

    pub(crate) fn spawn(mut command: Command) -> Result<Self, Box<dyn Error>> {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true).spawn()?;
        let (output, input) = child.stdout.take().zip(child.stdin.take()).ok_or("the engine opened no streams")?;
        Ok(Self { child, client: Client::new(join(output, input)) })
    }

    pub(crate) async fn acquire(&mut self, instance: &str) -> Result<Lease<Value>, LeaseError> {
        self.client.acquire(&json!({ "resources": [{ "key": "db", "request": { "postgres": {} } }], "instance": instance })).await
    }

    pub(crate) async fn join(&mut self) -> Result<(), Box<dyn Error>> {
        let absent = json!({ "resources": [{ "key": "db", "request": { "postgres": { "structure": "absent" } } }] });
        match self.client.acquire::<Value>(&absent).await {
            Err(LeaseError::Refused(_)) => Ok(()),
            other => Err(format!("{other:?} for a schema that is absent").into()),
        }
    }

    pub(crate) async fn leave(mut self) -> Result<(), Box<dyn Error>> {
        drop(self.client);
        Ok(self.child.wait().await?.exit_ok()?)
    }
}

// --- [OBSERVATION]

pub(crate) async fn standing(docker: &Docker, home: &str) -> Result<Vec<String>, bollard::errors::Error> {
    let filters = Some(HashMap::from([("label".to_owned(), vec![format!("{}={home}", NAMESPACE.key(Label::Home))])]));
    let containers = docker.api().list_containers(Some(ListContainersOptions { all: true, filters: filters.clone(), ..ListContainersOptions::default() })).await?;
    let networks = docker.api().list_networks(Some(ListNetworksOptions { filters: filters.clone() })).await?;
    let volumes = docker.api().list_volumes(Some(ListVolumesOptions { filters })).await?.volumes.unwrap_or_default();
    let named = containers.into_iter().filter_map(|held| held.names?.into_iter().next()).chain(networks.into_iter().filter_map(|held| held.name));
    Ok(named.chain(volumes.into_iter().map(|held| held.name)).filter(|name| !name.contains(&format!("{NAMESPACE}.reaper."))).collect())
}

pub(crate) async fn emptied(docker: &Docker, home: &str) -> Result<(), Box<dyn Error>> { gone(docker, home, "").await }

pub(crate) async fn gone(docker: &Docker, home: &str, backend: &str) -> Result<(), Box<dyn Error>> {
    let left = async || Ok::<_, bollard::errors::Error>(standing(docker, home).await?.into_iter().filter(|name| name.contains(backend)).collect::<Vec<_>>());
    let ending = async {
        while !left().await?.is_empty() {
            sleep(Duration::from_millis(100)).await;
        }
        Ok::<_, bollard::errors::Error>(())
    };
    match timeout(Duration::from_secs(60), ending).await {
        Ok(ended) => Ok(ended?),
        Err(_) => Err(format!("containers, networks or volumes of fixtures stay: {:?}", left().await?).into()),
    }
}
