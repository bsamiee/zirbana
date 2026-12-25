use core::assert_matches;
use std::collections::HashMap;

use bollard::models::{ContainerCreateBody, ContainerUpdateBody, EndpointSettings, HostConfig, NetworkConnectRequest, NetworkDisconnectRequest, NetworkingConfig};
use bollard::query_parameters::CreateContainerOptions;
use futures::{StreamExt, stream};
use rstest::rstest;
use serde_json::{Map, Value, json};
use zirbana_docker::containers::Provenance;
use zirbana_docker::containers::comparison::Difference;
use zirbana_docker::containers::files::{Upload, UploadChange};
use zirbana_docker::containers::health::Probe;
use zirbana_docker::projects::Observation;
use zirbana_docker::projects::plan::{Change, Plan, Run};
use zirbana_docker::{ContainerSpec, Docker};

use crate::{BOUND, ENDING, Outcome, echoing, engine, project, shown};

// --- [FIXTURES] ------------------------------------------------------------------------

fn stated(spec: &ContainerSpec, field: &str, value: &Value) -> Outcome<ContainerSpec> {
    let mut body = serde_json::to_value(&spec.body)?;
    let nested = match field.split_once('.') {
        Some((section, name)) => json!({ section: { name: value } }),
        None => json!({ field: value }),
    };
    merge(&mut body, nested);
    Ok(ContainerSpec { body: serde_path_to_error::deserialize::<_, ContainerCreateBody>(body)?, started: false, ..spec.clone() })
}

fn merge(into: &mut Value, stated: Value) {
    match (into, stated) {
        (Value::Object(held), Value::Object(stated)) => stated.into_iter().for_each(|(key, value)| merge(held.entry(key).or_insert_with(|| Map::new().into()), value)),
        (held, stated) => *held = stated,
    }
}

async fn planned(engine: &Docker, spec: &ContainerSpec) -> Outcome<Change> {
    let observed = Observation { retain_others: true, ..engine.observe_project(&spec.project, BOUND).await.map_err(shown)? };
    let mut changes = Plan::new(&spec.project, core::slice::from_ref(spec), &[], &observed)?.steps.into_iter().map(|step| step.change);
    changes.rfind(|change| matches!(change, Change::Install(_) | Change::Keep { .. })).ok_or_else(|| "the plan leaves its container out".into())
}

