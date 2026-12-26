use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    AttributeBooleanValue, InternetGateway, IpPermission, IpRange, Ipv6Range, NetworkAcl, NetworkAclEntry, ResourceType, RouteState, RouteTable, RuleAction, SecurityGroup, Subnet,
};
use futures::future::{OptionFuture, join5};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{self, Native, filter, owner_tags};
use zirbana_accounts::{Discovery, MutationBatch, Observation, Operation, Owner, ProviderError, Refusal, Supplier, present};

use super::routes::{destination, is_associated, is_exit, is_internet, is_main, route_at, write};
use super::{PROVIDER, held_ranges, missing};
use crate::resources::{Firewall, FirewallRequest, INTERNET, IngressRule, NativeRule, NextHop, Ports, Protocol};

// --- [TYPES] ---------------------------------------------------------------------------

struct VpcFirewall {
    id: String,
    tables: Vec<RouteTable>,
    subnets: Vec<Subnet>,
    gateways: Vec<InternetGateway>,
    acls: Vec<NetworkAcl>,
    network: String,
    group: SecurityGroup,
}

impl VpcFirewall {
    fn attached(&self) -> Option<&InternetGateway> { self.gateways.iter().find(|gateway| !gateway.attachments().is_empty()) }

    fn acl(&self, subnet: &Subnet) -> Option<&NetworkAcl> { self.acls.iter().find(|acl| acl.associations().iter().any(|held| held.subnet_id() == subnet.subnet_id())) }

    fn internet_route_table(&self, subnet: &str, internet: IpNet) -> Option<&RouteTable> {
        let own = self.tables.iter().find(|table| is_associated(table, subnet));
        let is_diverted = |table: &&RouteTable| ec2::owner(table.tags()).is_some() && route_at(table, internet).is_some_and(|route| !is_internet(route));
        own.filter(|table| !is_diverted(table)).or_else(|| self.tables.iter().find(|table| is_main(table)))
    }

    fn covers(&self, subnet: &Subnet, prefix: IpNet, private: &BTreeSet<IpNet>) -> bool {
        let route = || route_at(self.internet_route_table(subnet.subnet_id()?, internet(prefix))?, internet(prefix));
        public_ip_assignment_change(subnet, private).is_none() && (private.contains(&prefix) || route().is_some_and(is_exit))
    }

