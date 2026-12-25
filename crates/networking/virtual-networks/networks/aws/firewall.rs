use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{AttributeBooleanValue, InternetGateway, IpPermission, IpRange, Ipv6Range, ResourceType, RouteState, RouteTable, SecurityGroup, Subnet};
use futures::future::{OptionFuture, join4};
use futures::{FutureExt, StreamExt, TryStreamExt, stream};
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{self, Native as _, filter, owner_tags};
use zirbana_accounts::{Discovery, Location, Observation, Operation, Owner, ProviderError, Refusal, Replay, Scope, Submission, Supplier, present};

use super::routes::{destination, is_associated, is_internet, is_main, route_at, write};
use super::{PROVIDER, held_ranges, missing};
use crate::networks::each;
use crate::resources::{Firewall, INTERNET, IngressRule, NextHop, Perimeter, Ports, Protocol};

// --- [TYPES] ---------------------------------------------------------------------------

struct Boundary {
    id: String,
    tables: Vec<RouteTable>,
    subnets: Vec<Subnet>,
    gateways: Vec<InternetGateway>,
    network: String,
    group: SecurityGroup,
}

impl Boundary {
    fn attached(&self) -> Option<&InternetGateway> { self.gateways.iter().find(|gateway| !gateway.attachments().is_empty()) }

    fn exit(&self, subnet: &str, internet: IpNet) -> Option<&RouteTable> {
        let own = self.tables.iter().find(|table| is_associated(table, subnet));
        let is_diverted = |table: &&RouteTable| ec2::owner(table.tags()).is_some() && route_at(table, internet).is_some_and(|route| !is_internet(route));
        own.filter(|table| !is_diverted(table)).or_else(|| self.tables.iter().find(|table| is_main(table)))
    }

    fn leads(&self, table: &RouteTable, internet: IpNet) -> bool {
        let gateway = self.attached().and_then(InternetGateway::internet_gateway_id);
        gateway.zip(route_at(table, internet)).is_some_and(|(gateway, route)| route.state() == Some(&RouteState::Active) && route.gateway_id() == Some(gateway))
    }

    fn covers(&self, subnet: &Subnet, prefix: IpNet, private: &BTreeSet<IpNet>) -> bool {
        let is_led = || subnet.subnet_id().and_then(|id| self.exit(id, internet(prefix))).is_some_and(|table| self.leads(table, internet(prefix)));
        has_addresses(subnet) == is_addressed(prefix, private) && (private.contains(&prefix) || is_led())
    }

    fn observe(&self, asked: Option<Uuid>, private: &BTreeSet<IpNet>) -> Observation<Firewall> {
        let rules = self.group.ip_permissions().iter().flat_map(|permission| rules(permission, &self.id)).collect_vec();
        let gateways = self.gateways.iter().filter(|gateway| asked.is_some() || !gateway.attachments().is_empty()).filter_map(marked);
        let owner = gateways.chain(rules.iter().filter(|(_, rule)| rule.is_ok()).filter_map(|(mark, _)| *mark)).find(|mark| asked.is_none_or(|asked| asked == *mark));
        let ranges = self.subnets.iter().flat_map(|subnet| held_ranges(subnet).filter_map(|range| range.parse::<IpNet>().ok()).map(move |range| (subnet, range)));
        let subnets = ranges.filter(|(subnet, range)| self.covers(subnet, *range, private)).map(|(_, range)| range);
        Observation::new(&self.network, &self.id, owner.map(Owner::Request), true, Firewall::new(owner, Some(subnets.collect()), rules))
    }

    fn missing_exits(&self, wanted: &Perimeter<'_>) -> Result<Vec<(IpNet, &RouteTable)>, ProviderError> {
        let public = wanted.subnets.iter().filter(|(prefix, _)| !wanted.private.contains(*prefix));
        let exits = public.map(|(prefix, subnet)| {
            let internet = internet(*prefix);
            let table = self.exit(subnet, internet).ok_or_else(|| missing(&self.network))?;
            let is_free = route_at(table, internet).is_none_or(|route| is_internet(route) || is_main(table) && route.state() == Some(&RouteState::Blackhole));
            let is_led = self.leads(table, internet);
            let is_open = is_led || is_free && is_managed(table);
            is_open.ok_or_else(|| PROVIDER.refuse(subnet, Refusal::State("its route table belongs to another owner and leads nowhere, or elsewhere than to the internet gateway")))?;
            Ok((!is_led).then_some((internet, table)))
        });
        exits.filter_map(Result::transpose).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Account {
    fn list(&self) -> Discovery<'_, Firewall> {
        self.discover(|config| {
            let read = stream::once(async move { boundaries(&Client::new(&config), None).await });
            read.map_ok(|held| stream::iter(held).map(|boundary| Ok::<_, ProviderError>(boundary.observe(None, &BTreeSet::new())))).try_flatten().boxed()
        })
    }

    async fn recover(&self, wanted: &Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        Ok(boundaries(&Client::new(self.config()), Some(wanted.network)).await?.first().map(|boundary| boundary.observe(Some(owner), &wanted.private)))
    }

    fn replay(&self) -> Replay { Replay::Mark }

    async fn create(&self, wanted: Perimeter<'_>, owner: Uuid) -> Result<Submission, ProviderError> {
        admit(self, self.location(), &wanted, owner).await.map(|()| Submission::new(wanted.network, None))
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &Perimeter<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(&found.identity.id, "its rules need an owner"))?;
        admit(self, &found.location, wanted, owner).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = &self.writer(&found.location);
        let boundaries = boundaries(&Client::new(&self.at(&found.location)), Some(&found.identity.id)).await?;
        let gateways = boundaries.iter().flat_map(|boundary| boundary.gateways.iter().map(move |gateway| (boundary, gateway)));
        let owned = gateways.filter(|(_, gateway)| marked(gateway).is_some_and(|mark| found.is_owned_by(mark)));
        let is_begun = each(false, owned.map(|(boundary, gateway)| detach(client, boundary, gateway))).await?;
        each(is_begun, [revoke(client, &found.identity.immutable, &found.observed.ingress)]).await.map(|_| None)
    }
}

