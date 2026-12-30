use core::assert_matches;

use bollard::models::{ContainerUpdateBody, NetworkConnectRequest, NetworkDisconnectRequest};
use futures::{StreamExt, stream};
use serde_json::{Value, json};
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::projects::plan::{Change, Run};
use zirbana_docker::{ContainerSpec, Docker};

use super::{BOUND, Outcome, echoing, engine, planned, project, shown, with_settings};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn apply_settings(engine: &Docker, field: &str, in_place: bool, values: &Value) -> Outcome<()> {
    let plain = with_settings(ContainerSpec { started: false, ..echoing(&project("comparison")?, "web") }, json!({ "Cmd": ["-l"] }))?;
    let mut held = engine.converge(&plain).await.map_err(shown)?;
    for value in values.as_array().into_iter().flatten() {
        let (name, fields) = match field.split_once('.') {
            Some((section, name)) => (name, json!({ section: { name: value } })),
            None => (field, json!({ field: value })),
        };
        let spec = with_settings(plain.clone(), fields)?;
        let names = |reason: &Difference| matches!(reason, Difference::Field(named) if named.contains(name));
        match planned(engine, &spec).await? {
            Change::Keep { id, update: Some(_), .. } if in_place && id == held => (),
            Change::Install(members) if !in_place && members.first().reasons.iter().any(names) => (),
            other => return Err(format!("{value} is planned as {other:?}").into()),
        }
        held = engine.converge(&spec).await.map_err(shown)?;
        match planned(engine, &spec).await? {
            Change::Keep { id, update: None, run: None, .. } if id == held => (),
            other => return Err(format!("{value} is planned again as {other:?}").into()),
        }
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn each_setting_converges_after_one_update_or_replacement() -> Outcome<()> {
    let engine = engine()?;
    let settings = [
        ("Cmd", false, json!([["-v"], ["-n", "-v"]])),
        ("Entrypoint", false, json!([["sh"], [""]])),
        ("Env", false, json!([["A=1"], ["A=2", "B="], ["PATH=/bin"]])),
        ("ExposedPorts", false, json!([{ "81/tcp": {} }, { "81/tcp": {}, "82/udp": {} }])),
        ("Healthcheck", false, json!([{ "Test": ["CMD", "true"] }, { "Test": ["CMD", "true"], "Interval": 5_000_000_000_i64 }, { "Test": ["NONE"] }])),
        ("Hostname", false, json!(["one", "two", null])),
        ("Labels", false, json!([{ "team": "one" }, { "team": "" }])),
        ("WorkingDir", false, json!(["/tmp", "/srv/"])),
        ("HostConfig.CapAdd", false, json!([["NET_ADMIN"], ["CAP_SYS_PTRACE", "NET_ADMIN"]])),
        ("HostConfig.Devices", false, json!([[{ "PathOnHost": "/dev/null", "PathInContainer": "/dev/none", "CgroupPermissions": "rwm" }]])),
        ("HostConfig.Init", false, json!([true])),
        ("HostConfig.LogConfig", false, json!([{ "Type": "local", "Config": { "max-size": "1m" } }, { "Type": "none", "Config": {} }])),
        ("HostConfig.Mounts", false, json!([[{ "Type": "tmpfs", "Target": "/scratch", "TmpfsOptions": { "SizeBytes": 1_048_576 } }]])),
        ("HostConfig.NetworkMode", false, json!(["none", "host"])),
        ("HostConfig.PortBindings", false, json!([{ "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "" }] }, { "80/tcp": [{ "HostIp": "", "HostPort": "49160" }] }])),
        ("HostConfig.Privileged", false, json!([true])),
        ("HostConfig.ShmSize", false, json!([1_048_576])),
        ("HostConfig.Ulimits", false, json!([[{ "Name": "nofile", "Soft": 1024, "Hard": 2048 }]])),
        ("HostConfig.CpusetCpus", true, json!(["0"])),
        ("HostConfig.Memory", true, json!([67_108_864, 134_217_728, 33_554_432])),
        ("HostConfig.NanoCpus", true, json!([500_000_000, 1_500_000_000])),
        ("HostConfig.PidsLimit", true, json!([64, 128, null])),
        ("HostConfig.RestartPolicy", true, json!([{ "Name": "always" }, { "Name": "on-failure", "MaximumRetryCount": 3 }, { "Name": "no" }])),
    ];
    let failed = stream::iter(settings).map(async |(field, in_place, values)| apply_settings(&engine, field, in_place, &values).await.err().map(|failure| format!("{field}: {failure}")));
    let failed = failed.buffer_unordered(BOUND.get()).filter_map(core::future::ready).collect::<Vec<_>>().await;
    assert_eq!(failed, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn convergence_restores_resource_limits_and_network_aliases() -> Outcome<()> {
    let (engine, project) = (engine()?, project("comparison")?);
    let network = project.network().name;
    let joined = json!({ "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): { "Aliases": ["web"] } } }, "HostConfig": { "PidsLimit": 64 } });
    let spec = with_settings(echoing(&project, "web"), joined)?;
    let id = engine.converge(&spec).await.map_err(shown)?;
    engine.stop(&id).await?;
    assert_matches!(planned(&engine, &spec).await?, Change::Keep { run: Some(Run::Start), .. });
    engine.api().update_container(&id, ContainerUpdateBody { pids_limit: Some(8), ..ContainerUpdateBody::default() }).await?;
    assert_eq!(engine.converge(&spec).await.map_err(shown)?, id, "a stopped container starts again under its own limit");
    assert_matches!(planned(&engine, &spec).await?, Change::Keep { update: None, run: None, .. }, "after a start");
    engine.api().disconnect_network(&network, NetworkDisconnectRequest { container: id.clone(), force: None }).await?;
    engine.api().connect_network(&network, NetworkConnectRequest { container: id.clone(), endpoint_config: None }).await?;
    assert_matches!(planned(&engine, &spec).await?, Change::Keep { networks: Some(membership), .. } if membership.joins.contains_key(&network));
    assert_eq!(engine.converge(&spec).await.map_err(shown)?, id, "a running container that lost its alias");
    assert_matches!(planned(&engine, &spec).await?, Change::Keep { update: None, networks: None, run: None, .. }, "after it joined again");
    Ok(())
}

#[tokio::test]
async fn a_running_container_takes_other_endpoint_settings_and_gives_way_to_one_on_the_default_network() -> Outcome<()> {
    let (engine, project) = (engine()?, project("endpoints")?);
    let (network, plain) = (project.network().name, echoing(&project, "web"));
    let joined = |endpoint: Value| with_settings(plain.clone(), json!({ "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): endpoint } } }));
    let id = engine.converge(&joined(json!({ "Aliases": ["web"] }))?).await.map_err(shown)?;
    let named = json!({ "Aliases": ["web", "shop"], "GwPriority": 5, "DriverOpts": { "com.docker.network.endpoint.ifname": "shop0" } });
    for endpoint in [named, json!({ "Aliases": ["web"] }), json!({})] {
        let spec = joined(endpoint.clone())?;
        assert_matches!(planned(&engine, &spec).await?, Change::Keep { networks: Some(membership), .. } if membership.joins.contains_key(&network), "{endpoint}");
        assert_eq!(engine.converge(&spec).await.map_err(shown)?, id, "{endpoint}");
        assert_matches!(planned(&engine, &spec).await?, Change::Keep { update: None, networks: None, run: None, .. }, "{endpoint} a second time");
    }
    let successor = engine.converge(&plain).await.map_err(shown)?;
    assert_ne!(successor, id, "a container that no longer declares its network");
    assert_eq!(engine.converge(&plain).await.map_err(shown)?, successor, "a second time");
    Ok(())
}
