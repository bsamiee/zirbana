//! Renewal of an expiring container's deadline by traffic on real Docker: the landed apply creates the container with its deadline as the label
//! `zirbana.deadline` and a recreate keeps that label, a first sweep records the label's deadline and the bytes received, pings past 16 KiB renew
//! the deadline, and one ping below that renews nothing, each written by rename to the container's deadline file (decisions 226 to 228).
//!
//! Docker of this computer is the daemon of the `docker` program's current context, Colima's on a Mac. The backend is `zirbana-trial-renew`, so its
//! container is `zirbana.zirbana-trial-renew.local.search` on the network `zirbana.zirbana-trial-renew.local`, and traffic comes from the container
//! `zirbana-trial-renew-ping`, which pings `search` on that network. The case removes each of them before it asserts, and its deadline file sits under
//! a temporary home. Each sweep is given an instant past the creation, since a renewal moves a deadline only by more than 5% of its time.

use core::error::Error;
use core::num::NonZero;
use std::io;
use std::path::{Path, PathBuf};

use jiff::{Timestamp, ToSpan as _};
use tokio::process::Command;
use zirbana_document::{Document, Scope, decoded};
use zirbana_drivers::docker::deadline::renewed;
use zirbana_drivers::docker::{Docker, digest, observed, reached};
use zirbana_executor::applied;
use zirbana_planner::docker::{carried, planned, wanted};
use zirbana_planner::supervisor::{Own, Record, kept};
use zirbana_resolver::{Os, resolved};

/// An image pinned by digest, which `plan` reads with no registry and which holds `sleep` and `ping`.
const BASE: &str = "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";

/// The container that pings `search`.
const PING: &str = "zirbana-trial-renew-ping";

/// The socket of the daemon the `docker` program reaches.
async fn socket() -> Result<PathBuf, Box<dyn Error>> {
    let host = cli(&["context", "inspect", "--format", "{{.Endpoints.docker.Host}}"]).await?;
    let host = host.trim_end();
    Ok(PathBuf::from(host.strip_prefix("unix://").ok_or_else(|| io::Error::other(format!("the current context names {host}, which is no Unix socket")))?))
}

/// Runs the `docker` program, returning what it printed, failing where it exits other than 0.
async fn cli(arguments: &[&str]) -> Result<String, Box<dyn Error>> {
    let output = Command::new("docker").args(arguments).output().await?;
    output.status.success().ok_or_else(|| format!("docker {} ended with {}: {}", arguments.join(" "), output.status, String::from_utf8_lossy(&output.stderr)))?;
    Ok(String::from_utf8(output.stdout)?)
}