async fn boundaries(client: &Client, network: Option<&str>) -> Result<Vec<Boundary>, ProviderError> {
    let within = || network.map(|network| vec![filter("vpc-id", network)]);
    let named = within().into_iter().flatten().chain([filter("group-name", "default")]).collect();
    let (groups, tables) = (SecurityGroup::list(client, Some(named)).try_collect::<Vec<_>>(), RouteTable::list(client, within()).try_collect::<Vec<_>>());
    let (subnets, gateways) = (Subnet::list(client, within()).try_collect::<Vec<_>>(), InternetGateway::list(client, None).try_collect::<Vec<_>>());
    let (groups, tables, subnets, gateways) = join4(groups, tables, subnets, gateways).await;
    let (tables, subnets, gateways) = (tables?, subnets?, gateways?);
    let boundary = |group: SecurityGroup| {
        let (inside, id) = (group.vpc_id()?.to_owned(), group.group_id()?.to_owned());
        let is_inside = |vpc: Option<&str>| vpc == Some(&inside);
        Some(Boundary {
            id,
            tables: tables.iter().filter(|table| is_inside(table.vpc_id())).cloned().collect(),
            subnets: subnets.iter().filter(|subnet| is_inside(subnet.vpc_id())).cloned().collect(),
            gateways: gateways.iter().filter(|gateway| gateway.attachments().iter().all(|attachment| is_inside(attachment.vpc_id()))).cloned().collect(),
            network: inside,
            group,
        })
    };
    Ok(groups?.into_iter().filter_map(boundary).collect())
}

async fn admit(account: &Account, location: &Location, wanted: &Perimeter<'_>, owner: Uuid) -> Result<(), ProviderError> {
    let client = &account.writer(location);
    let boundary = boundaries(&Client::new(&account.at(location)), Some(wanted.network)).await?.pop().ok_or_else(|| missing(wanted.network))?;
    let (held, exits) = (boundary.observe(Some(owner), &wanted.private).observed, boundary.missing_exits(wanted)?);
    let opened = permissions(&held.opens(wanted), Some(owner)).map(async |rules| {
        let request = client.authorize_security_group_ingress().group_id(&boundary.id).set_ip_permissions(Some(rules));
        request.send().await.map(drop).map_err(write_error("authorize the ingress rules"))
    });
    let is_begun = each(false, opened).await?;
    let changed = boundary.subnets.iter().filter_map(|subnet| {
        let (prefix, _) = wanted.subnets.iter().find(|(_, id)| subnet.subnet_id() == Some(**id))?;
        let is_addressed = is_addressed(*prefix, &wanted.private);
        let assigned = AttributeBooleanValue::builder().value(is_addressed).build();
        let request = client.modify_subnet_attribute().set_subnet_id(subnet.subnet_id.clone()).map_public_ip_on_launch(assigned);
        (has_addresses(subnet) != is_addressed).then(|| async { request.send().await.map(drop).map_err(write_error("assign public addresses in the subnet")) }.boxed())
    });
    let led = (!exits.is_empty()).then(|| lead(client, &boundary, &exits, owner).boxed());
    let is_begun = each(is_begun, changed.chain(led)).await?;
    each(is_begun, [revoke(client, &boundary.id, &held.closes(wanted))]).await.map(drop)
}

// --- [INTERNET_GATEWAYS]