    fn observe(&self, asked: Option<(Uuid, &FirewallRequest<'_>)>) -> Observation<Firewall> {
        let (asked, wanted) = asked.unzip();
        let (private, stated) = wanted.map_or(const { (&BTreeSet::new(), &BTreeSet::new()) }, |wanted| (&wanted.private, &wanted.ingress));
        let rules = self.group.ip_permissions().iter().flat_map(|permission| rules(permission, &self.id)).collect_vec();
        let gateways = self.gateways.iter().filter(|gateway| asked.is_some() || !gateway.attachments().is_empty()).filter_map(marked);
        let owner = gateways.chain(rules.iter().filter(|rule| rule.traffic.is_some()).filter_map(|rule| rule.mark)).find(|mark| asked.is_none_or(|asked| asked == *mark));
        let ranges = self.subnets.iter().flat_map(|subnet| held_ranges(subnet).map(move |range| (subnet, range))).collect_vec();
        let subnets = ranges.iter().filter(|(subnet, range)| self.covers(subnet, *range, private)).map(|(_, range)| *range).collect();
        let is_public = |range: &IpNet| wanted.is_none_or(|wanted| wanted.subnets.contains_key(range) && !private.contains(range));
        let guards = ranges.iter().filter(|(_, range)| is_public(range)).filter_map(|(subnet, range)| Some((self.acl(subnet)?, range.addr().is_ipv4())));
        let denied = guards.unique_by(|(acl, is_ipv4)| (acl.network_acl_id(), *is_ipv4)).flat_map(|(acl, is_ipv4)| denials(acl, is_ipv4));
        let firewall = Firewall::new(owner, Some(subnets), rules.into_iter().chain(denied), stated.iter().map(|rule| (*rule, 0)));
        let refused = wanted.and_then(|wanted| self.missing_internet_routes(wanted).err()).map(|refused| refused.to_string());
        Observation { failure: refused.or_else(|| firewall.obstacle(stated)), ..Observation::new(&self.network, &self.id, owner.map(Owner::Request), true, firewall) }
    }

    fn missing_internet_routes(&self, wanted: &FirewallRequest<'_>) -> Result<BTreeMap<(IpNet, Option<&str>), &RouteTable>, ProviderError> {
        let public = wanted.subnets.iter().filter(|(prefix, _)| !wanted.private.contains(*prefix));
        let exits = public.map(|(prefix, subnet)| {
            let internet = internet(*prefix);
            let table = self.internet_route_table(subnet, internet).ok_or_else(|| missing(&self.network))?;
            let route = route_at(table, internet);
            let is_led = route.is_some_and(is_exit);
            let is_open = is_led || is_managed(table) && route.is_none_or(|route| is_internet(route) || is_main(table) && route.state() == Some(&RouteState::Blackhole));
            is_open.ok_or_else(|| PROVIDER.refuse(subnet, Refusal::State("its route table belongs to another owner and leads nowhere, or elsewhere than to the internet gateway")))?;
            Ok((!is_led).then_some(((internet, table.route_table_id()), table)))
        });
        exits.filter_map(Result::transpose).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Account {
    fn list(&self) -> Discovery<'_, Firewall> {
        self.discover(|config| {
            let read = stream::once(async move { vpc_firewalls(&Client::new(&config), None).await });
            read.map_ok(|held| stream::iter(held).map(|boundary| Ok::<_, ProviderError>(boundary.observe(None)))).try_flatten().boxed()
        })
    }

    async fn recover(&self, wanted: &FirewallRequest<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        Ok(vpc_firewalls(&Client::new(self.config()), Some(wanted.network)).await?.first().map(|boundary| boundary.observe(Some((owner, wanted)))))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &FirewallRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (owner, client) = (PROVIDER.owner(found)?, &self.writer(&found.location));
        let boundary = vpc_firewalls(&Client::new(&self.at(&found.location)), Some(wanted.network)).await?.pop().ok_or_else(|| missing(wanted.network))?;
        let (held, exits) = (boundary.observe(Some((owner, wanted))).observed, boundary.missing_internet_routes(wanted)?);
        let opened = permissions(&held.opens(wanted), Some(owner)).map(async |rules| {
            let request = client.authorize_security_group_ingress().group_id(&boundary.id).set_ip_permissions(Some(rules));
            request.send().await.map(|_| None).map_err(write_error("authorize the ingress rules"))
        });
        let declared = boundary.subnets.iter().filter(|subnet| wanted.subnets.values().any(|id| subnet.subnet_id() == Some(*id)));
        let changed = declared.filter_map(|subnet| {
            let assigned = AttributeBooleanValue::builder().value(public_ip_assignment_change(subnet, &wanted.private)?).build();
            let request = client.modify_subnet_attribute().set_subnet_id(subnet.subnet_id.clone()).map_public_ip_on_launch(assigned);
            Some(async { request.send().await.map(|_| None).map_err(write_error("assign public addresses in the subnet")) }.boxed())
        });
        let added_routes = (!exits.is_empty()).then(|| configure_internet_routes(client, &boundary, &exits, owner).boxed());
        let sent = MutationBatch::default().then(opened).await?.then(changed.chain(added_routes)).await?;
        sent.then([revoke(client, &boundary.id, &held.closes(wanted))]).await.map(|sent| sent.operation)
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = &self.writer(&found.location);
        let firewalls = vpc_firewalls(&Client::new(&self.at(&found.location)), Some(&found.identity.id)).await?;
        let Some(boundary) = firewalls.first() else { return Ok(None) };
        (boundary.id == found.identity.immutable).ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::Replaced))?;
        let owner = PROVIDER.owner(found)?;
        let gateways = boundary.gateways.iter().filter(|gateway| marked(gateway) == Some(owner));
        let current = boundary.group.ip_permissions().iter().flat_map(|permission| rules(permission, &boundary.id));
        let ingress = current.filter(|rule| rule.mark == Some(owner)).flat_map(|rule| rule.traffic.into_iter().flatten()).collect();
        let sent = MutationBatch::default().then(gateways.map(|gateway| detach(client, boundary, gateway)).collect_vec()).await?;
        sent.then([revoke(client, &boundary.id, &ingress)]).await.map(|sent| sent.operation)
    }
}

