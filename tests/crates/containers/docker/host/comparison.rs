use bollard::models::{ContainerUpdateBody, NetworkConnectRequest, NetworkDisconnectRequest};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_docker::ContainerSpec;

use super::{Outcome, echoing, project, settled, with_settings};

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::cmd("Cmd", false, json!([["-v"], ["-n", "-v"]]))]
#[case::entrypoint("Entrypoint", false, json!([["sh"], [""]]))]
#[case::env("Env", false, json!([["A=1"], ["A=2", "B="], ["PATH=/bin"]]))]
#[case::exposed_ports("ExposedPorts", false, json!([{ "81/tcp": {} }, { "81/tcp": {}, "82/udp": {} }]))]
#[case::healthcheck("Healthcheck", false, json!([{ "Test": ["CMD", "true"] }, { "Test": ["CMD", "true"], "Interval": 5_000_000_000_i64 }, { "Test": ["NONE"] }]))]
#[case::hostname("Hostname", false, json!(["one", "two", null]))]
#[case::labels("Labels", false, json!([{ "team": "one" }, { "team": "" }]))]
#[case::working_dir("WorkingDir", false, json!(["/tmp", "/srv/"]))]
#[case::cap_add("HostConfig.CapAdd", false, json!([["NET_ADMIN"], ["CAP_SYS_PTRACE", "NET_ADMIN"]]))]
#[case::devices("HostConfig.Devices", false, json!([[{ "PathOnHost": "/dev/null", "PathInContainer": "/dev/none", "CgroupPermissions": "rwm" }]]))]
#[case::init("HostConfig.Init", false, json!([true]))]
#[case::log_config("HostConfig.LogConfig", false, json!([{ "Type": "local", "Config": { "max-size": "1m" } }, { "Type": "none", "Config": {} }]))]
#[case::mounts("HostConfig.Mounts", false, json!([[{ "Type": "tmpfs", "Target": "/scratch", "TmpfsOptions": { "SizeBytes": 1_048_576 } }]]))]
#[case::network_mode("HostConfig.NetworkMode", false, json!(["none", "host"]))]
#[case::port_bindings("HostConfig.PortBindings", false, json!([{ "80/tcp": [{ "HostIp": "127.0.0.1", "HostPort": "" }] }, { "80/tcp": [{ "HostIp": "", "HostPort": "49160" }] }]))]
#[case::privileged("HostConfig.Privileged", false, json!([true]))]
#[case::shm_size("HostConfig.ShmSize", false, json!([1_048_576]))]
#[case::ulimits("HostConfig.Ulimits", false, json!([[{ "Name": "nofile", "Soft": 1024, "Hard": 2048 }]]))]
#[case::cpuset_cpus("HostConfig.CpusetCpus", true, json!(["0"]))]
#[case::memory("HostConfig.Memory", true, json!([67_108_864, 134_217_728, 33_554_432]))]
#[case::nano_cpus("HostConfig.NanoCpus", true, json!([500_000_000, 1_500_000_000]))]
#[case::pids_limit("HostConfig.PidsLimit", true, json!([64, 128, null]))]
#[case::restart_policy("HostConfig.RestartPolicy", true, json!([{ "Name": "always" }, { "Name": "on-failure", "MaximumRetryCount": 3 }, { "Name": "no" }]))]
#[tokio::test]
async fn a_setting_converges_after_one_replacement_or_one_change_in_place(#[case] field: &str, #[case] in_place: bool, #[case] values: Value) -> Outcome<()> {
    let engine = project("comparison")?;
    let plain = with_settings(ContainerSpec { started: false, ..echoing(&engine.project, "web") }, json!({ "Cmd": ["-l"] }))?;
    let mut held = engine.install(&plain).await?;
    for value in values.as_array().into_iter().flatten() {
        let fields = field.rsplit('.').fold(value.clone(), |inner, name| json!({ name: inner }));
        let next = settled(&engine, &with_settings(plain.clone(), fields)?).await.map_err(|failure| format!("{value}: {failure}"))?;
        assert_eq!(next == held, in_place, "{value} turns {held} into {next}");
        held = next;
    }
    Ok(())
}

#[tokio::test]
async fn a_running_container_gets_its_limits_and_endpoints_back_and_takes_others_in_place() -> Outcome<()> {
    let engine = project("comparison")?;
    let network = engine.project.network().name;
    let limited = with_settings(echoing(&engine.project, "web"), json!({ "HostConfig": { "PidsLimit": 64 } }))?;
    let joined = |endpoint: &Value| with_settings(limited.clone(), json!({ "NetworkingConfig": { "EndpointsConfig": { (network.as_str()): endpoint } } }));
    let alias = json!({ "Aliases": ["web"] });
    let id = engine.install(&joined(&alias)?).await?;
    engine.stop(&id).await?;
    engine.api().update_container(&id, ContainerUpdateBody { pids_limit: Some(8), ..ContainerUpdateBody::default() }).await?;
    assert_eq!(settled(&engine, &joined(&alias)?).await?, id, "a stopped container starts again under its own limit");

    engine.api().disconnect_network(&network, NetworkDisconnectRequest { container: id.clone(), force: None }).await?;
    engine.api().connect_network(&network, NetworkConnectRequest { container: id.clone(), endpoint_config: None }).await?;
    let named = json!({ "Aliases": ["web", "shop"], "GwPriority": 5, "DriverOpts": { "com.docker.network.endpoint.ifname": "shop0" } });
    for endpoint in [alias.clone(), named, alias, json!({})] {
        assert_eq!(settled(&engine, &joined(&endpoint)?).await?, id, "{endpoint}");
    }
    assert_ne!(settled(&engine, &limited).await?, id, "a container that no longer declares its network");
    Ok(())
}
