//! Renewal of an expiring container's deadline by traffic on real Docker: the landed apply creates the container with its deadline as the label
//! `zirbana.deadline` and a recreate keeps that label, a first sweep records the label's deadline and the bytes received, pings past 16 KiB renew
//! the deadline, and one ping below that renews nothing, each written by rename to the container's deadline file (decisions 226 to 228).
//!
//! Docker of this computer is the daemon of the `docker` program's current context, a Lima guest's on a Mac. The backend is `zirbana-trial-renew`, so
//! its container is `zirbana.zirbana-trial-renew.local.search` on the network `zirbana.zirbana-trial-renew.local`, and traffic comes from the
//! container `zirbana-trial-renew-ping`, which pings `search` on that network. The case removes each of them before it asserts, and its deadline file
//! sits under a temporary home. Each sweep is given an instant past the creation, since a renewal moves a deadline only by more than 5% of its time.

#![feature(exit_status_error)]

use core::error::Error;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::io;
use std::process::Stdio;

use bollard::models::ContainerCreateBody;
use jiff::{Timestamp, ToSpan as _};
use nonempty_collections::NEVec;
use tokio::process::Command;
use zirbana_document::{Document, DocumentError, Scope, decoded};
use zirbana_drivers::docker::deadline::renewed;
use zirbana_drivers::docker::{DriverError, changed, digest, observed, reached};
use zirbana_executor::applied;
use zirbana_planner::deadline::Record;
use zirbana_planner::docker::{HeldError, carried, planned, wanted};
use zirbana_planner::supervisor::{Own, kept};
use zirbana_resolver::resolved;
use zirbana_types::{Os, Refusal};

