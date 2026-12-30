use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    AttributeBooleanValue, Filter, InternetGateway, IpPermission, IpRange, Ipv6Range, NetworkAcl, NetworkAclEntry, ResourceType, RuleAction, SecurityGroup, SecurityGroupRule, Subnet,
};
use futures::future::{OptionFuture, join4};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::ec2::{self, Native, filter, owner_tags};
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, MutationBatch, Observation, Operation, Owner, Ownership, ProviderError, Refusal, Supplier, present};

use super::{PROVIDER, held_ranges, missing};
use crate::resources::{Firewall, FirewallRequest, IngressRule, NativeRule, Ports, Protocol, Verdict};

// --- [TYPES] ---------------------------------------------------------------------------

struct VpcFirewall {
    network: String,
    id: String,
    subnets: Vec<Subnet>,
    gateways: Vec<InternetGateway>,
    acls: Vec<NetworkAcl>,
    rules: Vec<SecurityGroupRule>,
}

impl VpcFirewall {
    fn attached(&self) -> Option<&InternetGateway> { self.gateways.iter().find(|gateway| !gateway.attachments().is_empty()) }

    fn acl(&self, subnet: &Subnet) -> Option<&NetworkAcl> { self.acls.iter().find(|acl| acl.associations().iter().any(|held| held.subnet_id() == subnet.subnet_id())) }

    fn covers(&self, subnet: &Subnet, prefix: IpNet, private: &BTreeSet<IpNet>) -> bool {
        public_ip_assignment_change(subnet, private).is_none() && (private.contains(&prefix) || self.attached().is_some())
    }