async fn vpc_firewalls(client: &Client, network: Option<&str>) -> Result<Vec<VpcFirewall>, ProviderError> {
    let within = || network.map(|network| vec![filter("vpc-id", network)]);
    let named = within().into_iter().flatten().chain([filter("group-name", "default")]).collect();
    let (groups, tables) = (SecurityGroup::list(client, Some(named)).try_collect::<Vec<_>>(), RouteTable::list(client, within()).try_collect::<Vec<_>>());
    let (subnets, gateways) = (Subnet::list(client, within()).try_collect::<Vec<_>>(), InternetGateway::list(client, None).try_collect::<Vec<_>>());
    let acls = NetworkAcl::list(client, within()).try_collect::<Vec<_>>();
    let (groups, tables, subnets, gateways, acls) = join5(groups, tables, subnets, gateways, acls).await;
    let (tables, subnets, gateways, acls) = (tables?, subnets?, gateways?, acls?);
    let boundary = |group: SecurityGroup| {
        let (inside, id) = (group.vpc_id()?.to_owned(), group.group_id()?.to_owned());
        let is_inside = |vpc: Option<&str>| vpc == Some(&inside);
        Some(VpcFirewall {
            id,
            tables: tables.iter().filter(|table| is_inside(table.vpc_id())).cloned().collect(),
            subnets: subnets.iter().filter(|subnet| is_inside(subnet.vpc_id())).cloned().collect(),
            gateways: gateways.iter().filter(|gateway| gateway.attachments().iter().all(|attachment| is_inside(attachment.vpc_id()))).cloned().collect(),
            acls: acls.iter().filter(|acl| is_inside(acl.vpc_id())).cloned().collect(),
            network: inside,
            group,
        })
    };
    Ok(groups?.into_iter().filter_map(boundary).collect())
}

// --- [INTERNET_GATEWAYS]

async fn configure_internet_routes(client: &Client, boundary: &VpcFirewall, exits: &BTreeMap<(IpNet, Option<&str>), &RouteTable>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
    let held = boundary.attached().or_else(|| boundary.gateways.iter().find(|gateway| marked(gateway) == Some(owner)));
    let gateway = match held {
        Some(gateway) => Some(gateway.clone()),
        None => {
            let creation = client.create_internet_gateway().tag_specifications(owner_tags(ResourceType::InternetGateway, owner));
            creation.send().await.map_err(write_error("create the internet gateway"))?.internet_gateway
        }
    };
    let id = gateway.and_then(|gateway| gateway.internet_gateway_id).ok_or_else(|| missing(&boundary.network).unconfirmed())?;
    let attachment = async { client.attach_internet_gateway().internet_gateway_id(&id).vpc_id(&boundary.network).send().await.map(|_| None).map_err(write_error("attach the internet gateway")) };
    let sent = MutationBatch { is_begun: held.is_none(), operation: None }.then(boundary.attached().is_none().then_some(attachment)).await?;
    let hop = &NextHop::InternetGateway(id);
    sent.then(exits.iter().map(|((internet, _), table)| write(client, table, *internet, Some(hop)))).await.map(|sent| sent.operation)
}

