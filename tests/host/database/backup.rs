use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::process::Stdio;

use bollard::models::{ContainerCreateBody, HostConfig, PortBinding};
use bollard::query_parameters::CreateContainerOptions;
use serde_json::json;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana_deployment::record::Record;
use zirbana_deployment::worker::VARIABLE;
use zirbana_object_storage::{AccessKey, AddressingStyle, ObjectStorage};
use zirbana_placement::catalog::ServiceEngine;
use zirbana_registry::PinnedImage;

use crate::support::cleanup::Cleanup;
use crate::support::endpoint::docker_host;
use crate::support::services::{LocalServices, shared};
use crate::support::unique;

const KEY: AccessKey<'static> = AccessKey { id: "archive", secret: "archive-secret", session_token: None };

#[tokio::test]
async fn a_timer_archives_with_nothing_but_its_variable_and_keeps_the_stated_copies() -> Result<(), Box<dyn Error>> {
    let case = LocalServices::new("host-archive").await?;
    case.apply(json!({"docs": {"db": {"postgres": {}}}}), shared(ResourceKind::Postgres, &[])).await?;
    let held = case.stored(ServiceKind::RelationalDatabase).await?;
    let name = zirbana_placement::catalog::instance(ServiceKind::RelationalDatabase);

    let store = unique("host-archive-store");
    let image = ServiceEngine::Seaweedfs.image();
    let image = PinnedImage::new(&image.reference, image.digest.clone(), None);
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

    let environment = case.project.name.strip_prefix(&format!("{}.", case.backend)).ok_or("the project names no environment")?;
    let record = Record { instances: BTreeMap::from([(name.clone(), held)]) };
    let scheduled = json!({"archive": {
        "backend": case.backend, "environment": environment,
        "store": {"s3Compatible": {"bucket": "archives", "endpoint": endpoint, "region": "us-east-1"}},
        "schedule": {"every": "5m", "keep": 2},
        "databases": [{"instance": name, "name": "docs_db"}],
        "record": record,
        "credentials": {"S3_ACCESS_KEY_ID": KEY.id, "S3_SECRET_ACCESS_KEY": KEY.secret},
    }});
    let archived = async || -> Result<String, Box<dyn Error>> {
        let mut engine = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        engine.args(["internal", "maintain"]).env_clear().env(VARIABLE, scheduled.to_string()).env("DOCKER_HOST", docker_host()?).stdin(Stdio::null()).kill_on_drop(true);
        let output = timeout(Duration::from_mins(2), engine.output()).await??;
        let printed = String::from_utf8(output.stdout)?;
        output.status.success().ok_or_else(|| String::from_utf8_lossy(&output.stderr).into_owned())?;
        Ok(printed.split_whitespace().nth(1).ok_or("the archive has no identity")?.to_owned())
    };
    let outcome = async {
        let [_, second, third] = [archived().await?, archived().await?, archived().await?];
        let mut kept = storage
            .list_objects("archives", &format!("{}/{environment}/backups/", case.backend))
            .await?
            .iter()
            .filter_map(|object| Some(object.key()?.rsplit_once('/')?.1.to_owned()))
            .collect::<Vec<_>>();
        let mut newest = vec![second, third];
        kept.sort_unstable();
        newest.sort_unstable();
        assert_eq!(kept, newest, "each run adds one copy and the oldest leaves");
        Ok::<_, Box<dyn Error>>(())
    }
    .await;
    let (stopped, closed) = tokio::join!(cleanup.closed(), case.closed());
    outcome?;
    stopped?;
    Ok(closed?)
}
