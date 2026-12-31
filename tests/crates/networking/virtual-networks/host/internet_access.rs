use std::collections::BTreeSet;
use std::io::ErrorKind;

use aws_sdk_ec2::types::{IpPermission, IpRange, PortRange, RouteTable, RuleAction};
use zirbana_accounts::Refusal;
use zirbana_accounts_tests::{Outcome, converges};
use zirbana_virtual_networks::resources::Ports;
use zirbana_virtual_networks::topology::{NetworkSpec, Observed, Part, Topology};

use super::{WITHIN, ZONE, in_zone, moto, on_aws};
use crate::fixtures::{key, opening, rule, spec, topology, with_subnet};

// --- [FIXTURES] ------------------------------------------------------------------------

const SUBNET: &str = "10.20.1.0/24";

fn shop() -> Outcome<NetworkSpec> { with_subnet(&spec("10.20.0.0/16", &[])?, SUBNET, in_zone(ZONE)) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn ports_narrow_and_close_across_a_cut_at_any_write_and_those_of_others_stay() -> Outcome {
    on_aws(moto()?, async |internet, client, networks| {
        let (shop, by_hand, ssh) = (shop()?, rule(5432, "198.51.100.0/24")?, rule(22, "203.0.113.7/32")?);
        let wide = topology(networks, [("shop", opening(&shop, &[rule(22, "203.0.113.0/24")?, rule(443, "0.0.0.0/0")?]))])?;
        let narrow = topology(networks, [("shop", opening(&shop, &[ssh]))])?;
        let opened = async || {
            let network = wide.reconcile(None, WITHIN).await?.remove(&key(Part::Network)).ok_or("the network is missing")?.identity.id;
            let groups = client.describe_security_groups().send().await?;
            let group = groups.security_groups().iter().find(|group| group.vpc_id() == Some(&network)).and_then(|group| group.group_id());
            let permission = |port: u16, range: IpRange| IpPermission::builder().ip_protocol("tcp").from_port(port.into()).to_port(port.into()).ip_ranges(range).build();
            let described = permission(443, IpRange::builder().cidr_ip("0.0.0.0/0").description("the web shop").build());
            client.update_security_group_rule_descriptions_ingress().set_group_id(group.map(str::to_owned)).ip_permissions(described).send().await?;
            let added = permission(5432, IpRange::builder().cidr_ip(by_hand.source.to_string()).build());
            Ok(client.authorize_security_group_ingress().set_group_id(group.map(str::to_owned)).ip_permissions(added).send().await.map(drop)?)
        };
        let admitted = async |(): &()| {
            let observed = narrow.observe(narrow.keys()).await?;
            let firewall = observed.get(&key(Part::Firewall)).and_then(|found| found.observed.try_as_firewall_ref()).ok_or("the network has no firewall")?;
            assert_eq!(
                (&firewall.ingress, &firewall.unmanaged),
                (&BTreeSet::from([ssh]), &BTreeSet::from([by_hand])),
                "ports nobody declares any more close, also under another description, and another owner's stay"
            );
            let id = |part: Part| observed.get(&key(part)).map(|found| found.identity.id.as_str());
            let (network, subnet) = (id(Part::Network), id(Part::Subnet(SUBNET.parse()?)));
            let tables = client.describe_route_tables().send().await?;
            let local = tables.route_tables().iter().filter(|table| table.vpc_id() == network);
            let public = local.filter(|table| table.routes().iter().any(|route| route.destination_cidr_block() == Some("0.0.0.0/0")));
            let users = public.flat_map(RouteTable::associations).map(|association| association.subnet_id()).collect::<Vec<_>>();
            assert_eq!((users, subnet.is_some()), (vec![subnet], true), "the main route table leads no undeclared subnet to the internet");
            Ok(())
        };
        converges(internet, opened, async |()| Ok(narrow.reconcile(Some(&wide), WITHIN).await.map(drop)?), admitted).await?;
        Topology::default().reconcile(Some(&narrow), WITHIN).await?;
        assert_eq!(narrow.observe(narrow.keys()).await?, Observed::default(), "the network leaves with its subnet, firewall and gateway");
        Ok(())
    })
}

#[test]
fn aws_tells_a_rule_that_a_network_acl_denies() -> Outcome {
    on_aws(moto()?, async |internet, client, networks| {
        let ssh = rule(22, "203.0.113.7/32")?;
        let declared = topology(networks, [("shop", opening(&shop()?, &[ssh]))])?;
        let network = declared.reconcile(None, WITHIN).await?.remove(&key(Part::Network)).ok_or("the network is missing")?.identity.id;
        let acls = client.describe_network_acls().send().await?;
        let acl = acls.network_acls().iter().find(|acl| acl.vpc_id() == Some(&network)).and_then(|acl| acl.network_acl_id()).ok_or("the network has no ACL")?;
        let (port, answers) = (Ports::from(22), Ports::from(1024..));
        for (number, direction, ports, range, is_told, is_admitted) in [
            (90, "from", port, "203.0.113.0/24", true, false),
            (90, "to", answers, "0.0.0.0/0", true, false),
            (90, "to", Ports::new(1024, 32767)?, "0.0.0.0/0", true, true),
            (90, "from", port, "203.0.113.8/32", true, true),
            (110, "from", port, "0.0.0.0/0", false, true),
        ] {
            let text = format!("{acl} rule {number}: deny tcp {ports} {direction} {range}");
            let denied = PortRange::builder().from(ports.first().into()).to(ports.last().into()).build();
            let denial = client.create_network_acl_entry().network_acl_id(acl).rule_number(number).egress(direction == "to").protocol("6").rule_action(RuleAction::Deny);
            denial.port_range(denied).cidr_block(range).send().await?;
            let found = declared.observe(declared.keys()).await?.remove(&key(Part::Firewall)).ok_or("the network has no firewall")?;
            let firewall = found.observed.try_as_firewall().ok_or("the firewall reads as something else")?;
            let (blocked, told) = ((!is_admitted).then(|| (ssh, text.clone())), is_told.then(|| text.clone()));
            assert_eq!((firewall.admits(&ssh), firewall.blocked, firewall.undecoded), (is_admitted, blocked.into_iter().collect(), told.into_iter().collect()), "{text}");
            internet.written();
            let refused = declared.reconcile(None, WITHIN).await.err().map(|error| error.refusal().map(Refusal::kind));
            let want = (!is_admitted).then_some(Some(ErrorKind::ResourceBusy));
            assert_eq!((refused, internet.written()), (want, 0), "a run writes nothing, and refuses what is shut out by {text}");
            client.delete_network_acl_entry().network_acl_id(acl).rule_number(number).egress(direction == "to").send().await?;
        }
        Ok(())
    })
}