async fn detach(client: &Client, boundary: &VpcFirewall, gateway: &InternetGateway) -> Result<Option<Operation>, ProviderError> {
    let id = gateway.internet_gateway_id().ok_or_else(|| missing(&boundary.network))?;
    let detachment = async { client.detach_internet_gateway().internet_gateway_id(id).vpc_id(&boundary.network).send().await.map(|_| None).map_err(write_error("detach the internet gateway")) };
    let sent = MutationBatch::default().then((!gateway.attachments().is_empty()).then_some(detachment)).await?;
    let routes = boundary.tables.iter().filter(|table| is_managed(table)).flat_map(|table| table.routes().iter().map(move |route| (table, route)));
    let ended = routes.filter(|(_, route)| route.gateway_id() == Some(id)).filter_map(|(table, route)| Some(write(client, table, destination(route)?, None)));
    let sent = sent.then(ended).await?;
    let deletion = async { present(client.delete_internet_gateway().internet_gateway_id(id).send().await.map_err(write_error("delete the internet gateway"))).map(|_| None) };
    sent.then([deletion]).await.map(|sent| sent.operation)
}

fn marked(gateway: &InternetGateway) -> Option<Uuid> { ec2::owner(gateway.tags())?.request() }

fn is_managed(table: &RouteTable) -> bool { is_main(table) || ec2::owner(table.tags()).is_some() }

fn public_ip_assignment_change(subnet: &Subnet, private: &BTreeSet<IpNet>) -> Option<bool> {
    let is_addressed = subnet.cidr_block().and_then(|range| range.parse::<IpNet>().ok()).is_some_and(|range| !private.contains(&range));
    (subnet.map_public_ip_on_launch().unwrap_or_default() != is_addressed).then_some(is_addressed)
}

fn internet(prefix: IpNet) -> IpNet { if prefix.addr().is_ipv4() { INTERNET[0] } else { INTERNET[1] } }

// --- [RULES]

async fn revoke(client: &Client, group: &str, rules: &BTreeSet<IngressRule>) -> Result<Option<Operation>, ProviderError> {
    let closed = permissions(rules, None).map(|rules| client.revoke_security_group_ingress().group_id(group).set_ip_permissions(Some(rules)).send());
    OptionFuture::from(closed).await.transpose().map(|_| None).map_err(write_error("revoke the ingress rules"))
}

fn rules(native: &IpPermission, group: &str) -> Vec<NativeRule> {
    let name = native.ip_protocol().unwrap_or_default();
    let (first, last) = (native.from_port().unwrap_or(-1), native.to_port().unwrap_or(-1));
    let ports = if (first, last) == (-1, -1) { Some(Ports::ALL) } else { first.try_into().ok().zip(last.try_into().ok()).map(|(first, last)| Ports { first, last }) };
    let protocol = ports.and_then(|ports| Protocol::read(name, ports)?.pop());
    let read = |(source, description): (Option<&str>, Option<&str>)| {
        let source = source.unwrap_or_default();
        let range = source.parse::<IpNet>().ok().filter(|range| protocol != Some(Protocol::Icmp) || name == icmp(*range));
        let traffic = protocol.zip(range).map(|(protocol, held)| BTreeSet::from([IngressRule { protocol, source: held }]));
        NativeRule { mark: description.and_then(|held| held.parse().ok()), traffic, text: format!("{name} {first}-{last} from {source}"), .. }
    };
    let ipv4 = native.ip_ranges().iter().map(|range| (range.cidr_ip(), range.description()));
    let ipv6 = native.ipv6_ranges().iter().map(|range| (range.cidr_ipv6(), range.description()));
    let lists = native.prefix_list_ids().iter().map(|list| (list.prefix_list_id(), None));
    let groups = native.user_id_group_pairs().iter().filter(|pair| pair.group_id() != Some(group)).map(|pair| (pair.group_id(), None));
    ipv4.chain(ipv6).chain(lists).chain(groups).map(read).collect()
}

