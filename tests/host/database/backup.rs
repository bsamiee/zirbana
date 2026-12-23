use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::process::Stdio;

use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use bollard::query_parameters::CreateContainerOptions;
use serde_json::json;
use sqlx::Connection;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana_deployment::containers::pinned;
use zirbana_deployment::continuity::schedule::VARIABLE;
use zirbana_deployment::record::{Instance, Record};
use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage};
use zirbana_placement::catalog::Member;

use super::server::{begun, login};
use crate::support::cleanup::Cleanup;
use crate::support::endpoint::docker_host;
use crate::support::unique;

const KEY: AccessKey<'static> = AccessKey { id: "archive", secret: "archive-secret", session_token: None };

#[tokio::test]
async fn a_timer_archives_with_nothing_but_its_variable_and_keeps_the_stated_copies() -> Result<(), Box<dyn Error>> {
    let case = begun("host-archive", [], Vec::new()).await?;
    let address = case.address()?;
    let mut server = login(address.server, "postgres", address.password, "postgres").await?;
    let system = sqlx::query_scalar::<_, String>("SELECT system_identifier::text FROM pg_control_system()").fetch_one(&mut server).await?.parse()?;
    server.close().await?;

    let store = unique("host-archive-store");
    let image = pinned(Member::Seaweedfs.image());
    case.docker.acquire(&image, None).await?;
    let cleanup = Cleanup::containers(&case.docker, vec![store.clone()]);
    let binding = PortBinding { host_ip: Some("127.0.0.1".to_owned()), host_port: None };
    let body = ContainerCreateBody {
        image: Some(image.reference),
        cmd: Some(["server", "-s3"].map(str::to_owned).into()),
        env: Some(vec![format!("AWS_ACCESS_KEY_ID={}", KEY.id), format!("AWS_SECRET_ACCESS_KEY={}", KEY.secret)]),
        exposed_ports: Some(vec!["8333/tcp".to_owned()]),
        host_config: Some(HostConfig { port_bindings: Some([("8333/tcp".to_owned(), Some(vec![binding]))].into()), ..HostConfig::default() }),
        ..ContainerCreateBody::default()
    };
    case.docker.api().create_container(Some(CreateContainerOptions { name: Some(store.clone()), ..CreateContainerOptions::default() }), body).await?;
    case.docker.api().start_container(&store, None).await?;
    let ports = case.docker.api().inspect_container(&store, None).await?.network_settings.and_then(|settings| settings.ports).unwrap_or_default();
    let port = ports.into_values().flatten().flatten().find_map(|bound| bound.host_port).ok_or("Docker published no port of the store")?;
    let endpoint = format!("http://127.0.0.1:{port}");
    let storage = ObjectStorage::compatible(&endpoint, "us-east-1", KEY, AddressingStyle::Path);
    timeout(Duration::from_mins(1), async {
        while storage.s3().create_bucket().bucket("archives").send().await.is_err() {
            sleep(Duration::from_millis(250)).await;
        }
    })
    .await?;

    let record = Record { instances: BTreeMap::from([(case.instance.clone(), Instance { system_identifier: Some(system), ..case.held.clone() })]) };
    let scheduled = json!({
        "backend": case.backend, "environment": "local",
        "bucket": {"s3.compatible": {"bucket": "archives", "endpoint": endpoint, "region": "us-east-1"}},
        "policy": {"every": "5m", "keep": 2},
        "databases": [{"instance": case.instance, "name": "postgres"}],
        "record": record,
        "credentials": {"S3_ACCESS_KEY_ID": KEY.id, "S3_SECRET_ACCESS_KEY": KEY.secret},
    });
    let archived = async || -> Result<String, Box<dyn Error>> {
        let mut engine = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        engine.args(["internal", "backup"]).env_clear().env(VARIABLE, scheduled.to_string()).env("DOCKER_HOST", docker_host()?).stdin(Stdio::null()).kill_on_drop(true);
        let output = timeout(Duration::from_mins(2), engine.output()).await??;
        let printed = String::from_utf8(output.stdout)?;
        output.status.success().ok_or_else(|| String::from_utf8_lossy(&output.stderr).into_owned())?;
        Ok(printed.split_whitespace().nth(1).ok_or("the archive has no identity")?.to_owned())
    };
    let outcome = async {
        let [_, second, third] = [archived().await?, archived().await?, archived().await?];
        let mut kept =
            storage.list_objects("archives", &format!("{}/local/backups/", case.backend)).await?.iter().filter_map(|held| Some(held.key()?.rsplit_once('/')?.1.to_owned())).collect::<Vec<_>>();
        let mut newest = vec![second, third];
        kept.sort_unstable();
        newest.sort_unstable();
        assert_eq!(kept, newest, "each run adds one copy and the oldest leaves");
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    let (stopped, closed) = tokio::join!(cleanup.closed(), case.cleanup.closed());
    outcome?;
    stopped?;
    Ok(closed?)
}
