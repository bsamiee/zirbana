use std::collections::HashMap;

use bollard::models::{ContainerUpdateBody, EndpointSettings, HostConfig, NetworkConnectRequest, NetworkDisconnectRequest, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum};
use zirbana_docker::ContainerSpec;

use super::{Outcome, Shop, on};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_container_takes_other_limits_in_place() -> Outcome<()> {
    let shop = Shop::open("comparison")?;
    let limited = |host: HostConfig| ContainerSpec { started: false, ..on(shop.echoing("web"), host) };
    let id = shop.install(&limited(HostConfig::default())).await?;
    for (mebibytes, nano_cpus, pids_limit, restarts, maximum_retry_count) in [
        (64, 500_000_000, Some(64), RestartPolicyNameEnum::ALWAYS, None),
        (128, 1_500_000_000, Some(128), RestartPolicyNameEnum::ON_FAILURE, Some(3)),
        (32, 500_000_000, None, RestartPolicyNameEnum::NO, None),
    ] {
        let restart_policy = Some(RestartPolicy { name: Some(restarts), maximum_retry_count });
        let host = HostConfig { memory: Some(mebibytes << 20), nano_cpus: Some(nano_cpus), pids_limit, restart_policy, ..HostConfig::default() };
        assert_eq!(shop.settled(&limited(host)).await?, id, "{mebibytes} MiB and a restart policy of {restarts}");
        let held = shop.container(&id).await?.and_then(|held| held.inspection.host_config).ok_or("Docker told no limits")?;
        let policy = RestartPolicy { name: Some(restarts), maximum_retry_count: maximum_retry_count.or(Some(0)) };
        let limits = (held.memory, held.nano_cpus, held.pids_limit.filter(|&limit| limit > 0), held.restart_policy);
        assert_eq!(limits, (Some(mebibytes << 20), Some(nano_cpus), pids_limit, Some(policy)), "the limits Docker holds");
    }
    assert_ne!(shop.settled(&limited(HostConfig::default())).await?, id, "a container that no longer declares its memory");
    Ok(())
}

#[tokio::test]
async fn a_container_gets_its_limit_and_endpoint_back_and_takes_another_endpoint_in_place() -> Outcome<()> {
    let shop = Shop::open("comparison")?;
    let (web, network) = (on(shop.echoing("web"), HostConfig { pids_limit: Some(64), ..HostConfig::default() }), shop.project.network().name);
    let joined = |endpoint: EndpointSettings| {
        let mut web = web.clone();
        web.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(network.clone(), endpoint)])) });
        web
    };
    let alias = EndpointSettings { aliases: Some(vec!["web".to_owned()]), ..EndpointSettings::default() };
    let id = shop.install(&joined(alias.clone())).await?;
    shop.stop(&id).await?;
    shop.api().update_container(&id, ContainerUpdateBody { pids_limit: Some(8), ..ContainerUpdateBody::default() }).await?;
    assert_eq!(shop.settled(&joined(alias.clone())).await?, id, "a stopped container starts again");
    assert_eq!(shop.container(&id).await?.and_then(|held| held.inspection.host_config?.pids_limit), Some(64), "its own limit");

    shop.api().disconnect_network(&network, NetworkDisconnectRequest { container: id.clone(), force: None }).await?;
    shop.api().connect_network(&network, NetworkConnectRequest { container: id.clone(), endpoint_config: None }).await?;
    let interface = Some(HashMap::from([("com.docker.network.endpoint.ifname".to_owned(), "shop0".to_owned())]));
    let named = EndpointSettings { aliases: Some(vec!["web".to_owned(), "shop".to_owned()]), gw_priority: Some(5), driver_opts: interface, ..EndpointSettings::default() };
    for endpoint in [alias.clone(), named, alias, EndpointSettings::default()] {
        assert_eq!(shop.settled(&joined(endpoint.clone())).await?, id, "{endpoint:?}");
    }
    assert_ne!(shop.settled(&web).await?, id, "a container that no longer declares its network");
    Ok(())
}