    fn observe(&self, asked: Option<(Uuid, &FirewallRequest<'_>)>) -> Observation<Firewall> {
        let (asked, wanted) = asked.unzip();
        let (private, stated) = wanted.map_or(const { (&BTreeSet::new(), &BTreeSet::new()) }, |wanted| (&wanted.private, &wanted.ingress));
        let is_internal = |native: &SecurityGroupRule| native.referenced_group_info().is_some_and(|group| group.group_id() == Some(&self.id));
        let rules = self.rules.iter().filter(|native| !is_internal(native)).map(rule).collect_vec();
        let gateways = self.gateways.iter().filter(|gateway| asked.is_some() || !gateway.attachments().is_empty()).filter_map(marked);
        let owner = gateways.chain(rules.iter().filter(|rule| rule.traffic.is_some()).filter_map(|rule| rule.mark)).find(|mark| asked.is_none_or(|asked| asked == *mark));
        let ranges = self.subnets.iter().flat_map(|subnet| held_ranges(subnet).map(move |range| (subnet, range))).collect_vec();
        let subnets = ranges.iter().filter(|(subnet, range)| self.covers(subnet, *range, private)).map(|(_, range)| *range).collect();
        let is_public = |range: &IpNet| wanted.is_none_or(|wanted| wanted.subnets.contains_key(range) && !private.contains(range));
        let guards = ranges.iter().filter(|(_, range)| is_public(range)).filter_map(|(subnet, range)| Some((self.acl(subnet)?, range.addr().is_ipv4())));
        let denied = guards.unique_by(|(acl, is_ipv4)| (acl.network_acl_id(), *is_ipv4)).flat_map(|(acl, is_ipv4)| denials(acl, is_ipv4));
        let internet_gateway = self.attached().and_then(|gateway| gateway.internet_gateway_id.clone());
        let firewall = Firewall { internet_gateway, subnets: Some(subnets), ..Firewall::read(owner, rules.into_iter().chain(denied), stated, |_| Some(0)) };
        Observation { failure: firewall.obstacle(stated), ..Observation::new(&self.network, &self.id, owner.map(Owner::Request), true, firewall) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Account {
    fn guarantees(&self) -> Guarantees { Guarantees { ownership: Ownership::ReadOnly, idempotency: Idempotency::Name } }

    fn list(&self) -> Discovery<'_, Firewall> {
        self.discover(|config| {
            let read = stream::once(async move { vpc_firewalls(&Client::new(&config), None).await });
            read.map_ok(|held| stream::iter(held).map(|boundary| Ok::<_, ProviderError>(boundary.observe(None)))).try_flatten().boxed()
        })
    }

    async fn find_order(&self, wanted: &FirewallRequest<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        Ok(vpc_firewalls(&Client::new(self.config()), Some(wanted.network)).await?.first().map(|boundary| boundary.observe(Some((owner, wanted)))))
    }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &FirewallRequest<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let (owner, client) = (wanted.owner, &self.writer(&found.location));
        let boundary = vpc_firewalls(&Client::new(&self.at(&found.location)), Some(wanted.network)).await?.pop().ok_or_else(|| missing(wanted.network))?;
        let held = boundary.observe(Some((owner, wanted))).observed;
        let (opens, closes) = (held.opens(wanted), held.closes(wanted));
        let opened = (!opens.is_empty()).then(async || {
            let request = client.authorize_security_group_ingress().group_id(&boundary.id).set_ip_permissions(Some(opens.iter().map(permission).collect()));
            let request = request.tag_specifications(owner_tags(ResourceType::SecurityGroupRule, owner));
            request.send().await.map(|_| None).map_err(write_error("authorize the ingress rules"))
        });
        let declared = boundary.subnets.iter().filter(|subnet| wanted.subnets.values().any(|id| subnet.subnet_id() == Some(*id)));
        let changed = declared.filter_map(|subnet| {
            let assigned = AttributeBooleanValue::builder().value(public_ip_assignment_change(subnet, &wanted.private)?).build();
            let request = client.modify_subnet_attribute().set_subnet_id(subnet.subnet_id.clone()).map_public_ip_on_launch(assigned);
            Some(async { request.send().await.map(|_| None).map_err(write_error("assign public addresses in the subnet")) }.boxed())
        });
        let gateway = (wanted.internet && boundary.attached().is_none()).then(|| attach(client, &boundary, owner).boxed());
        let sent = MutationBatch::default().then(opened).await?.then(changed.chain(gateway)).await?;
        sent.then([revoke(client, &boundary, owner, |rule| rule.traffic.iter().flatten().any(|traffic| closes.contains(traffic)))]).await.map(|sent| sent.operation)
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = &self.writer(&found.location);
        let firewalls = vpc_firewalls(&Client::new(&self.at(&found.location)), Some(&found.identity.id)).await?;
        let Some(boundary) = firewalls.first() else { return Ok(None) };
        (boundary.id == found.identity.immutable).ok_or_else(|| PROVIDER.refuse(&found.identity.id, Refusal::Replaced))?;
        let owner = PROVIDER.owner(found)?;
        let gateways = boundary.gateways.iter().filter(|gateway| marked(gateway) == Some(owner));
        let sent = MutationBatch::default().then(gateways.map(|gateway| detach(client, boundary, gateway)).collect_vec()).await?;
        sent.then([revoke(client, boundary, owner, |_| true)]).await.map(|sent| sent.operation)
    }
}

async fn vpc_firewalls(client: &Client, network: Option<&str>) -> Result<Vec<VpcFirewall>, ProviderError> {
    let within = || network.map(|network| vec![filter("vpc-id", network)]);
    let named = within().into_iter().flatten().chain([filter("group-name", "default")]).collect();
    let groups = SecurityGroup::list(client, Some(named)).try_collect::<Vec<_>>();
    let (subnets, gateways) = (Subnet::list(client, within()).try_collect::<Vec<_>>(), InternetGateway::list(client, None).try_collect::<Vec<_>>());
    let acls = NetworkAcl::list(client, within()).try_collect::<Vec<_>>();
    let (groups, subnets, gateways, acls) = join4(groups, subnets, gateways, acls).await;
    let (groups, subnets, gateways, acls) = (groups?, subnets?, gateways?, acls?);
    let ids = groups.iter().filter_map(|group| group.group_id.clone()).collect_vec();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let selected = network.map(|_| vec![Filter::builder().name("group-id").set_values(Some(ids)).build()]);
    let ingress = SecurityGroupRule::list(client, selected).try_filter(|rule| ready(rule.is_egress() == Some(false))).try_collect::<Vec<_>>().await?;
    let boundary = |group: SecurityGroup| {
        let network = group.vpc_id()?;
        let is_inside = |vpc: Option<&str>| vpc == Some(network);
        Some(VpcFirewall {
            network: network.to_owned(),
            id: group.group_id()?.to_owned(),
            subnets: subnets.iter().filter(|subnet| is_inside(subnet.vpc_id())).cloned().collect(),
            gateways: gateways.iter().filter(|gateway| gateway.attachments().iter().all(|attachment| is_inside(attachment.vpc_id()))).cloned().collect(),
            acls: acls.iter().filter(|acl| is_inside(acl.vpc_id())).cloned().collect(),
            rules: ingress.iter().filter(|rule| rule.group_id() == group.group_id()).cloned().collect(),
        })
    };
    Ok(groups.into_iter().filter_map(boundary).collect())
}

// --- [INTERNET_GATEWAYS]

async fn attach(client: &Client, boundary: &VpcFirewall, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
    let held = boundary.gateways.iter().find(|gateway| marked(gateway) == Some(owner));
    let gateway = match held {
        Some(gateway) => Some(gateway.clone()),
        None => {
            let creation = client.create_internet_gateway().tag_specifications(owner_tags(ResourceType::InternetGateway, owner));
            creation.send().await.map_err(write_error("create the internet gateway"))?.internet_gateway
        }
    };
    let id = gateway.and_then(|gateway| gateway.internet_gateway_id).ok_or_else(|| missing(&boundary.network).unconfirmed())?;
    let attachment = async { client.attach_internet_gateway().internet_gateway_id(&id).vpc_id(&boundary.network).send().await.map(|_| None).map_err(write_error("attach the internet gateway")) };
    MutationBatch { is_begun: held.is_none(), operation: None }.then([attachment]).await.map(|sent| sent.operation)
}

async fn detach(client: &Client, boundary: &VpcFirewall, gateway: &InternetGateway) -> Result<Option<Operation>, ProviderError> {
    let id = gateway.internet_gateway_id().ok_or_else(|| missing(&boundary.network))?;
    let detachment = async { client.detach_internet_gateway().internet_gateway_id(id).vpc_id(&boundary.network).send().await.map(|_| None).map_err(write_error("detach the internet gateway")) };
    let sent = MutationBatch::default().then((!gateway.attachments().is_empty()).then_some(detachment)).await?;
    let deletion = async { present(client.delete_internet_gateway().internet_gateway_id(id).send().await.map_err(write_error("delete the internet gateway"))).map(|_| None) };
    sent.then([deletion]).await.map(|sent| sent.operation)
}

fn marked(gateway: &InternetGateway) -> Option<Uuid> { ec2::owner(gateway.tags())?.request() }

fn public_ip_assignment_change(subnet: &Subnet, private: &BTreeSet<IpNet>) -> Option<bool> {
    let is_addressed = subnet.cidr_block().and_then(|range| range.parse::<IpNet>().ok()).is_some_and(|range| !private.contains(&range));
    (subnet.map_public_ip_on_launch().unwrap_or_default() != is_addressed).then_some(is_addressed)
}

// --- [RULES]

async fn revoke(client: &Client, boundary: &VpcFirewall, owner: Uuid, is_closed: impl Fn(&NativeRule) -> bool) -> Result<Option<Operation>, ProviderError> {
    let own = boundary.rules.iter().filter_map(|native| Some((native.security_group_rule_id()?, rule(native)))).filter(|(_, rule)| rule.mark == Some(owner) && is_closed(rule));
    let closed = own.map(|(id, _)| id.to_owned()).collect_vec();
    let sent = (!closed.is_empty()).then(|| client.revoke_security_group_ingress().group_id(&boundary.id).set_security_group_rule_ids(Some(closed)).send());
    OptionFuture::from(sent).await.transpose().map(|_| None).map_err(write_error("revoke the ingress rules"))
}

fn rule(native: &SecurityGroupRule) -> NativeRule {
    let name = native.ip_protocol().unwrap_or_default();
    let (first, last) = (native.from_port().unwrap_or(-1), native.to_port().unwrap_or(-1));
    let ports = if (first, last) == (-1, -1) { Some(Ports::ALL) } else { first.try_into().ok().zip(last.try_into().ok()).and_then(|(first, last)| Ports::new(first, last).ok()) };
    let protocol = ports.and_then(|ports| Protocol::read(name, ports)?.pop());
    let group = native.referenced_group_info().and_then(|group| group.group_id());
    let source = native.cidr_ipv4().or(native.cidr_ipv6()).or(native.prefix_list_id()).or(group).unwrap_or_default();
    let range = source.parse::<IpNet>().ok().filter(|range| protocol != Some(Protocol::Icmp) || name == icmp(*range));
    let traffic = protocol.zip(range).map(|(protocol, source)| BTreeSet::from([IngressRule { protocol, source }]));
    NativeRule { mark: ec2::owner(native.tags()).and_then(|owner| owner.request()), traffic, text: format!("{name} {first}-{last} from {source}"), .. }
}

fn permission(rule: &IngressRule) -> IpPermission {
    let (name, first, last) = match rule.protocol {
        Protocol::Any => ("-1", -1, -1),
        Protocol::Icmp => (icmp(rule.source), -1, -1),
        Protocol::Tcp(ports) => ("tcp", ports.first().into(), ports.last().into()),
        Protocol::Udp(ports) => ("udp", ports.first().into(), ports.last().into()),
    };
    let permission = IpPermission::builder().ip_protocol(name).from_port(first).to_port(last);
    match rule.source {
        IpNet::V4(range) => permission.ip_ranges(IpRange::builder().cidr_ip(range.to_string()).build()),
        IpNet::V6(range) => permission.ipv6_ranges(Ipv6Range::builder().cidr_ipv6(range.to_string()).build()),
    }
    .build()
}

fn icmp(source: IpNet) -> &'static str { if source.addr().is_ipv4() { "icmp" } else { "icmpv6" } }

// --- [NETWORK_ACLS]

fn denials(acl: &NetworkAcl, is_ipv4: bool) -> impl Iterator<Item = NativeRule> {
    let decided = |is_answer: bool| {
        let entries = acl.entries().iter().filter(|entry| entry.egress() == Some(is_answer) && entry.cidr_block().is_some() == is_ipv4).sorted_by_key(|entry| entry.rule_number());
        NativeRule::evaluated([entries.map(|entry| entry_rule(acl, entry))]).filter(|rule| rule.verdict == Verdict::Deny).collect_vec()
    };
    let ephemeral = Ports::from(1024..);
    let answers = [(Protocol::Tcp(Ports::ALL), Protocol::Tcp(ephemeral)), (Protocol::Udp(Ports::ALL), Protocol::Udp(ephemeral)), (Protocol::Icmp, Protocol::Icmp)];
    let withheld = decided(true);
    let unanswered = withheld.iter().filter_map(|refusal| {
        let parts = refusal.traffic.iter().flatten().cartesian_product(answers).map(|(part, (opened, protocol))| (part, opened, IngressRule { protocol, ..*part }));
        let met = parts.filter(|(part, _, answer)| answer.meets(part)).collect_vec();
        let closed = met.iter().filter(|(_, _, answer)| answer.denial(&withheld).is_some()).map(|(part, opened, _)| IngressRule { protocol: *opened, ..**part });
        (!met.is_empty()).then(|| NativeRule { traffic: Some(closed.collect()), ..refusal.clone() })
    });
    decided(false).into_iter().chain(unanswered.collect_vec())
}

fn entry_rule(acl: &NetworkAcl, entry: &NetworkAclEntry) -> NativeRule {
    let id = acl.network_acl_id().unwrap_or_default();
    let ports = entry.port_range().map_or(Some(Ports::ALL), |range| Ports::new(range.from()?.try_into().ok()?, range.to()?.try_into().ok()?).ok());
    let range = entry.cidr_block().or(entry.ipv6_cidr_block()).unwrap_or_default();
    let protocol = ports.zip(entry.protocol()).and_then(|(ports, name)| Protocol::read(name, ports)?.pop());
    let is_whole = entry.icmp_type_code().is_none_or(|kind| (kind.r#type(), kind.code()) == (Some(-1), Some(-1)));
    let traffic = protocol.zip(range.parse().ok()).filter(|_| is_whole).map(|(protocol, source)| IngressRule { protocol, source });
    let subject = protocol.map_or_else(|| format!("protocol {}", entry.protocol().unwrap_or_default()), |protocol| protocol.to_string());
    let (verdict, action) = if entry.rule_action() == Some(&RuleAction::Allow) { (Verdict::Allow, "allow") } else { (Verdict::Deny, "deny") };
    let direction = if entry.egress() == Some(true) { "to" } else { "from" };
    let text = format!("{id} rule {}: {action} {subject} {direction} {range}", entry.rule_number().unwrap_or_default());
    NativeRule { verdict, list: Some(id.to_owned()), traffic: Some(traffic.into_iter().collect()), text, .. }
}
