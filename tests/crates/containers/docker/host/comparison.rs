use std::collections::HashMap;

use bollard::models::{ContainerUpdateBody, EndpointSettings, HostConfig, NetworkConnectRequest, NetworkDisconnectRequest, NetworkingConfig, RestartPolicy, RestartPolicyNameEnum};
use rstest::rstest;
use zirbana_docker::ContainerSpec;

use super::{Outcome, Shop, on, words};

// --- [FIXTURES] ------------------------------------------------------------------------

fn limits(host: &HostConfig) -> ([i64; 3], RestartPolicyNameEnum, i64) {
    let RestartPolicy { name, maximum_retry_count } = host.restart_policy.clone().unwrap_or_default();
    let resources = [host.memory, host.nano_cpus, host.pids_limit.filter(|&limit| limit > 0)].map(Option::unwrap_or_default);
    (resources, name.filter(|&name| name != RestartPolicyNameEnum::EMPTY).unwrap_or(RestartPolicyNameEnum::NO), maximum_retry_count.unwrap_or_default())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::memory([67_108_864, 134_217_728, 33_554_432].map(|memory| HostConfig { memory: Some(memory), ..HostConfig::default() }).into())]
#[case::processors([500_000_000, 1_500_000_000].map(|nano_cpus| HostConfig { nano_cpus: Some(nano_cpus), ..HostConfig::default() }).into())]
#[case::processes([Some(64), Some(128), None].map(|pids_limit| HostConfig { pids_limit, ..HostConfig::default() }).into())]
#[case::restarts(
    [(RestartPolicyNameEnum::ALWAYS, None), (RestartPolicyNameEnum::ON_FAILURE, Some(3)), (RestartPolicyNameEnum::NO, None)]
        .map(|(name, maximum_retry_count)| HostConfig { restart_policy: Some(RestartPolicy { name: Some(name), maximum_retry_count }), ..HostConfig::default() })
        .into()
)]
#[tokio::test]
async fn a_container_takes_each_other_limit_in_place(#[case] stated: Vec<HostConfig>) -> Outcome<()> {
    let shop = Shop::open("comparison")?;
    let limited = |host: HostConfig| ContainerSpec { started: false, ..on(shop.echoing("web"), host) };
    let id = shop.install(&limited(HostConfig::default())).await?;
    for host in stated {
        let want = limits(&host);
        assert_eq!(shop.settled(&limited(host)).await?, id, "{want:?}");
        assert_eq!(shop.container(&id).await?.and_then(|held| held.inspection.host_config).as_ref().map(limits), Some(want), "the limits Docker holds");
    }
    Ok(())
}

#[tokio::test]
async fn a_container_gets_its_limit_and_endpoint_back_and_takes_another_endpoint_in_place() -> Outcome<()> {
    let shop = Shop::open("comparison")?;
    let network = shop.project.network().name;
    let limited = on(shop.echoing("web"), HostConfig { pids_limit: Some(64), ..HostConfig::default() });
    let joined = |endpoint: &EndpointSettings| {
        let mut web = limited.clone();
        web.body.networking_config = Some(NetworkingConfig { endpoints_config: Some(HashMap::from([(network.clone(), endpoint.clone())])) });
        web
    };
    let alias = EndpointSettings { aliases: Some(words(["web"])), ..EndpointSettings::default() };
    let id = shop.install(&joined(&alias)).await?;
    shop.stop(&id).await?;
    shop.api().update_container(&id, ContainerUpdateBody { pids_limit: Some(8), ..ContainerUpdateBody::default() }).await?;
    assert_eq!(shop.settled(&joined(&alias)).await?, id, "a stopped container starts again");
    assert_eq!(shop.container(&id).await?.and_then(|held| held.inspection.host_config?.pids_limit), Some(64), "its own limit");

    shop.api().disconnect_network(&network, NetworkDisconnectRequest { container: id.clone(), force: None }).await?;
    shop.api().connect_network(&network, NetworkConnectRequest { container: id.clone(), endpoint_config: None }).await?;
    let interface = Some(HashMap::from([("com.docker.network.endpoint.ifname".to_owned(), "shop0".to_owned())]));
    let named = EndpointSettings { aliases: Some(words(["web", "shop"])), gw_priority: Some(5), driver_opts: interface, ..EndpointSettings::default() };
    for endpoint in [alias.clone(), named, alias, EndpointSettings::default()] {
        assert_eq!(shop.settled(&joined(&endpoint)).await?, id, "{endpoint:?}");
    }
    assert_ne!(shop.settled(&limited).await?, id, "a container that no longer declares its network");
    Ok(())
}
