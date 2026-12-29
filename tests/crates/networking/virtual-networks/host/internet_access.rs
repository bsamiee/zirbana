use core::{error::Error, future::ready};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use aws_sdk_ec2::types::{IpPermission, IpRange, PortRange, RouteTable, RuleAction};
use futures::TryStreamExt;
use uuid::Uuid;
use zirbana_accounts::{Provider, ProviderError};
use zirbana_accounts_tests::{Moto, converges, online};
use zirbana_docker_tests::Service;
use zirbana_virtual_networks::resources::{IngressRule, Ports, Protocol};
use zirbana_virtual_networks::topology::{NetworkSpec, Observed, Part, ResourceKey, Source, SubnetSpec};
use zirbana_virtual_networks::{Networks, Topology};

use super::{RECONCILE_TIMEOUT, ec2::account_at};

// --- [FIXTURES] ------------------------------------------------------------------------

const NETWORK: &str = "shop";

fn rule(port: u16, source: &str) -> Result<IngressRule, ipnet::AddrParseError> { Ok(IngressRule { protocol: Protocol::Tcp(port.into()), source: source.parse()? }) }

fn topology(networks: &Arc<dyn Networks>, owner: Uuid, ingress: &BTreeSet<IngressRule>) -> Result<Topology, Box<dyn Error>> {
    let subnet = SubnetSpec { location: Some("us-west-2a".to_owned()), ..SubnetSpec::default() };
    let spec = NetworkSpec {
        owner,
        source: Source::Create,
        prefixes: BTreeSet::from(["10.20.0.0/16".parse()?]),
        ipv6: false,
        subnets: BTreeMap::from([("10.20.1.0/24".parse()?, subnet)]),
        peers: BTreeSet::new(),
        ingress: Some(ingress.clone()),
    };
    Ok(Topology::new([(NETWORK.to_owned(), Arc::clone(networks), spec)], BTreeMap::new())?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn ingress_leaves_the_main_route_table_to_undeclared_subnets() -> Result<(), Box<dyn Error>> {
    online(Moto::ec2(Service::moto()?.url()), async |internet| {
        let account = account_at(&internet.address).await;
        let (client, networks) = (aws_sdk_ec2::Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
        let declared = topology(&networks, Uuid::from_u128(4), &BTreeSet::from([rule(443, "0.0.0.0/0")?]))?;
        let observed = declared.reconcile(None, RECONCILE_TIMEOUT).await?;
        let vpc = observed.values().find(|found| found.observed.try_as_network_ref().is_some()).ok_or("missing network")?;
        let subnet = observed.values().find(|found| found.observed.try_as_subnet_ref().is_some()).ok_or("missing subnet")?;
        let tables = client.describe_route_tables().send().await?;
        let local = tables.route_tables().iter().filter(|table| table.vpc_id() == Some(vpc.identity.id.as_str()));
        let public = local.filter(|table| table.routes().iter().any(|route| route.destination_cidr_block() == Some("0.0.0.0/0")));
        let users = public.flat_map(RouteTable::associations).map(|association| association.subnet_id()).collect::<Vec<_>>();
        assert_eq!(users, [Some(subnet.identity.id.as_str())], "only the declared subnet gets a route to the internet");
        Ok(())
    })
}

#[test]
fn ports_narrow_and_close_across_a_cut_at_any_write_and_those_of_others_stay() -> Result<(), Box<dyn Error>> {
    online(Moto::ec2(Service::moto()?.url()), async |internet| {
        let account = account_at(&internet.address).await;
        let (client, networks) = (aws_sdk_ec2::Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
        let (owner, by_hand) = (Uuid::from_u128(4), rule(5432, "198.51.100.0/24")?);
        let within = BTreeSet::from([rule(22, "203.0.113.7/32")?]);
        let wide = topology(&networks, owner, &BTreeSet::from([rule(22, "203.0.113.0/24")?, rule(443, "0.0.0.0/0")?]))?;
        let (narrow, nothing) = (topology(&networks, owner, &within)?, Topology::new([], BTreeMap::new())?);
        let opened = async || {
            let network = wide.reconcile(None, RECONCILE_TIMEOUT).await?.remove(&ResourceKey { part: Part::Network, network: NETWORK.to_owned() }).ok_or("the network is missing")?;
            let groups = client.describe_security_groups().send().await?;
            let group = groups.security_groups().iter().find(|group| group.vpc_id() == Some(&network.identity.id)).and_then(|group| group.group_id());
            let permission = IpPermission::builder().ip_protocol("tcp").from_port(5432).to_port(5432).ip_ranges(IpRange::builder().cidr_ip(by_hand.source.to_string()).build()).build();
            Ok(client.authorize_security_group_ingress().set_group_id(group.map(str::to_owned)).ip_permissions(permission).send().await.map(drop)?)
        };
        let admitted = async |(): &()| {
            let observed = narrow.observe(narrow.keys()).await?;
            let firewall = observed.values().find_map(|found| found.observed.try_as_firewall_ref()).ok_or("the network has no firewall")?;
            assert_eq!((&firewall.ingress, &firewall.unmanaged), (&within, &BTreeSet::from([by_hand])), "ports nobody states any more close, and another owner's stay");
            Ok(())
        };
        converges(internet, opened, async |()| Ok(narrow.reconcile(Some(&wide), RECONCILE_TIMEOUT).await.map(drop)?), admitted).await?;
        nothing.reconcile(Some(&narrow), RECONCILE_TIMEOUT).await?;
        assert_eq!(narrow.observe(narrow.keys()).await?, Observed::default(), "the network leaves with its subnet, firewall and gateway");
        Ok(())
    })
}

#[test]
fn a_network_cut_at_any_write_is_finished_by_the_next_run() -> Result<(), Box<dyn Error>> {
    online(Moto::ec2(Service::moto()?.url()), async |internet| {
        let networks = Arc::new(account_at(&internet.address).await) as Arc<dyn Networks>;
        let wanted = topology(&networks, Uuid::from_u128(4), &BTreeSet::from([rule(22, "203.0.113.7/32")?, rule(443, "0.0.0.0/0")?]))?;
        let left = async |(): &()| {
            let observed = wanted.observe(wanted.keys()).await?;
            let owned = networks.discover().try_filter(|found| ready(found.owner.is_some())).try_collect::<Vec<_>>().await?;
            Ok((wanted.changes(NETWORK, &observed)?, owned.len()))
        };
        converges(internet, async || Ok(()), async |()| Ok(wanted.reconcile(None, RECONCILE_TIMEOUT).await.map(drop)?), left).await
    })
}

#[test]
fn aws_tells_a_rule_that_a_network_acl_denies() -> Result<(), Box<dyn Error>> {
    online(Moto::ec2(Service::moto()?.url()), async |internet| {
        let account = account_at(&internet.address).await;
        let (client, networks) = (aws_sdk_ec2::Client::new(account.config()), Arc::new(account) as Arc<dyn Networks>);
        let ssh = rule(22, "203.0.113.7/32")?;
        let declared = topology(&networks, Uuid::from_u128(4), &BTreeSet::from([ssh]))?;
        let key = |part| ResourceKey { part, network: NETWORK.to_owned() };
        let network = declared.reconcile(None, RECONCILE_TIMEOUT).await?.remove(&key(Part::Network)).ok_or("the network is missing")?.identity.id;
        let acls = client.describe_network_acls().send().await?;
        let acl = acls.network_acls().iter().find(|acl| acl.vpc_id() == Some(&network)).and_then(|acl| acl.network_acl_id()).ok_or("the network has no ACL")?;
        let (port, answers) = (Ports::from(22), Ports::from(1024..));
        for (number, is_answer, ports, range, is_told, is_admitted) in [
            (90, false, port, "203.0.113.0/24", true, false),
            (90, true, answers, "0.0.0.0/0", true, false),
            (90, true, Ports::new(1024, 32767)?, "0.0.0.0/0", true, true),
            (90, false, port, "203.0.113.8/32", true, true),
            (110, false, port, "0.0.0.0/0", false, true),
        ] {
            let denied = PortRange::builder().from(ports.first().into()).to(ports.last().into()).build();
            let denial = client.create_network_acl_entry().network_acl_id(acl).rule_number(number).egress(is_answer).protocol("6").rule_action(RuleAction::Deny);
            denial.port_range(denied).cidr_block(range).send().await?;
            let text = format!("{acl} rule {number}: deny tcp {ports} {} {range}", if is_answer { "to" } else { "from" });
            let found = declared.observe(declared.keys()).await?.remove(&key(Part::Firewall)).ok_or("the network has no firewall")?;
            let firewall = found.observed.try_as_firewall().ok_or("the firewall reads as something else")?;
            let blocked = (!is_admitted).then(|| (ssh, text.clone()));
            let failure = (!is_admitted).then(|| format!("{ssh} is closed by `{text}`"));
            let told = is_told.then_some(text);
            assert_eq!(
                (firewall.admits(&ssh), firewall.blocked, firewall.undecoded, found.failure),
                (is_admitted, blocked.into_iter().collect(), told.into_iter().collect(), failure),
                "rule {number} denies {ports} of {range}, for answers: {is_answer}"
            );
            internet.written();
            let is_settled = match declared.reconcile(None, RECONCILE_TIMEOUT).await {
                Ok(_) => true,
                Err(ProviderError::Sdk { provider: Provider::Aws, operation: "provide a network resource", .. }) => false,
                Err(other) => return Err(other.into()),
            };
            assert_eq!((is_settled, internet.written()), (is_admitted, 0), "a run writes nothing, and refuses what rule {number} shuts out: {ports} of {range}, for answers: {is_answer}");
            client.delete_network_acl_entry().network_acl_id(acl).rule_number(number).egress(is_answer).send().await?;
        }
        Ok(())
    })
}
