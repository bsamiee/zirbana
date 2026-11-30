use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;
use std::process::Stdio;

use jiff::{Timestamp, ToSpan as _};
use nonempty_collections::NEVec;
use tokio::process::Command;
use zirbana_docker::{DockerError, ProjectObservation, Record, changed, observe_daemon, observe_project, planned, project, reached, renewed, wanted};
use zirbana_document::{Document, DocumentError, Name, Os, Refusal, decoded};
use zirbana_drivers::DriverError;
use zirbana_executor::applied;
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
    #[error(transparent)]
    Record(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("`images` gave no image of `{0}`")]
    Imageless(oci_spec::distribution::Reference),
}

#[tokio::test]
async fn traffic_past_the_floor_renews_the_deadline_of_an_expiring_container_and_traffic_below_it_renews_nothing() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "zirbana.zirbana-trial-renew.local.search";
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    let cli = async |arguments: &[&str]| {
        let output = Command::new("docker").args(arguments).env("DOCKER_HOST", format!("unix://{}", guested().await?.display())).stderr(Stdio::inherit()).output().await?;
        output.status.exit_ok().map_err(io::Error::other)?;
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let (docker, home) = (reached(&guested().await?)?, tempfile::tempdir()?);
    let created = Timestamp::from_second(Timestamp::now().as_second())?;
    let local = |env: &str| {
        let container = format!(r#"{{"id":"container:search","image":"{BASE}","command":["sleep","3600"],"env":{{{env}}},"lifetime":{{"expiring":{{"time":"1h","renew":"activity"}}}}}}"#);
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
        let answered = resolve_images(pulls.iter().map(|(reference, pull)| (*reference, pull)), Ok(AuthConfig::default()))?;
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
    let pinged = async |count: &str, size: &str| {
        cli(&["run", "--rm", "--name", "zirbana-trial-renew-ping", "--network", "zirbana.zirbana-trial-renew.local", BASE, "ping", "-c", count, "-s", size, "-i", "0.2", "search"]).await
    };
    let recorded = async |file: &Path| Ok::<Record, Unrenewed>(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&fs_err::tokio::read(file).await?))?);
    let cleared = async || {
        let label = "label=zirbana.project=zirbana-trial-renew.local";
        let filters = [label, "name=^/zirbana\\.zirbana-trial-renew\\.local\\.", "name=^/zirbana-trial-renew-ping$"];
        let mut containers = Vec::new();
        for filter in filters {
            containers.extend(cli(&["ps", "--all", "--quiet", "--filter", filter]).await?.split_whitespace().map(str::to_owned));
        }
        containers.sort_unstable();
        containers.dedup();
        if !containers.is_empty() {
            cli(&[["rm", "--force", "--volumes"].as_slice(), &containers.iter().map(String::as_str).collect::<Vec<_>>()].concat()).await?;
        }
        let networks = cli(&["network", "ls", "--quiet", "--filter", label]).await?;
        let networks = networks.split_whitespace().collect::<Vec<_>>();
        if !networks.is_empty() {
            cli(&[["network", "rm"].as_slice(), &networks].concat()).await?;
        }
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
        let first = renewed(&docker, &file, &container, created.checked_add(20.minutes())?).await.map_err(Unrenewed::Containers)?;
        pinged("24", "1400").await?;
        let past = renewed(&docker, &file, &container, created.checked_add(30.minutes())?).await.map_err(Unrenewed::Containers)?;
        let past_file = recorded(&file).await?;
        pinged("1", "56").await?;
        let below = renewed(&docker, &file, &container, created.checked_add(40.minutes())?).await.map_err(Unrenewed::Containers)?;
        Ok::<_, Unrenewed>((made, relabelled, first, past, past_file, below, recorded(&file).await?))
    })
    .await;
    let removed = cleared().await;
    let (made, relabelled, first, past, past_file, below, below_file) = run?;
    removed?;
    let deadline = created.checked_add(1.hour())?;
    assert_eq!(made, deadline, "the label of a create is the instant of the plan plus the stated hour");
    assert_eq!(relabelled, made, "a recreate for a changed config keeps the deadline then in force");
    let first = first.ok_or("a first sweep recorded nothing")?;
    assert_eq!(first.deadline, deadline, "a first sweep records the label's deadline and renews nothing");
    let past = past.ok_or("pings past 16 KiB renewed nothing")?;
    assert!(past.received - first.received > 16 * 1024, "24 pings of 1400 bytes are past 16 KiB: {} bytes after {}", past.received, first.received);
    assert_eq!(past.deadline, created.checked_add(90.minutes())?, "renewed to the sweep's instant plus the stated hour");
    assert_eq!(past_file, past, "the renewal is the deadline file's record");
    assert_eq!(below, None, "one ping below 16 KiB past the record renews nothing");
    assert_eq!(below_file, past, "a sweep that renews nothing leaves the deadline file as it was");
    Ok(())
}
