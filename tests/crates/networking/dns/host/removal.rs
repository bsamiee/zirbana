use core::assert_matches;

use zirbana_accounts::{ProviderError, Refusal};
use zirbana_accounts_tests::Outcome;
use zirbana_dns::capabilities::Capabilities;
use zirbana_dns::{DnsError, zones::Visibility};
use zirbana_dns_tests::Hierarchy;
use zirbana_docker_tests::Network;

use crate::publications::InMemoryProvider;

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_zone_stays_while_a_server_of_its_parent_names_one_of_its_servers() -> Outcome {
    let hierarchy = Hierarchy::start(&Network::create()?, ["ns.own.test", "ns.next.test"])?;
    let provider = InMemoryProvider::new("shop.test", Visibility::Public, &["ns.own.test"], Capabilities::default());
    let zone = provider.client().await?.with_resolver(hierarchy.resolver()?);
    zone.check_removal().await?;
    for delegation in ["shop NS ns.own.test.", "shop NS ns.own.test.\nshop NS ns.next.test."] {
        hierarchy.delegate(delegation)?;
        let refused = zone.check_removal().await;
        assert_matches!(refused, Err(DnsError::Provider(ProviderError::Refused { refusal: Refusal::State(_), .. })), "visitors arrive through {delegation}");
    }
    hierarchy.delegate("shop NS ns.next.test.")?;
    zone.check_removal().await?;

    let beside = InMemoryProvider::new("shop.test", Visibility::Public, &["a.nic.test", "b.nic.test"], Capabilities::default());
    hierarchy.parent.iter().try_for_each(|server| server.serve("shop.test", "@ NS a.nic.test.\n@ NS b.nic.test."))?;
    Ok(beside.client().await?.with_resolver(hierarchy.resolver()?).check_removal().await?)
}