/// What the case fails at before it asserts.
#[derive(Debug, thiserror::Error)]
enum Unrenewed {
    #[error(transparent)]
    Document(#[from] DocumentError),
    #[error("the resolver refused the document: {0:?}")]
    Resolved(NEVec<Refusal>),
    #[error(transparent)]
    Wanted(#[from] serde_json::Error),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error("a container outside the project holds a wanted name: {0:?}")]
    Held(NEVec<HeldError>),
    #[error("apply failed: {0:?}")]
    Applied(NEVec<DriverError>),
    #[error(transparent)]
    Driver(#[from] DriverError),
    #[error(transparent)]
    Docker(#[from] bollard::errors::Error),
    #[error("the container `search` holds no `zirbana.deadline`")]
    Unlabelled,
    #[error("Docker lists no container `search`")]
    Unlisted,
    #[error(transparent)]
    Record(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[tokio::test]
async fn traffic_past_the_floor_renews_the_deadline_of_an_expiring_container_and_traffic_below_it_renews_nothing() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "zirbana.zirbana-trial-renew.local.search";
    // An image pinned by digest, which `plan` reads with no registry and which holds `sleep` and `ping`.
    const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    // Runs the `docker` program, its errors written where the case's are, returning what it printed, and failing where it exits other than 0.
    let cli = async |arguments: &[&str]| {
        let output = Command::new("docker").args(arguments).stderr(Stdio::inherit()).output().await?;
        output.status.exit_ok().map_err(io::Error::other)?;
        String::from_utf8(output.stdout).map_err(io::Error::other)
    };
    let host = cli(&["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).await?;
    let socket = host.trim_end().strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?;
    let (docker, home) = (reached(socket.as_ref())?, tempfile::tempdir()?);
    let file = kept(Scope::User, home.path(), Own::Deadline { name: NAME });
    let created = Timestamp::from_second(Timestamp::now().as_second())?;
    // The container `search` of backend `zirbana-trial-renew`, expiring an hour after it is made and renewed by traffic, with these variables.
    let local = |env: &str| {
        let container = format!(r#"{{"id":"container:search","image":"{BASE}","command":["sleep","3600"],"env":{{{env}}},"lifetime":{{"expiring":{{"time":"1h","renew":"activity"}}}}}}"#);
        decoded(format!(r#"{{"schema":"{}","backend":"zirbana-trial-renew","local":{{"containers":[{container}]}}}}"#, env!("CARGO_PKG_VERSION")).as_bytes())
    };
    // Applies a document's `local` at `now`, each expiring container carrying the deadline Docker holds for it or one from `now` (decision 226).
    let apply = async |document: &Document, now: Timestamp| {
        let system = cfg_select! {
            target_os = "macos" => Os::Macos,
            _ => Os::Linux,
        };
        let (held, networks, listed) = observed(&docker, &document.backend).await?;
        let pulled = digest(&docker, BASE).await?;
        let containers = resolved(document, system).map_err(Unrenewed::Resolved)?.containers;
        let wanted = containers
            .iter()
            .map(|container| Ok(wanted(&document.backend, container, ContainerCreateBody::default(), system, &pulled, carried(&document.backend, container, &held, now)?)?))
            .collect::<Result<Vec<_>, Unrenewed>>()?;
        let steps = planned(&document.backend, &wanted, &[], &held, &networks, &listed, &BTreeSet::new()).map_err(Unrenewed::Held)?;
        applied(|change| changed(&docker, change), const { NonZero::new(1).unwrap() }, steps).await.map_err(Unrenewed::Applied)
    };
    // The `zirbana.deadline` label of the container `search`.
    let labelled = async || {
        let labels = docker.inspect_container(NAME, None).await?.config.and_then(|config| config.labels).unwrap_or_default();
        Ok::<_, Unrenewed>(labels.get("zirbana.deadline").ok_or(Unrenewed::Unlabelled)?.parse::<Timestamp>()?)
    };
    // `count` packets of `size` bytes from a container on the project's network to `search`.
    let pinged = async |count: &str, size: &str| {
        cli(&["run", "--rm", "--name", "zirbana-trial-renew-ping", "--network", "zirbana.zirbana-trial-renew.local", BASE, "ping", "-c", count, "-s", size, "-i", "0.2", "search"]).await
    };
    // The record the deadline file holds.
    let recorded = async || Ok::<Record, Unrenewed>(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&fs_err::tokio::read(&file).await?))?);
    // Removes every container and network of the project by its label, each container named under it, and the pinging container.
    let cleared = async || {
        let label = "label=zirbana.project=zirbana-trial-renew.local";
        let filters = [label, "name=^/zirbana\\.zirbana-trial-renew\\.local\\.", "name=^/zirbana-trial-renew-ping$"];
        let mut containers = Vec::new();
        for filter in filters {
            containers.extend(cli(&["ps", "--all", "--quiet", "--filter", filter]).await?.split_whitespace().map(str::to_owned));
        }
        // A container of the project is listed by both of its filters.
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
        // A changed variable recreates the container ten minutes on (decision 213).
        apply(&local(r#""EXTRA":"1""#)?, created.checked_add(10.minutes())?).await?;
        let relabelled = labelled().await?;
        let (_, _, listed) = observed(&docker, &local("")?.backend).await?;
        let container = listed.into_iter().find(|held| held.names.iter().flatten().any(|name| name == &format!("/{NAME}"))).ok_or(Unrenewed::Unlisted)?;
        let first = renewed(&docker, &file, &container, relabelled, created.checked_add(20.minutes())?).await?;
        pinged("24", "1400").await?;
        let past = renewed(&docker, &file, &container, relabelled, created.checked_add(30.minutes())?).await?;
        let past_file = recorded().await?;
        pinged("1", "56").await?;
        let below = renewed(&docker, &file, &container, relabelled, created.checked_add(40.minutes())?).await?;
        Ok::<_, Unrenewed>((made, relabelled, first, past, past_file, below, recorded().await?))
    })
    .await;
    let removed = cleared().await;
    let (made, relabelled, first, past, past_file, below, below_file) = run?;
    removed?;
    let deadline = created.checked_add(1.hour())?;
    assert_eq!(made, deadline, "DESIGN [226]: the label of a create is the instant of the plan plus the stated hour");
    assert_eq!(relabelled, made, "DESIGN [226]: a recreate for a changed config keeps the deadline then in force");
    let first = first.ok_or("a first sweep recorded nothing")?;
    assert_eq!(first.deadline, deadline, "DESIGN [228]: a first sweep records the label's deadline and renews nothing");
    let past = past.ok_or("pings past 16 KiB renewed nothing")?;
    assert!(past.received - first.received > 16 * 1024, "24 pings of 1400 bytes are past 16 KiB: {} bytes after {}", past.received, first.received);
    assert_eq!(past.deadline, created.checked_add(90.minutes())?, "DESIGN [227], [228]: renewed to the sweep's instant plus the stated hour");
    assert_eq!(past_file, past, "DESIGN [226]: the renewal is the deadline file's record");
    assert_eq!(below, None, "DESIGN [228]: one ping below 16 KiB past the record renews nothing");
    assert_eq!(below_file, past, "DESIGN [228]: a sweep that renews nothing leaves the deadline file as it was");
    Ok(())
}
