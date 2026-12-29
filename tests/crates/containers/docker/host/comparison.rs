use core::assert_matches;

use bollard::models::{ContainerConfig, ContainerCreateBody, ContainerUpdateBody, HostConfig, NetworkConnectRequest, NetworkDisconnectRequest};
use bollard::query_parameters::CreateContainerOptions;
use futures::{StreamExt, stream};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::health::Probe;
use zirbana_docker::projects::plan::{Change, Run};
use zirbana_docker::{ContainerSpec, Docker};
use zirbana_docker::{containers::Provenance, containers::comparison::Difference};

use super::{BOUND, ENDING, Outcome, echoing, engine, planned, project, shown, with_settings};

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
async fn runtime_changes_trigger_replacement_while_provenance_and_drain_changes_preserve_the_container() -> Outcome<()> {
    let (engine, project) = (engine()?, project("comparison")?);
    let upload = |path: &str, bytes: &[u8], on_change| Upload { path: path.to_owned(), bytes: bytes.to_vec().into(), on_change, .. };
    let uploads = |updated: &[u8], read: &[u8]| vec![upload("/tmp/updated", updated, UploadChange::Keep), upload("/tmp/read", read, UploadChange::Recreate)];
    let provenance = |revision: &str| Provenance { labels: [("revision".to_owned(), revision.to_owned())].into(), variables: [("REVISION".to_owned(), revision.to_owned())].into() };
    let plain = ContainerSpec { started: false, uploads: uploads(b"one", b"one"), provenance: provenance("one"), ..echoing(&project, "web") };
    let plain = with_settings(plain, json!({ "Env": ["REVISION=stated"], "HostConfig": { "Memory": 67_108_864 } }))?;
    let id = engine.converge(&plain).await.map_err(shown)?;
    for (change, spec) in [
        ("provenance", ContainerSpec { provenance: provenance("two"), ..plain.clone() }),
        ("a file its owner updates", ContainerSpec { uploads: uploads(b"two", b"one"), ..plain.clone() }),
        ("time to drain", ContainerSpec { drain: ENDING, ..plain.clone() }),
    ] {
        assert_matches!(planned(&engine, &spec).await?, Change::Keep { id: held, update: None, run: None, .. } if held == id, "{change}");
    }
    for (change, spec) in [
        ("a file", ContainerSpec { uploads: uploads(b"one", b"two"), ..plain.clone() }),
        ("the mode of a file", ContainerSpec { uploads: uploads(b"one", b"one").into_iter().map(|file| Upload { mode: 0o644, ..file }).collect(), ..plain.clone() }),
        ("probe", ContainerSpec { probe: Probe { within: ENDING, .. }, ..plain.clone() }),
        ("identity", ContainerSpec { identity: "api".to_owned(), ..plain.clone() }),
    ] {
        assert_matches!(planned(&engine, &spec).await?, Change::Install(members) if members.first().predecessor.as_ref() == Some(&id), "{change}");
    }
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

#[rstest]
#[case::as_it_was(|config, host| (config, host), &[])]
#[case::with_a_host_folder(|config, host| (config, HostConfig { binds: Some(vec!["/etc:/host:ro".to_owned()]), ..host }), &["HostConfig.Binds"])]
#[case::with_every_privilege(|config, host| (config, HostConfig { privileged: Some(true), ..host }), &["HostConfig.Privileged"])]
#[case::with_another_command(|config, host| (ContainerConfig { cmd: Some(vec!["-v".to_owned()]), ..config }, host), &["Config.Cmd"])]
#[case::with_another_variable(|config, host| (ContainerConfig { env: Some(vec!["EXTRA=manual".to_owned()]), ..config }, host), &["Config.Env"])]
#[tokio::test]
async fn copied_labels_do_not_hide_what_somebody_changed(#[case] change: fn(ContainerConfig, HostConfig) -> (ContainerConfig, HostConfig), #[case] named: &[&'static str]) -> Outcome<()> {
    let (engine, spec) = (engine()?, ContainerSpec { started: false, ..echoing(&project("comparison")?, "web") });
    let id = engine.converge(&spec).await.map_err(shown)?;
    let held = engine.container(&id).await?.ok_or("the container is gone")?;
    engine.remove(&id).await?;
    let (config, host) = change(held.config.unwrap_or_default(), held.host_config.unwrap_or_default());
    let copied = with_settings(spec.clone(), serde_json::to_value(config)?)?;
    let options = CreateContainerOptions { name: Some(spec.name.clone()), ..CreateContainerOptions::default() };
    engine.api().create_container(Some(options), ContainerCreateBody { host_config: Some(host), ..copied.body }).await?;
    let reasons = match planned(&engine, &spec).await? {
        Change::Install(members) => members.first().reasons.clone(),
        Change::Keep { update: None, run: None, .. } => Vec::new(),
        other => return Err(format!("the copy is planned as {other:?}").into()),
    };
    assert_eq!(reasons, named.iter().map(|&field| Difference::Field(field.into())).collect::<Vec<_>>());
    Ok(())
}