async fn restated(engine: &Docker, field: &str, in_place: bool, values: &[Value]) -> Outcome<()> {
    let mut plain = ContainerSpec { started: false, ..echoing(&project("comparison")?, "web") };
    plain.body.cmd = Some(vec!["-l".to_owned()]);
    let mut held = engine.converge(&plain).await.map_err(shown)?;
    for value in values {
        let spec = stated(&plain, field, value)?;
        let named = |reason: &Difference| matches!(reason, Difference::Field(named) if named.contains(field.rsplit('.').next().unwrap_or(field)));
        match planned(engine, &spec).await? {
            Change::Keep { id, update: Some(_), .. } if in_place && id == held => (),
            Change::Install(members) if !in_place && members.first().reasons.iter().any(named) => (),
            other => return Err(format!("{field} {value} is planned as {other:?}").into()),
        }
        held = engine.converge(&spec).await.map_err(shown)?;
        match planned(engine, &spec).await? {
            Change::Keep { id, update: None, run: None, .. } if id == held => (),
            other => return Err(format!("{field} {value} is planned again as {other:?}").into()),
        }
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::as_it_was(None, &[])]
#[case::with_a_host_folder(Some("/etc:/host:ro"), &["HostConfig.Binds"])]
#[tokio::test]
async fn a_container_remade_by_hand_with_our_labels_is_replaced_for_what_it_adds(#[case] folder: Option<&str>, #[case] named: &[&str]) -> Outcome<()> {
    let (engine, spec) = (engine()?, ContainerSpec { started: false, ..echoing(&project("comparison")?, "web") });
    let id = engine.converge(&spec).await.map_err(shown)?;
    let held = engine.container(&id).await?.ok_or("the container is gone")?;
    engine.remove(&id).await?;
    let copied = serde_path_to_error::deserialize::<_, ContainerCreateBody>(serde_json::to_value(held.config)?)?;
    let host = HostConfig { binds: folder.map(|folder| vec![folder.to_owned()]), ..held.host_config.unwrap_or_default() };
    let options = CreateContainerOptions { name: Some(spec.name.clone()), ..CreateContainerOptions::default() };
    engine.api().create_container(Some(options), ContainerCreateBody { host_config: Some(host), ..copied }).await?;
    let reasons = match planned(&engine, &spec).await? {
        Change::Install(members) => members.first().reasons.clone(),
        _ => Vec::new(),
    };
    assert_eq!(reasons.iter().map(ToString::to_string).collect::<Vec<_>>(), named);
    Ok(())
}

#[tokio::test]
async fn each_stated_setting_is_changed_once_and_then_left_alone() -> Outcome<()> {
    let engine = engine()?;
    let replaced = [
        ("Cmd", json!([["-v"], ["-n", "-v"]])),
        ("Domainname", json!(["example.com"])),
        ("Entrypoint", json!([["sh"], [""]])),
        ("Env", json!([["A=1"], ["A=2", "B="], ["PATH=/bin"]])),
        ("ExposedPorts", json!([{ "81/tcp": {} }, { "81/tcp": {}, "82/udp": {} }])),
        ("Healthcheck", json!([{ "Test": ["CMD", "true"] }, { "Test": ["CMD", "true"], "Interval": 5_000_000_000_i64 }, { "Test": ["NONE"] }])),
        ("Hostname", json!(["one", "two"])),
        ("Labels", json!([{ "team": "one" }, { "team": "" }])),
        ("OpenStdin", json!([true])),
        ("StopSignal", json!(["SIGINT", "SIGUSR1"])),
        ("StopTimeout", json!([7, 9])),
        ("Tty", json!([true])),
        ("User", json!(["nobody", "0"])),
        ("WorkingDir", json!(["/tmp", "/srv/"])),
        ("HostConfig.CapAdd", json!([["NET_ADMIN"], ["CAP_SYS_PTRACE", "NET_ADMIN"]])),
        ("HostConfig.CapDrop", json!([["ALL"]])),
        ("HostConfig.Dns", json!([["192.0.2.1"]])),
        ("HostConfig.ExtraHosts", json!([["db:192.0.2.1"], ["db:192.0.2.2"]])),
        ("HostConfig.GroupAdd", json!([["27"]])),
        ("HostConfig.Init", json!([true])),
        ("HostConfig.LogConfig", json!([{ "Type": "local", "Config": { "max-size": "1m" } }, { "Type": "none", "Config": {} }])),
        ("HostConfig.Mounts", json!([[{ "Type": "tmpfs", "Target": "/scratch", "TmpfsOptions": { "SizeBytes": 1_048_576 } }]])),
        ("HostConfig.NetworkMode", json!(["none", "host"])),
        ("HostConfig.OomScoreAdj", json!([100])),
        ("HostConfig.PidMode", json!(["host"])),
        ("HostConfig.PortBindings", json!([{ "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "" }] }, { "80/tcp": [{ "HostIp": "", "HostPort": "49160" }] }])),
        ("HostConfig.Privileged", json!([true])),
        ("HostConfig.ReadonlyRootfs", json!([true])),
        ("HostConfig.SecurityOpt", json!([["no-new-privileges"]])),
        ("HostConfig.ShmSize", json!([1_048_576])),
        ("HostConfig.Sysctls", json!([{ "net.ipv4.ip_forward": "1" }])),
        ("HostConfig.Tmpfs", json!([{ "/scratch": "size=1m" }])),
        ("HostConfig.Ulimits", json!([[{ "Name": "nofile", "Soft": 1024, "Hard": 2048 }]])),
    ];
    let updated = [
        ("HostConfig.CpuShares", json!([512, 256])),
        ("HostConfig.CpusetCpus", json!(["0"])),
        ("HostConfig.Memory", json!([67_108_864, 134_217_728, 33_554_432])),
        ("HostConfig.MemoryReservation", json!([33_554_432])),
        ("HostConfig.NanoCpus", json!([500_000_000, 1_500_000_000])),
        ("HostConfig.PidsLimit", json!([64, 128])),
        ("HostConfig.RestartPolicy", json!([{ "Name": "always" }, { "Name": "on-failure", "MaximumRetryCount": 3 }, { "Name": "no" }])),
    ];
    let settings = replaced.map(|(field, values)| (field, false, values)).into_iter().chain(updated.map(|(field, values)| (field, true, values)));
    let failed = stream::iter(settings)
        .map(async |(field, in_place, values)| restated(&engine, field, in_place, values.as_array().map_or(&[], Vec::as_slice)).await.err().map(|failure| format!("{field}: {failure}")));
    let failed = failed.buffer_unordered(BOUND.get()).filter_map(core::future::ready).collect::<Vec<_>>().await;
    assert_eq!(failed, Vec::<String>::new());
    Ok(())
}

#[tokio::test]
async fn only_what_a_container_runs_with_replaces_it() -> Outcome<()> {
    let (engine, project) = (engine()?, project("comparison")?);
    let upload = |bytes: &[u8], on_change| Upload { path: "/tmp/settings".to_owned(), bytes: bytes.to_vec().into(), on_change, .. };
    let provenance = |revision: &str| Provenance { labels: [("revision".to_owned(), revision.to_owned())].into(), variables: [("REVISION".to_owned(), revision.to_owned())].into() };
    let mut plain = ContainerSpec { started: false, uploads: vec![upload(b"one", UploadChange::Keep)], provenance: provenance("one"), ..echoing(&project, "web") };
    plain.body.env = Some(vec!["REVISION=stated".to_owned()]);
    let id = engine.converge(&plain).await.map_err(shown)?;
    for (change, spec) in [
        ("provenance", ContainerSpec { provenance: provenance("two"), ..plain.clone() }),
        ("a file its owner updates", ContainerSpec { uploads: vec![upload(b"two", UploadChange::Keep)], ..plain.clone() }),
        ("time to drain", ContainerSpec { drain: ENDING, ..plain.clone() }),
    ] {
        assert!(matches!(planned(&engine, &spec).await?, Change::Keep { id: held, update: None, run: None, .. } if held == id), "{change}");
    }
    for (change, spec) in [
        ("a file", ContainerSpec { uploads: vec![upload(b"one", UploadChange::Recreate)], ..plain.clone() }),
        ("probe", ContainerSpec { probe: Probe { within: ENDING, .. }, ..plain.clone() }),
        ("identity", ContainerSpec { identity: "api".to_owned(), ..plain.clone() }),
    ] {
        assert!(matches!(planned(&engine, &spec).await?, Change::Install(members) if members.first().predecessor.as_ref() == Some(&id)), "{change}");
    }
    Ok(())
}

#[tokio::test]
async fn what_someone_changed_on_a_container_is_put_back() -> Outcome<()> {
    let (engine, project) = (engine()?, project("comparison")?);
    let mut spec = echoing(&project, "web");
    let network = project.network().name;
    let endpoint = EndpointSettings { aliases: Some(vec!["web".to_owned()]), ..EndpointSettings::default() };
    spec.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(network.clone(), endpoint)])) });
    spec.body.host_config = Some(HostConfig { pids_limit: Some(64), ..HostConfig::default() });
    let id = engine.converge(&spec).await.map_err(shown)?;
    let settled = async |change: &str| match planned(&engine, &spec).await? {
        Change::Keep { update: None, run: None, .. } => Ok(()),
        other => Err(format!("{change} leaves {other:?}").into()),
    };
    engine.stop(&id).await?;
    assert_matches!(planned(&engine, &spec).await?, Change::Keep { run: Some(Run::Start), .. });
    engine.api().update_container(&id, ContainerUpdateBody { pids_limit: Some(8), ..ContainerUpdateBody::default() }).await?;
    assert_eq!(engine.converge(&spec).await.map_err(shown)?, id, "a stopped container starts again under its own limit");
    settled("a start").await?;
    engine.api().disconnect_network(&network, NetworkDisconnectRequest { container: id.clone(), force: None }).await?;
    engine.api().connect_network(&network, NetworkConnectRequest { container: id.clone(), endpoint_config: None }).await?;
    assert_matches!(planned(&engine, &spec).await?, Change::Install(members) if members.first().reasons == [Difference::NETWORKS]);
    engine.converge(&spec).await.map_err(shown)?;
    settled("a replacement").await
}