/// A document of backend `zirbana-trial-renew` whose `local` holds the container `search`, expiring an hour after it is made and renewed by
/// traffic, with these variables.
fn local(env: &str) -> Result<Document, Box<dyn Error>> {
    let container = format!(r#"{{"id":"container:search","image":"{BASE}","command":["sleep","3600"],"env":{{{env}}},"lifetime":{{"expiring":{{"time":"1h","renew":"activity"}}}}}}"#);
    Ok(decoded(format!(r#"{{"schema":"{}","backend":"zirbana-trial-renew","local":{{"containers":[{container}]}}}}"#, env!("CARGO_PKG_VERSION")).as_bytes())?)
}

/// Applies a document's `local` at `now`, each expiring container carrying the deadline Docker holds for it or one from `now` (decision 226).
async fn apply(docker: &Docker, document: &Document, now: Timestamp) -> Result<(), Box<dyn Error>> {
    let system = cfg_select! {
        target_os = "macos" => Os::Macos,
        _ => Os::Linux,
    };
    let (held, networks, listed) = observed(docker, &document.backend).await?;
    let pulled = digest(docker, BASE).await?;
    let containers = resolved(document, system).map_err(|refusals| format!("refused at resolve: {refusals:?}"))?.containers;
    let wanted = containers
        .iter()
        .map(|container| Ok(wanted(&document.backend, container, system, &pulled, carried(&document.backend, container, &held, now)?)?))
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let steps = planned(&document.backend, &wanted, &held, &networks, &listed).map_err(|held| format!("refused: {held:?}"))?;
    applied(docker, steps, const { NonZero::new(1).unwrap() }).await.map_err(|failures| format!("apply failed: {failures:?}").into())
}

/// The `zirbana.deadline` label of the container Docker holds under a name.
async fn label(docker: &Docker, name: &str) -> Result<Timestamp, Box<dyn Error>> {
    let labels = docker.inspect_container(name, None).await?.config.and_then(|config| config.labels).unwrap_or_default();
    Ok(labels.get("zirbana.deadline").ok_or_else(|| format!("`{name}` holds no `zirbana.deadline` in {labels:?}"))?.parse()?)
}

/// Pings `search` from a container on its project's network, `count` packets of `size` bytes.
async fn pinged(count: &str, size: &str) -> Result<String, Box<dyn Error>> {
    cli(&["run", "--rm", "--name", PING, "--network", "zirbana.zirbana-trial-renew.local", BASE, "ping", "-c", count, "-s", size, "-i", "0.2", "search"]).await
}

/// The record a deadline file holds.
async fn recorded(file: &Path) -> Result<Record, Box<dyn Error>> { Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&fs_err::tokio::read(file).await?))?) }

/// Removes every container and network of the project by its label, each container named under it, and the pinging container.
async fn cleared() -> Result<(), Box<dyn Error>> {
    let label = "label=zirbana.project=zirbana-trial-renew.local";
    let [labelled, named, ping] = [label, "name=^/zirbana\\.zirbana-trial-renew\\.local\\.", "name=^/zirbana-trial-renew-ping$"];
    let containers =
        [cli(&["ps", "--all", "--quiet", "--filter", labelled]).await?, cli(&["ps", "--all", "--quiet", "--filter", named]).await?, cli(&["ps", "--all", "--quiet", "--filter", ping]).await?];
    let mut containers = containers.iter().flat_map(|listed| listed.split_whitespace()).collect::<Vec<_>>();
    // A container of the project is listed by both of its filters.
    containers.sort_unstable();
    containers.dedup();
    if !containers.is_empty() {
        cli(&[["rm", "--force", "--volumes"].as_slice(), &containers].concat()).await?;
    }
    let networks = cli(&["network", "ls", "--quiet", "--filter", label]).await?;
    let networks = networks.split_whitespace().collect::<Vec<_>>();
    if !networks.is_empty() {
        cli(&[["network", "rm"].as_slice(), &networks].concat()).await?;
    }
    Ok(())
}

#[tokio::test]
async fn traffic_past_the_floor_renews_the_deadline_of_an_expiring_container_and_traffic_below_it_renews_nothing() -> Result<(), Box<dyn Error>> {
    const NAME: &str = "zirbana.zirbana-trial-renew.local.search";
    let (docker, home) = (reached(&socket().await?)?, tempfile::tempdir()?);
    let file = kept(Scope::User, home.path(), Own::Deadline { name: NAME });
    let created = Timestamp::from_second(Timestamp::now().as_second())?;
    cleared().await?;
    let run = Box::pin(async {
        apply(&docker, &local("")?, created).await?;
        let made = label(&docker, NAME).await?;
        // A changed variable recreates the container ten minutes on (decision 213).
        apply(&docker, &local(r#""EXTRA":"1""#)?, created.checked_add(10.minutes())?).await?;
        let relabelled = label(&docker, NAME).await?;
        let (_, _, listed) = observed(&docker, &local("")?.backend).await?;
        let container = listed.into_iter().find(|held| held.names.iter().flatten().any(|name| name == &format!("/{NAME}"))).ok_or("no container `search` listed")?;
        let first = renewed(&docker, &file, &container, relabelled, created.checked_add(20.minutes())?).await?;
        pinged("24", "1400").await?;
        let past = renewed(&docker, &file, &container, relabelled, created.checked_add(30.minutes())?).await?;
        let past_file = recorded(&file).await?;
        pinged("1", "56").await?;
        let below = renewed(&docker, &file, &container, relabelled, created.checked_add(40.minutes())?).await?;
        Ok::<_, Box<dyn Error>>((made, relabelled, first, past, past_file, below, recorded(&file).await?))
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
