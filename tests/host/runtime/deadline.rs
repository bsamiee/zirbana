use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::process::Stdio;

use bollard::models::ExecConfig;
use jiff::{Timestamp, ToSpan};
use serde_json::json;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;
use zirbana::names::Name;
use zirbana::project::Project;
use zirbana_deployment::containers::{declared, expiry, pinned};
use zirbana_deployment::host::SYSTEM;
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::ownership::{NAMESPACE, home_identity, labelled, project};
use zirbana_docker::expiry::{Deadline, Observation};
use zirbana_docker::projects::plan::Plan;
use zirbana_docker::{ImageReference, Label};
use zirbana_placement::catalog::{Member, ports};
use zirbana_placement::resources::resolved;

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::{docker_host, local_docker};
use crate::support::{removed, unique};

#[tokio::test]
async fn only_new_connections_from_outside_the_bridge_renew_an_active_deadline() -> Result<(), Box<dyn core::error::Error>> {
    let (docker, home) = (local_docker().await?, tempfile::tempdir()?);
    let backend = Name::try_new(unique("host-renew"))?;
    let project = project(&backend, &Name::try_new("local")?);
    let cleanup = Cleanup::labelled(&docker, Label::Project, project.to_string(), None);
    let member = Member::Valkey;
    let image = pinned(member.image());
    let [port] = ports(member) else { return Err(io::Error::other("Valkey must have one service listener").into()) };
    let probe = ["valkey-cli", "-e", "ping"];
    let bridge = project.network().name;
    let name = format!("{bridge}.cache");
    let label = format!("{}={project}", NAMESPACE.key(Label::Project));
    let now = Timestamp::now();
    let original = now.checked_add(1.hour())?;
    let window = Duration::from_secs(30);
    let result = Box::pin(async {
        let gateway = docker.daemon().await?.gateway;
        let apply = async |revision: &str, instant: Timestamp, records: &BTreeMap<String, Deadline>| {
            let declaration = json!({
                "schema": env!("CARGO_PKG_VERSION"), "backend": backend,
                "local": { "containers": [{
                    "id": "container:cache", "image": image.reference,
                    "env": { "REVISION": revision },
                    "keep": { "ready": { "exec": probe, "within": "30s" } },
                    "lifetime": { "expiring": { "time": "1h", "renew": "activity" } }
                }] }
            });
            let definition = Project::from_json(&serde_json::to_vec(&declaration)?)?;
            let assessed = resolved(definition.document(), SYSTEM).map_err(super::diagnostics)?;
            let seen = docker.observe_project(&project, NonZero::<usize>::MIN).await.map_err(super::diagnostics)?;
            let [container] = assessed.containers.as_slice() else { return Err(io::Error::other("expected the declared cache container").into()) };
            let spec = declared(&project, container, gateway, &ImageReference::from(&image), instant, (&seen.containers, records))?;
            let lifetime = expiry(container.lifetime).ok_or_else(|| io::Error::other("the declared cache does not expire"))?.hash(&project, &container.id.to_string());
            let plan = Plan::new(&project, &[spec], &[], &seen)?;
            let images = plan.images([&image])?;
            docker.apply_plan(&project, plan, images, &BTreeSet::new(), NonZero::<usize>::MIN).await.map_err(super::diagnostics)?;
            let listed = docker.project_containers(&project).await?;
            let current = listed.into_iter().find(|container| project.runs_currently(container)).ok_or_else(|| io::Error::other(format!("Docker lists no {name}")))?;
            Ok::<_, Box<dyn core::error::Error>>((current, lifetime))
        };
        let (first, lifetime) = apply("first", now, &BTreeMap::new()).await?;
        let id = first.id.as_ref().ok_or_else(|| io::Error::other("Docker omitted the cache container ID"))?;
        let initial = docker.api().inspect_container(id, None).await?;
        assert_eq!(labelled(first.labels.as_ref(), Label::Deadline).map(str::parse).transpose()?, Some(original));
        assert_matches!(initial.state.as_ref(), Some(state) if state.running == Some(true) && state.health.is_none(), "the declared exec passed with no Docker health check");
        let address = initial
            .network_settings
            .and_then(|settings| settings.networks)
            .and_then(|networks| networks.get(&bridge)?.ip_address.clone())
            .ok_or_else(|| io::Error::other(format!("Docker omitted the cache address on {bridge}")))?;
        let address = core::net::SocketAddr::new(address.parse()?, port.get());
        let engine = EngineHome::User(home.path());
        let deadlines = engine.path(Location::Directory(Directory::Deadlines));
        let file = engine.path(Location::Deadline { id });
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
        let baseline = docker.renew(&NAMESPACE, &deadlines, &first, now.checked_add(5.minutes())?).await.map_err(super::diagnostics)?;
        assert_matches!(baseline, Some(Deadline { at, .. }) if at == original);
        let baseline = Deadline::read(&file).await?.ok_or_else(|| io::Error::other("the first observation wrote no deadline record"))?;
        input.write_all(b"PING\r\n").await?;
        assert_eq!(timeout(window, answer.next_line()).await??.as_deref(), Some("+PONG"), "the same host connection carries further traffic");
        let local = docker.output(id, ExecConfig { cmd: Some(probe.map(str::to_owned).into()), ..ExecConfig::default() }).await?;
        assert_eq!(str::from_utf8(&local)?.trim(), "PONG");
        assert_eq!(
            docker.renew(&NAMESPACE, &deadlines, &first, now.checked_add(10.minutes())?).await.map_err(super::diagnostics)?,
            None,
            "loopback and traffic on the existing host connection leave the deadline alone"
        );
        let ping = async |network: &str, address: &str| {
            let output = timeout(
                window,
                Command::new("docker")
                    .args(["run", "--rm", "--label", &label, "--network", network, &image.reference, "valkey-cli", "-e", "-h", address, "ping"])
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
        assert_eq!(docker.renew(&NAMESPACE, &deadlines, &first, now.checked_add(20.minutes())?).await.map_err(super::diagnostics)?, None, "a fresh connection on the bridge leaves the deadline alone");
        assert_eq!(Deadline::read(&file).await?, Some(baseline.clone()), "neither kind of traffic changes the written deadline");
        assert_eq!(ping("host", &address.ip().to_string()).await?.trim(), "PONG");
        let fresh = docker
            .renew(&NAMESPACE, &deadlines, &first, now.checked_add(40.minutes())?)
            .await
            .map_err(super::diagnostics)?
            .ok_or_else(|| io::Error::other("a new host connection did not renew the deadline"))?;
        let extended = now.checked_add(100.minutes())?;
        assert_eq!(fresh.at, extended);
        assert!(fresh.accepted > baseline.accepted, "the native TCP counter advances for the new connection");
        assert_eq!(Deadline::read(&file).await?, Some(fresh.clone()));
        drop(input);
        timeout(window, host.wait()).await??.exit_ok()?;
        let (second, _) = apply("second", now.checked_add(45.minutes())?, &BTreeMap::from([(id.clone(), fresh)])).await?;
        let second_id = second.id.clone().ok_or_else(|| io::Error::other("Docker omitted the replacement ID"))?;
        assert_ne!(&second_id, id, "the changed environment recreates the container");
        assert_eq!(labelled(second.labels.as_ref(), Label::Deadline).map(str::parse).transpose()?, Some(extended), "replacement keeps the renewed deadline instead of extending it");
        let live = Observation { containers: vec![second], ..Observation::default() };
        let past = original.checked_add(1.second())?;
        assert!(live.expired(&NAMESPACE, past, past).containers.is_empty(), "the live replacement survives the original expiry");
        let after = extended.checked_add(1.second())?;
        let expired = live.expired(&NAMESPACE, after, after);
        assert_eq!(expired.containers.iter().collect::<Vec<_>>(), [&second_id]);
        docker.remove_expired(&NAMESPACE, &home_identity(engine)?, &deadlines, expired, after, NonZero::<usize>::MIN).await.map_err(super::diagnostics)?;
        removed(&docker, vec![second_id]).await?;
        assert_eq!(Deadline::read(&lifetime.path(&deadlines)).await?, Some(Deadline { at: extended, accepted: 0 }), "clearing the replacement records expiry for the original declaration");
        Ok::<_, Box<dyn core::error::Error>>(())
    })
    .await;
    let cleaned = cleanup.closed().await;
    result?;
    cleaned?;
    Ok(())
}
