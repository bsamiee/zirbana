use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::Stdio;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use jiff::{Timestamp, ToSpan as _};
use nonempty_collections::NEVec;
use tokio::io::{AsyncBufReadExt as _, BufReader};
use tokio::process::Command;
use zirbana_deployment::{DriverError, applied};
use zirbana_docker::{DockerError, ProjectObservation, Record, changed, observe_daemon, observe_project, planned, project, reached, renewed, wanted};
use zirbana_document::{Document, DocumentError, Name, Os, Refusal, decoded};
use zirbana_image::{AuthConfig, ImageError, acquire, read_manifests, resolve_images, select_acquisitions};
use zirbana_plan::{EngineHome, Own, kept, resolved};

use crate::support::endpoint::guested;

#[derive(Debug, thiserror::Error)]
enum Unrenewed {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("the resolver refused the document: {0:?}")]
    Resolved(NEVec<Refusal>),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error("drivers failed: {0:?}")]
    Drivers(NEVec<DriverError>),
    #[error("Docker failed: {0:?}")]
    Containers(NEVec<DockerError>),
    #[error("the registry read failed: {0:?}")]
    Images(NEVec<ImageError>),
    #[error(transparent)]
    Docker(#[from] DockerError),
    #[error(transparent)]
    Image(#[from] ImageError),
    #[error(transparent)]
    Api(#[from] bollard::errors::Error),
    #[error("the container `search` holds no `zirbana.deadline`")]
    Unlabelled,
    #[error("Docker lists no container `search`")]
    Unlisted,
    #[error("Docker names no address of `search`")]
    Unaddressed,
    #[error("the held connection to `search` closed before its first answer")]
    Unheld,
    #[error(transparent)]
    Record(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("`images` gave no image of `{0}`")]
    Imageless(oci_spec::distribution::Reference),
}

#[tokio::test]
async fn a_connection_renews_the_deadline_of_an_expiring_container_and_its_own_loopback_probe_renews_nothing() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "zirbana.zirbana-trial-renew.local.search";
    const SOCAT: &str = "alpine/socat@sha256:5aa280c6fc5bee94dbd2bbdf2a58d30f50396eaa110be84b03636945b157ae68";
    const VALKEY: &str = "ghcr.io/valkey-io/valkey:9.2.1@sha256:169567d6288e5f08aa141847c0c3e0864a32e727682ca6f052a20567c7103ef8";
    let cli = async |arguments: &[&str]| {
        let output = Command::new("docker").args(arguments).env("DOCKER_HOST", format!("unix://{}", guested().await?.display())).stderr(Stdio::inherit()).output().await?;
        output.status.exit_ok().map_err(io::Error::other)?;
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let (docker, home) = (reached(&guested().await?)?, tempfile::tempdir()?);
    let created = Timestamp::from_second(Timestamp::now().as_second())?;
    let local = |env: &str| {
        let probe = r#"{"exec":["valkey-cli","-e","ping"],"within":"30s"}"#;
        let container = format!(r#"{{"id":"container:search","image":"{VALKEY}","env":{{{env}}},"keep":{{"ready":{probe}}},"lifetime":{{"expiring":{{"time":"1h","renew":"activity"}}}}}}"#);
        decoded(format!(r#"{{"schema":"{}","backend":"zirbana-trial-renew","local":{{"containers":[{container}]}}}}"#, env!("CARGO_PKG_VERSION")).as_bytes())
    };
    let apply = async |document: &Document, now: Timestamp| {
        let system = cfg_select! {
            target_os = "macos" => Os::Macos,
            _ => Os::Linux,
        };
        let project = project(&document.backend, &Name::try_new("local").map_err(io::Error::other)?);
        let (seen, gateway) = (observe_project(&docker, &project, const { NonZero::new(1).unwrap() }).await.map_err(Unrenewed::Containers)?, observe_daemon(&docker).await?.gateway);
        let containers = resolved(document, system).map_err(Unrenewed::Resolved)?.containers;
        let pulls = read_manifests(containers.iter().map(|container| &container.image), &AuthConfig::default(), NonZero::<usize>::MIN).await.map_err(Unrenewed::Images)?;
        let answered = resolve_images(pulls.iter().map(|(&reference, pull)| (reference, pull)), Ok(AuthConfig::default()))?;
        let wanting = containers.iter().map(|container| {
            let image = answered.get(&container.image).ok_or_else(|| Unrenewed::Imageless(container.image.clone()))?;
            Ok::<_, Unrenewed>(wanted(&project, container, gateway, &image.selector(), now, &seen.containers, &BTreeMap::new())?)
        });
        let wanted = wanting.collect::<Result<Vec<_>, _>>()?;
        let steps = planned(&project, &wanted, &[], &seen)?;
        let needed = select_acquisitions(&steps, answered.values());
        let contained =
            applied::<_, _, DriverError>(async |image| acquire(&docker, &image).await, async |change| Box::pin(changed(&docker, change)).await, const { NonZero::new(1).unwrap() }, needed, steps);
        contained.await.map_err(Unrenewed::Drivers)
    };
    let labelled = async || {
        let labels = docker.inspect_container(NAME, None).await?.config.and_then(|config| config.labels).unwrap_or_default();
        Ok::<_, Unrenewed>(labels.get("zirbana.deadline").ok_or(Unrenewed::Unlabelled)?.parse::<Timestamp>()?)
    };
    let requested = async || cli(&["run", "--rm", "--name", "zirbana-trial-renew-client", "--network", "zirbana.zirbana-trial-renew.local", VALKEY, "valkey-cli", "-h", "search", "ping"]).await;
    let hosted = async |address: &str| cli(&["run", "--rm", "--name", "zirbana-trial-renew-host", "--network", "host", VALKEY, "valkey-cli", "-h", address, "ping"]).await;
    let probed = async || cli(&["exec", NAME, "valkey-cli", "-e", "ping"]).await;
    let recorded = async |file: &Path| Ok::<Record, Unrenewed>(zirbana_document::read(&fs_err::tokio::read(file).await?)?);
    let cleared = async || {
        let label = "label=zirbana.project=zirbana-trial-renew.local";
        let filters = [label, "name=^/zirbana\\.zirbana-trial-renew\\.local\\.", "name=^/zirbana-trial-renew-(client|host|held)$"];
        let containers = stream::iter(filters)
            .then(async |filter| io::Result::Ok(cli(&["ps", "--all", "--quiet", "--filter", filter]).await?.split_whitespace().map(str::to_owned).collect::<Vec<_>>()))
            .try_concat()
            .await?
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        futures::future::OptionFuture::from(
            (!containers.is_empty()).then(async || cli(&[["rm", "--force", "--volumes"].as_slice(), &containers.iter().map(String::as_str).collect::<Vec<_>>()].concat()).await),
        )
        .await
        .transpose()?;
        let networks = cli(&["network", "ls", "--quiet", "--filter", label]).await?;
        let networks = networks.split_whitespace().collect::<Vec<_>>();
        futures::future::OptionFuture::from((!networks.is_empty()).then(async || cli(&[["network", "rm"].as_slice(), &networks].concat()).await)).await.transpose()?;
        io::Result::Ok(())
    };
    cleared().await?;
    let run = Box::pin(async {
        apply(&local("")?, created).await?;
        let made = labelled().await?;
        apply(&local(r#""EXTRA":"1""#)?, created.checked_add(10.minutes())?).await?;
        let relabelled = labelled().await?;
        let project = project(&local("")?.backend, &Name::try_new("local").map_err(io::Error::other)?);
        let ProjectObservation { containers: _, networks: _, listed, volumes: _ } = observe_project(&docker, &project, const { NonZero::new(1).unwrap() }).await.map_err(Unrenewed::Containers)?;
        let container = listed.into_iter().find(|held| held.names.iter().flatten().any(|name| name == &format!("/{NAME}"))).ok_or(Unrenewed::Unlisted)?;
        let file = kept(EngineHome::User(home.path()), Own::Deadline { id: container.id.as_deref().ok_or(Unrenewed::Unlisted)? });
        let inspected = docker.inspect_container(NAME, None).await?;
        let networks = inspected.network_settings.and_then(|settings| settings.networks).unwrap_or_default();
        let address = networks.into_values().find_map(|endpoint| endpoint.ip_address.filter(|address| !address.is_empty())).ok_or(Unrenewed::Unaddressed)?;
        let pinging = format!(r"while :; do printf 'PING\r\n'; sleep 1; done | socat - TCP:{address}:6379");
        let mut holding = Command::new("docker");
        holding.args(["run", "--rm", "--name", "zirbana-trial-renew-held", "--network", "host", "--entrypoint", "sh", SOCAT, "-c", &pinging]);
        let mut held = holding.env("DOCKER_HOST", format!("unix://{}", guested().await?.display())).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true).spawn()?;
        let mut answers = BufReader::new(held.stdout.take().ok_or(Unrenewed::Unheld)?).lines();
        answers.next_line().await?.ok_or(Unrenewed::Unheld)?;
        let first = renewed(&docker, &file, &container, created.checked_add(20.minutes())?).await.map_err(Unrenewed::Containers)?;
        probed().await?;
        let health = docker.inspect_container(NAME, None).await?.state.and_then(|state| state.health);
        let probed_sweep = renewed(&docker, &file, &container, created.checked_add(30.minutes())?).await.map_err(Unrenewed::Containers)?;
        requested().await?;
        let peered = renewed(&docker, &file, &container, created.checked_add(35.minutes())?).await.map_err(Unrenewed::Containers)?;
        let idle_file = recorded(&file).await?;
        let pinged = answers.next_line().await?.ok_or(Unrenewed::Unheld)?;
        hosted(&address).await?;
        let past = renewed(&docker, &file, &container, created.checked_add(40.minutes())?).await.map_err(Unrenewed::Containers)?;
        Ok::<_, Unrenewed>((made, relabelled, first, health, (probed_sweep, peered, pinged), idle_file, past, recorded(&file).await?))
    })
    .await;
    let removed = cleared().await;
    let (made, relabelled, first, health, (probed_sweep, peered, pinged), idle_file, past, past_file) = run?;
    removed?;
    let deadline = created.checked_add(1.hour())?;
    assert_eq!(made, deadline, "the label of a create is the instant of the plan plus the stated hour");
    assert_eq!(relabelled, made, "a recreate for a changed config keeps the deadline then in force");
    let first = first.ok_or("a first sweep recorded nothing")?;
    assert_eq!(first.deadline, deadline, "a first sweep records the label's deadline and renews nothing");
    assert_matches!(health, None, "Docker runs no health check of its own");
    assert_eq!(probed_sweep, None, "its own probe over loopback TCP renews nothing, beside a connection held open and still answering");
    assert_eq!((peered, idle_file, pinged.as_str()), (None, first.clone(), "+PONG"), "a peer on its own network renews nothing, and the held connection still answers");
    let past = past.ok_or("a connection from the host renewed nothing")?;
    assert_eq!((past.deadline, past.accepted > first.accepted), (created.checked_add(100.minutes())?, true), "a connection from the host renews to the sweep's instant plus the stated hour");
    assert_eq!(past_file, past, "the renewal is the deadline file's record");
    Ok(())
}
