use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::BTreeMap;
use std::io;
use std::process::Stdio;

use bollard::models::ExecConfig;
use jiff::{Timestamp, ToSpan};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;
use zirbana_docker::container::wanted;
use zirbana_docker::deadline::{Record, held, renewed};
use zirbana_docker::endpoint::observe_daemon;
use zirbana_docker::project::{Label, labelled, network, project};
use zirbana_docker::rollout::{changed, observe_project, planned};
use zirbana_document::catalog::{Member, ports};
use zirbana_document::definition::Document;
use zirbana_document::host::SYSTEM;
use zirbana_document::names::Name;
use zirbana_image::acquisition::{Image, acquire};
use zirbana_plan::folder::{EngineHome, Own, kept};
use zirbana_plan::resources::resolved;

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::unique;

#[tokio::test]
async fn only_new_connections_from_outside_the_bridge_renew_an_active_deadline() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home) = (local_docker().await?, tempfile::tempdir()?);
    let backend = Name::try_new(unique("host-renew"))?;
    let project = project(&backend, &Name::try_new("local")?);
    let cleanup = Cleanup::labelled(&docker, Label::Project, project.to_string(), None);
    let member = Member::Valkey;
    let image = Image::resolve(member);
    let selector = image.selector();
    let [port] = ports(member) else { return Err(io::Error::other("Valkey must have one service listener").into()) };
    let probe = ["valkey-cli", "-e", "ping"];
    let name = format!("{}.cache", network(&project).name);
    let bridge = network(&project).name;
    let label = format!("{}={project}", Label::Project);
    let now: Timestamp = "2026-11-24T09:00:00Z".parse()?;
    let original = now.checked_add(1.hour())?;
    let window = Duration::from_secs(30);
    let result = Box::pin(async {
        acquire(&docker, &image).await.map_err(super::diagnostics)?;
        let gateway = observe_daemon(&docker).await?.gateway;
        let apply = async |revision: &str, instant: Timestamp, records: &BTreeMap<String, Record>| {
            let declaration = json!({
                "schema": env!("CARGO_PKG_VERSION"), "backend": backend,
                "local": { "containers": [{
                    "id": "container:cache", "image": selector.name,
                    "env": { "REVISION": revision },
                    "keep": { "ready": { "exec": probe, "within": "30s" } },
                    "lifetime": { "expiring": { "time": "1h", "renew": "activity" } }
                }] }
            });
            let document = Document::validated(declaration.to_string().as_bytes())?;
            let assessed = resolved(&document, SYSTEM).map_err(super::diagnostics)?;
            let seen = observe_project(&docker, &project, NonZero::<usize>::MIN).await.map_err(super::diagnostics)?;
            let [container] = assessed.containers.as_slice() else { return Err(io::Error::other("expected the declared cache container").into()) };
            let planned_container = wanted(&project, container, gateway, &selector, instant, &seen.containers, records)?;
            let steps = planned(&project, &[planned_container], &[], &seen)?;
            zirbana_deployment::execution::apply_containers::<_, _, zirbana_deployment::error::DriverError>(
                async |image| acquire(&docker, &image).await,
                async |step| Box::pin(changed(&docker, step)).await,
                NonZero::<usize>::MIN,
                Vec::new(),
                steps,
            )
            .await
            .map_err(super::diagnostics)?;
            let listed = docker.project_containers(&project).await?;
            let current = listed.into_iter().find(|container| project.current_container(container)).ok_or_else(|| io::Error::other(format!("Docker lists no {name}")))?;
            Ok::<_, Box<dyn core::error::Error>>(current)
        };
        let first = apply("first", now, &BTreeMap::new()).await?;
        let id = first.id.as_ref().ok_or_else(|| io::Error::other("Docker omitted the cache container ID"))?;
        let initial = docker.inspect_container(id, None).await?;
        assert_eq!(labelled(first.labels.as_ref(), Label::Deadline).map(str::parse).transpose()?, Some(original));
        assert_matches!(initial.state.as_ref().and_then(|state| state.health.as_ref()), None, "Docker has no health check on this container");
        let address = initial
            .network_settings
            .and_then(|settings| settings.networks)
            .and_then(|networks| networks.get(&bridge)?.ip_address.clone())
            .ok_or_else(|| io::Error::other(format!("Docker omitted the cache address on {bridge}")))?;
        let address = core::net::SocketAddr::new(address.parse()?, port.get());
        let file = kept(EngineHome::User(home.path()), Own::Deadline { id });
        let mut host = Command::new("docker")
            .args(["run", "--rm", "-i", "--network", "host", "--label", &label, "--name", &format!("{backend}-held"), "--entrypoint", "socat", super::SOCAT, "STDIO", &format!("TCP:{address}")])
            .env("DOCKER_HOST", docker_host()?)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = host.stdin.take().ok_or_else(|| io::Error::other("host client has no input"))?;
        let mut answer = BufReader::new(host.stdout.take().ok_or_else(|| io::Error::other("host client has no reply stream"))?).lines();
        input.write_all(b"PING\r\n").await?;
        assert_eq!(timeout(window, answer.next_line()).await??.as_deref(), Some("+PONG"), "the host connection is open before the baseline");
        let baseline = renewed(&docker, &file, &first, now.checked_add(5.minutes())?).await.map_err(super::diagnostics)?;
        assert_matches!(baseline, Some(Record { deadline, .. }) if deadline == original);
        let baseline = held(&file).await?.ok_or_else(|| io::Error::other("the first observation wrote no deadline record"))?;
        input.write_all(b"PING\r\n").await?;
        assert_eq!(timeout(window, answer.next_line()).await??.as_deref(), Some("+PONG"), "the same host connection carries further traffic");
        let local = docker.output(id, ExecConfig { cmd: Some(probe.map(str::to_owned).into()), ..ExecConfig::default() }).await?;
        assert_eq!(str::from_utf8(&local)?.trim(), "PONG");
        assert_eq!(
            renewed(&docker, &file, &first, now.checked_add(10.minutes())?).await.map_err(super::diagnostics)?,
            None,
            "loopback and traffic on the existing host connection leave the deadline alone"
        );
        let ping = async |network: &str, address: &str| {
            let output = timeout(
                window,
                Command::new("docker")
                    .args(["run", "--rm", "--label", &label, "--network", network, &selector.name, "valkey-cli", "-e", "-h", address, "ping"])
                    .env("DOCKER_HOST", docker_host()?)
                    .stderr(Stdio::inherit())
                    .kill_on_drop(true)
                    .output(),
            )
            .await??;
            output.status.exit_ok().map_err(io::Error::other)?;
            Ok::<_, Box<dyn core::error::Error>>(String::from_utf8(output.stdout)?)
        };
        assert_eq!(ping(&bridge, "cache").await?.trim(), "PONG");
        assert_eq!(renewed(&docker, &file, &first, now.checked_add(20.minutes())?).await.map_err(super::diagnostics)?, None, "a fresh connection on the bridge leaves the deadline alone");
        assert_eq!(held(&file).await?, Some(baseline.clone()), "neither kind of traffic changes the written deadline");
        assert_eq!(ping("host", &address.ip().to_string()).await?.trim(), "PONG");
        let fresh =
            renewed(&docker, &file, &first, now.checked_add(40.minutes())?).await.map_err(super::diagnostics)?.ok_or_else(|| io::Error::other("a new host connection did not renew the deadline"))?;
        let extended = now.checked_add(100.minutes())?;
        assert_eq!(fresh.deadline, extended);
        assert!(fresh.accepted > baseline.accepted, "the native TCP counter advances for the new connection");
        assert_eq!(held(&file).await?, Some(fresh.clone()));
        drop(input);
        timeout(window, host.wait()).await??.exit_ok()?;
        let second = apply("second", now.checked_add(45.minutes())?, &BTreeMap::from([(id.clone(), fresh)])).await?;
        assert_ne!(second.id.as_ref(), Some(id), "the changed environment recreates the container");
        assert_eq!(labelled(second.labels.as_ref(), Label::Deadline).map(str::parse).transpose()?, Some(extended), "replacement keeps the renewed deadline instead of extending it");
        Ok::<_, Box<dyn core::error::Error>>(())
    })
    .await;
    let cleaned = cleanup.closed().await;
    result?;
    cleaned?;
    Ok(())
}
