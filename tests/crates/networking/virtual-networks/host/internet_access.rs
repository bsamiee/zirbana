use core::error::Error;
use core::future::ready;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aws_sdk_ec2::types::{IpPermission, IpRange};
use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts_tests::{Moto, converges, online};
use zirbana_docker_tests::cloud;
use zirbana_virtual_networks::resources::{IngressRule, Protocol};
use zirbana_virtual_networks::topology::{Action, NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec};
use zirbana_virtual_networks::{Networks, Topology};

use crate::cloud::{connected, started};

// --- [FIXTURES] ------------------------------------------------------------------------

const NETWORK: &str = "shop";
const SETTLES: Duration = Duration::from_secs(30);

fn rule(port: u16, source: &str) -> Result<IngressRule, ipnet::AddrParseError> { Ok(IngressRule { protocol: Protocol::Tcp, ports: port.into(), source: source.parse()? }) }

fn topology(networks: &Arc<dyn Networks>, owner: Uuid, ingress: &BTreeSet<IngressRule>) -> Result<Topology, Box<dyn Error>> {
    let subnet = SubnetSpec { location: Some("us-west-2a".to_owned()), ..SubnetSpec::default() };
    let spec = NetworkSpec {
        owner,
        source: Source::Create,
        prefixes: BTreeSet::from(["10.20.0.0/16".parse()?]),
        subnets: BTreeMap::from([("10.20.1.0/24".parse()?, subnet)]),
        peers: BTreeSet::new(),
        ingress: Some(ingress.clone()),
    };
    Ok(Topology::new([(NETWORK.to_owned(), Arc::clone(networks), spec)], BTreeMap::new())?)
}

fn admitted(observed: &Observed) -> Result<(&BTreeSet<IngressRule>, &BTreeSet<IngressRule>), &'static str> {
    let key = ResourceKey { part: Part::Firewall, network: NETWORK.to_owned() };
    let firewall = observed.get(&key).and_then(|found| found.observed.try_as_firewall_ref()).ok_or("the network has no firewall")?;
    Ok((&firewall.ingress, &firewall.unmanaged))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_created_network_admits_the_stated_rules_and_keeps_those_of_another_owner() -> Result<(), Box<dyn Error>> {
    let account = started().await?;
    let client = aws_sdk_ec2::Client::new(account.config());
    let networks = Arc::new(account) as Arc<dyn Networks>;
    let (owner, request) = (Uuid::new_v4(), Uuid::new_v4());
    let first = BTreeSet::from([rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?]);
    let wanted = topology(&networks, owner, &first)?;
    assert_eq!(wanted.changes(NETWORK, &wanted.observe(wanted.keys()).await?)?.len(), 5, "a network, its subnet, its firewall and both rules are new");
    let observed = wanted.reconcile(None, request, SETTLES).await?;
    assert_eq!(admitted(&observed)?, (&first, &BTreeSet::new()), "every stated rule is admitted");
    assert_eq!(wanted.changes(NETWORK, &observed)?, [], "a settled network needs no change");

    let within = BTreeSet::from([rule(22, "203.0.113.7/32")?, rule(443, "198.51.100.0/24")?]);
    let narrowed = topology(&networks, owner, &within)?;
    let settled = narrowed.reconcile(Some(&wanted), request, SETTLES).await?;
    assert_eq!(admitted(&settled)?, (&within, &BTreeSet::new()), "a narrower rule opens before the one that contained it closes");
    wanted.reconcile(Some(&narrowed), request, SETTLES).await?;

    let by_hand = rule(5432, "198.51.100.0/24")?;
    let groups = client.describe_security_groups().send().await?;
    let network = observed.get(&ResourceKey { part: Part::Network, network: NETWORK.to_owned() }).ok_or("the network is missing")?;
    let group = groups.security_groups().iter().find(|group| group.vpc_id() == Some(&network.identity.id)).and_then(|group| group.group_id());
    let permission = IpPermission::builder().ip_protocol("tcp").from_port(5432).to_port(5432).ip_ranges(IpRange::builder().cidr_ip(by_hand.source.to_string()).build()).build();
    client.authorize_security_group_ingress().set_group_id(group.map(str::to_owned)).ip_permissions(permission).send().await?;
    let moved = BTreeSet::from([rule(22, "203.0.113.9/32")?]);
    let changed = topology(&networks, owner, &moved)?;
    let planned = changed.changes(NETWORK, &changed.observe(changed.keys()).await?)?;
    assert_eq!(planned.iter().map(|(_, action)| *action).collect::<Vec<_>>(), [Action::Create, Action::Delete, Action::Delete], "a rule opens before those it replaces close");
    let replaced = changed.reconcile(Some(&wanted), request, SETTLES).await?;
    assert_eq!(admitted(&replaced)?, (&moved, &BTreeSet::from([by_hand])), "rules without a reason close, and another owner's stay");

    let nothing = Topology::new([], BTreeMap::new())?;
    nothing.reconcile(Some(&changed), request, SETTLES).await?;
    assert_eq!(changed.observe(changed.keys()).await?, Observed::default(), "the network leaves with its subnet, firewall and gateway");
    Ok(())
}

#[test]
fn a_network_cut_at_any_write_is_finished_by_the_next_run() -> Result<(), Box<dyn Error>> {
    online(Moto::ec2(cloud()?), async |internet| {
        let networks = Arc::new(connected(&internet.address).await) as Arc<dyn Networks>;
        let wanted = topology(&networks, Uuid::from_u128(4), &BTreeSet::from([rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?]))?;
        let left = async |(): &()| {
            let observed = wanted.observe(wanted.keys()).await?;
            let owned = networks.discover().try_filter(|found| ready(found.owner.is_some())).try_collect::<Vec<_>>().await?;
            Ok((wanted.changes(NETWORK, &observed)?, owned.len()))
        };
        converges(internet, async || Ok(()), async |()| Ok(wanted.reconcile(None, Uuid::new_v4(), SETTLES).await.map(drop)?), left).await
    })
}