fn permissions(rules: &BTreeSet<IngressRule>, owner: Option<Uuid>) -> Option<Vec<IpPermission>> {
    let native = |rule: &IngressRule| {
        let (name, first, last) = match rule.protocol {
            Protocol::Any => ("-1", -1, -1),
            Protocol::Icmp => (icmp(rule.source), -1, -1),
            Protocol::Tcp(ports) => ("tcp", ports.first.into(), ports.last.into()),
            Protocol::Udp(ports) => ("udp", ports.first.into(), ports.last.into()),
        };
        let (permission, description) = (IpPermission::builder().ip_protocol(name).from_port(first).to_port(last), owner.map(|owner| owner.to_string()));
        match rule.source {
            IpNet::V4(range) => permission.ip_ranges(IpRange::builder().cidr_ip(range.to_string()).set_description(description).build()),
            IpNet::V6(range) => permission.ipv6_ranges(Ipv6Range::builder().cidr_ipv6(range.to_string()).set_description(description).build()),
        }
        .build()
    };
    (!rules.is_empty()).then(|| rules.iter().map(native).collect())
}

fn icmp(source: IpNet) -> &'static str { if source.addr().is_ipv4() { "icmp" } else { "icmpv6" } }

// --- [NETWORK_ACLS]

fn denials(acl: &NetworkAcl, is_ipv4: bool) -> impl Iterator<Item = NativeRule> {
    let id = acl.network_acl_id().unwrap_or_default();
    let denial = |traffic, text| NativeRule { denies: true, list: Some(id.to_owned()), traffic: Some(traffic), text, .. };
    let decided = |is_answer: bool| {
        let entries = acl.entries().iter().filter(|entry| entry.egress() == Some(is_answer) && entry.cidr_block().is_some() == is_ipv4);
        let (admissions, refusals): (Vec<_>, Vec<_>) = entries.partition(|entry| entry.rule_action() == Some(&RuleAction::Allow));
        let effective = refusals.into_iter().filter_map(|refusal| {
            let is_whole = refusal.icmp_type_code().is_none_or(|kind| (kind.r#type(), kind.code()) == (Some(-1), Some(-1)));
            let refused = matched(refusal).filter(|_| is_whole);
            let ahead = admissions.iter().filter(|admission| admission.rule_number() < refusal.rule_number()).filter_map(|admission| matched(admission)).collect_vec();
            let left = refused.into_iter().flat_map(|refused| refused.without(&ahead)).collect::<BTreeSet<_>>();
            let subject = refused.map_or_else(|| format!("protocol {}", refusal.protocol().unwrap_or_default()), |refused| refused.protocol.to_string());
            let range = refusal.cidr_block().or(refusal.ipv6_cidr_block()).unwrap_or_default();
            let text = format!("{id} rule {}: deny {subject} {} {range}", refusal.rule_number().unwrap_or_default(), if is_answer { "to" } else { "from" });
            (refused.is_none() || !left.is_empty()).then(|| denial(left, text))
        });
        effective.collect_vec()
    };
    let ephemeral = Ports { first: 1024, ..Ports::ALL };
    let answers = [(Protocol::Tcp(Ports::ALL), Protocol::Tcp(ephemeral)), (Protocol::Udp(Ports::ALL), Protocol::Udp(ephemeral)), (Protocol::Icmp, Protocol::Icmp)];
    let withheld = decided(true);
    let unanswered = withheld.iter().filter_map(|refusal| {
        let parts = refusal.traffic.iter().flatten().cartesian_product(answers).map(|(part, (asked, protocol))| (part, asked, IngressRule { protocol, ..*part }));
        let met = parts.filter(|(part, _, answer)| answer.meets(part)).collect_vec();
        let closed = met.iter().filter(|(_, _, answer)| answer.denial(withheld.iter()).is_some()).map(|(part, asked, _)| IngressRule { protocol: *asked, ..**part });
        (!met.is_empty()).then(|| denial(closed.collect(), refusal.text.clone()))
    });
    decided(false).into_iter().chain(unanswered.collect_vec())
}

fn matched(entry: &NetworkAclEntry) -> Option<IngressRule> {
    let ports = entry.port_range().map_or(Some(Ports::ALL), |range| Some(Ports { first: range.from()?.try_into().ok()?, last: range.to()?.try_into().ok()? }))?;
    let source = entry.cidr_block().or(entry.ipv6_cidr_block())?.parse().ok()?;
    Some(IngressRule { protocol: Protocol::read(entry.protocol()?, ports)?.pop()?, source })
}