async fn lead(client: &Client, boundary: &Boundary, exits: &[(IpNet, &RouteTable)], owner: Uuid) -> Result<(), ProviderError> {
    let held = boundary.attached().or_else(|| boundary.gateways.iter().find(|gateway| marked(gateway) == Some(owner)));
    let made = match held {
        Some(gateway) => gateway.internet_gateway_id.clone(),
        None => {
            let creation = client.create_internet_gateway().tag_specifications(owner_tags(ResourceType::InternetGateway, owner));
            ec2::made(creation.send().await.map_err(write_error("create the internet gateway"))?.internet_gateway.and_then(|gateway| gateway.internet_gateway_id), owner)?.id
        }
    };
    let id = made.ok_or_else(|| missing(&boundary.network))?;
    let attachment = async { client.attach_internet_gateway().internet_gateway_id(&id).vpc_id(&boundary.network).send().await.map(drop).map_err(write_error("attach the internet gateway")) };
    let is_begun = each(held.is_none(), boundary.attached().is_none().then_some(attachment)).await?;
    let hop = &NextHop::InternetGateway(id);
    let distinct = exits.iter().unique_by(|(internet, table)| (*internet, table.route_table_id.clone()));
    each(is_begun, distinct.map(|(internet, table)| write(client, table, *internet, Some(hop)))).await.map(drop)
}

async fn detach(client: &Client, boundary: &Boundary, gateway: &InternetGateway) -> Result<(), ProviderError> {
    let id = gateway.internet_gateway_id().ok_or_else(|| missing(&boundary.network))?;
    let detachment = async { client.detach_internet_gateway().internet_gateway_id(id).vpc_id(&boundary.network).send().await.map(drop).map_err(write_error("detach the internet gateway")) };
    let is_begun = each(false, (!gateway.attachments().is_empty()).then_some(detachment)).await?;
    let routes = boundary.tables.iter().filter(|table| is_managed(table)).flat_map(|table| table.routes().iter().map(move |route| (table, route)));
    let ended = routes.filter(|(_, route)| route.gateway_id() == Some(id)).filter_map(|(table, route)| Some(write(client, table, destination(route)?, None)));
    let is_begun = each(is_begun, ended).await?;
    let deletion = async { present(client.delete_internet_gateway().internet_gateway_id(id).send().await.map_err(write_error("delete the internet gateway"))).map(drop) };
    each(is_begun, [deletion]).await.map(drop)
}

fn marked(gateway: &InternetGateway) -> Option<Uuid> { ec2::owner(gateway.tags())?.request() }

fn is_managed(table: &RouteTable) -> bool { is_main(table) || ec2::owner(table.tags()).is_some() }

fn has_addresses(subnet: &Subnet) -> bool { subnet.map_public_ip_on_launch() == Some(true) }

fn is_addressed(prefix: IpNet, private: &BTreeSet<IpNet>) -> bool { matches!(prefix, IpNet::V4(_)) && !private.contains(&prefix) }

fn internet(prefix: IpNet) -> IpNet { if prefix.addr().is_ipv4() { INTERNET[0] } else { INTERNET[1] } }

// --- [RULES]

async fn revoke(client: &Client, group: &str, rules: &BTreeSet<IngressRule>) -> Result<(), ProviderError> {
    let closed = permissions(rules, None).map(|rules| client.revoke_security_group_ingress().group_id(group).set_ip_permissions(Some(rules)).send());
    OptionFuture::from(closed).await.transpose().map(drop).map_err(write_error("revoke the ingress rules"))
}

fn rules(native: &IpPermission, group: &str) -> Vec<(Option<Uuid>, Result<Option<IngressRule>, String>)> {
    let name = native.ip_protocol().unwrap_or_default();
    let (first, last) = (native.from_port().unwrap_or(-1), native.to_port().unwrap_or(-1));
    let ports = if (first, last) == (-1, -1) { Some(Ports::ALL) } else { first.try_into().ok().zip(last.try_into().ok()).map(|(first, last)| Ports { first, last }) };
    let protocol = ports.and_then(|ports| Protocol::read(name, ports)?.into_iter().exactly_one().ok());
    let text = |source: &str| format!("{name} {first}-{last} from {source}");
    let rule = |source: &str| {
        let range = source.parse::<IpNet>().ok()?;
        protocol.filter(|protocol| *protocol != Protocol::Icmp || name == icmp(range)).map(|protocol| IngressRule { protocol, source: range })
    };
    let ipv4 = native.ip_ranges().iter().map(|range| (range.cidr_ip(), range.description()));
    let ipv6 = native.ipv6_ranges().iter().map(|range| (range.cidr_ipv6(), range.description()));
    let ranges = ipv4.chain(ipv6).map(|(source, description)| {
        let source = source.unwrap_or_default();
        (description.and_then(|held| held.parse().ok()), rule(source).map(Some).ok_or_else(|| text(source)))
    });
    let lists = native.prefix_list_ids().iter().filter_map(|list| list.prefix_list_id());
    let groups = native.user_id_group_pairs().iter().filter_map(|pair| pair.group_id()).filter(|held| *held != group);
    ranges.chain(lists.chain(groups).map(|source| (None, Err(text(source))))).collect()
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
