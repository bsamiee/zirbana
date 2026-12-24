use std::collections::BTreeMap;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::builders::IpPermissionBuilder;
use aws_sdk_ec2::types::{AttributeBooleanValue, InternetGateway, IpPermission, IpRange, Ipv6Range, ResourceType, RouteState, RouteTable, SecurityGroup, Subnet};
use futures::TryStreamExt;
use futures::future::join4;
use ipnet::IpNet;
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana_accounts::aws::write_error;
use zirbana_accounts::ec2::{filter, once, owner, owner_tags, selection};
use zirbana_accounts::{Lookup, Observation, Owner, ProviderError, Submission};

use super::routes::{INTERNET, main_table, route_at};
use super::{PROVIDER, Request, done, missing};
use crate::resources::{Firewall, IngressRule, NextHop, Ports, Protocol, Resource};

// --- [TYPES] ---------------------------------------------------------------------------

struct Perimeter {
    gateway: Option<InternetGateway>,
    main: RouteTable,
    group: SecurityGroup,
    private: Vec<Subnet>,
    is_diverted: bool,
}

impl Perimeter {
    fn opens(&self) -> bool {
        let gateway = self.gateway.as_ref().and_then(InternetGateway::internet_gateway_id);
        let route = route_at(&self.main, INTERNET);
        gateway.is_some() && route.is_some_and(|route| route.state() == Some(&RouteState::Active) && route.gateway_id() == gateway)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [PERIMETER]

pub(super) async fn read(client: &Client, request: &Request<'_>, subnets: &BTreeMap<IpNet, &str>) -> Result<Option<Observation<Resource>>, ProviderError> {
    let perimeter = perimeter(client, request.network_id(), subnets).await?;
    let found = group(&perimeter.group, Some(request.owner))?;
    let ready = perimeter.opens() && perimeter.private.is_empty() && !perimeter.is_diverted;
    Ok(Some(Observation { owner: Some(Owner::Request(request.owner)), ready, ..found }))
}

async fn perimeter(client: &Client, network: &str, subnets: &BTreeMap<IpNet, &str>) -> Result<Perimeter, ProviderError> {
    let within = || vec![filter("vpc-id", network)];
    let groups = within().into_iter().chain([filter("group-name", "default")]).collect::<Vec<_>>();
    let gateways = vec![filter("attachment.vpc-id", network)];
    let (gateways, tables) = (super::internet_gateways(client, Some(gateways)).try_collect::<Vec<_>>(), super::route_tables(client, Some(within())).try_collect::<Vec<_>>());
    let (groups, held) = (super::security_groups(client, Some(groups)).try_collect::<Vec<_>>(), super::subnets(client, Some(within())).try_collect::<Vec<_>>());
    let (gateways, tables, groups, held) = join4(gateways, tables, groups, held).await;
    let tables = tables?;
    let wanted = |id: &str| subnets.is_empty() || subnets.values().any(|subnet| *subnet == id);
    let foreign = tables.iter().filter(|table| owner(table.tags()).is_none() && route_at(table, INTERNET).is_none());
    Ok(Perimeter {
        gateway: PROVIDER.unique(Lookup::Id(network), gateways?)?,
        main: main_table(&tables).cloned().ok_or_else(|| missing(network))?,
        group: groups?.into_iter().next().ok_or_else(|| missing(network))?,
        private: held?.into_iter().filter(|subnet| subnet.map_public_ip_on_launch() != Some(true) && subnet.subnet_id().is_some_and(wanted)).collect(),
        is_diverted: foreign.flat_map(RouteTable::associations).filter_map(|association| association.subnet_id()).any(wanted),
    })
}

pub(super) async fn put(client: &Client, request: &Request<'_>, subnets: &BTreeMap<IpNet, &str>) -> Result<Submission, ProviderError> {
    let network = request.network_id();
    let perimeter = perimeter(client, network, subnets).await?;
    (!perimeter.is_diverted).ok_or_else(|| PROVIDER.refuse(network, "a subnet's own route table has no path to the internet"))?;
    let gateway = match perimeter.gateway.as_ref().map(|gateway| gateway.internet_gateway_id()) {
        Some(attached) => attached.ok_or_else(|| missing(network))?.to_owned(),
        None => attach_internet_gateway(client, network, request.owner).await?,
    };
    if !perimeter.opens() {
        let held = route_at(&perimeter.main, INTERNET);
        held.is_none_or(|route| route.state() == Some(&RouteState::Blackhole)).ok_or_else(|| PROVIDER.refuse(network, "the main route table has a different internet path"))?;
        let table = perimeter.main.route_table_id().ok_or_else(|| missing(network))?;
        super::routes::write(client, table, INTERNET, &NextHop::InternetGateway(gateway), held.is_some()).await?;
    }
    for subnet in perimeter.private {
        let enabled = AttributeBooleanValue::builder().value(true).build();
        let assignment = client.modify_subnet_attribute().set_subnet_id(subnet.subnet_id).map_public_ip_on_launch(enabled).send().await;
        assignment.map_err(write_error("assign public addresses in the subnet"))?;
    }
    Ok(Submission { id: perimeter.group.group_id, operation: None })
}

async fn attach_internet_gateway(client: &Client, network: &str, owner: Uuid) -> Result<String, ProviderError> {
    let lookup = Lookup::Owner(owner);
    let detached = super::internet_gateways(client, Some(vec![selection("internet-gateway-id", lookup)])).try_collect::<Vec<_>>().await?.into_iter().filter(|gateway| gateway.attachments().is_empty());
    let gateway = match PROVIDER.unique(lookup, detached)? {
        Some(gateway) => Some(gateway),
        None => {
            let creation = client.create_internet_gateway().tag_specifications(owner_tags(ResourceType::InternetGateway, owner));
            creation.customize().config_override(once()).send().await.map_err(write_error("create the internet gateway"))?.internet_gateway
        }
    };
    let id = gateway.and_then(|gateway| gateway.internet_gateway_id).ok_or_else(|| missing(owner).unconfirmed())?;
    let attachment = client.attach_internet_gateway().internet_gateway_id(&id).vpc_id(network).send().await;
    done(attachment, &["Resource.AlreadyAssociated"], "attach the internet gateway")?;
    Ok(id)
}

pub(super) async fn delete(client: &Client, found: &Observation<Resource>, firewall: &Firewall) -> Result<(), ProviderError> {
    let network = firewall.network.as_deref().unwrap_or_default();
    let gateways = super::internet_gateways(client, Some(vec![filter("attachment.vpc-id", network)])).try_collect::<Vec<_>>().await?;
    for gateway in gateways.into_iter().filter(|gateway| owner(gateway.tags()) == found.owner).filter_map(|gateway| gateway.internet_gateway_id) {
        let detachment = client.detach_internet_gateway().internet_gateway_id(&gateway).vpc_id(network).send().await;
        done(detachment, &["Gateway.NotAttached", "InvalidInternetGatewayID.NotFound"], "detach the internet gateway")?;
        done(client.delete_internet_gateway().internet_gateway_id(&gateway).send().await, &["InvalidInternetGatewayID.NotFound"], "delete the internet gateway")?;
    }
    close(client, &found.identity.id, firewall.ingress.iter().copied()).await
}

// --- [RULES]

pub(super) async fn open(client: &Client, owner: Uuid, group: &str, rule: IngressRule) -> Result<Submission, ProviderError> {
    let request = client.authorize_security_group_ingress().group_id(group).ip_permissions(permission(rule, Some(owner)));
    done(request.send().await, &["InvalidPermission.Duplicate"], "authorize the ingress rule")?;
    Ok(Submission::new(group, None))
}

pub(super) async fn close(client: &Client, group: &str, rules: impl IntoIterator<Item = IngressRule>) -> Result<(), ProviderError> {
    let permissions = rules.into_iter().map(|rule| permission(rule, None)).collect_vec();
    if permissions.is_empty() {
        return Ok(());
    }
    let request = client.revoke_security_group_ingress().group_id(group).set_ip_permissions(Some(permissions));
    done(request.send().await, &["InvalidPermission.NotFound"], "revoke the ingress rule")
}

pub(super) fn group(native: &SecurityGroup, asked: Option<Uuid>) -> Result<Observation<Resource>, ProviderError> {
    let id = native.group_id().ok_or_else(|| missing("a security group"))?;
    let rules = native.ip_permissions().iter().flat_map(|permission| rules(permission, id)).collect_vec();
    let owner = asked.or_else(|| rules.iter().find_map(|(owner, _)| *owner));
    let firewall = Firewall::new(native.vpc_id().map(str::to_owned), rules.into_iter().map(|(held, rule)| (held.is_some() && held == owner, rule)));
    Ok(Observation::new(id, id, owner.map(Owner::Request), true, firewall.into()))
}

fn rules(native: &IpPermission, group: &str) -> Vec<(Option<Uuid>, Result<IngressRule, String>)> {
    let name = native.ip_protocol().unwrap_or_default();
    let port = |port: Option<i32>, open| port.map_or(Some(open), |port| if port < 0 { Some(open) } else { port.try_into().ok() });
    let protocol = if name == "-1" { Some(Protocol::Any) } else { name.parse().ok() };
    let ports = port(native.from_port(), Ports::ALL.first).zip(port(native.to_port(), Ports::ALL.last)).map(|(first, last)| Ports { first, last });
    let ports = if matches!(protocol, Some(Protocol::Icmp | Protocol::Any)) { Some(Ports::ALL) } else { ports };
    let text = |source: &str| format!("{name} {}-{} from {source}", native.from_port().unwrap_or(-1), native.to_port().unwrap_or(-1));
    let ipv4 = native.ip_ranges().iter().map(|range| (range.cidr_ip(), range.description()));
    let ipv6 = native.ipv6_ranges().iter().map(|range| (range.cidr_ipv6(), range.description()));
    let ranges = ipv4.chain(ipv6).map(|(source, description)| {
        let source = source.unwrap_or_default();
        let rule = protocol.zip(ports).zip(source.parse().ok()).map(|((protocol, ports), source)| IngressRule { protocol, ports, source });
        (description.and_then(|held| held.parse().ok()), rule.ok_or_else(|| text(source)))
    });
    let lists = native.prefix_list_ids().iter().filter_map(|list| list.prefix_list_id());
    let groups = native.user_id_group_pairs().iter().filter_map(|pair| pair.group_id()).filter(|held| *held != group);
    ranges.chain(lists.chain(groups).map(|source| (None, Err(text(source))))).collect()
}

fn permission(IngressRule { protocol, ports, source }: IngressRule, owner: Option<Uuid>) -> IpPermission {
    let native = match protocol {
        Protocol::Any => IpPermission::builder().ip_protocol("-1"),
        Protocol::Icmp => IpPermission::builder().ip_protocol("icmp").from_port(-1).to_port(-1),
        Protocol::Tcp | Protocol::Udp => IpPermission::builder().ip_protocol(protocol.to_string()).from_port(ports.first.into()).to_port(ports.last.into()),
    };
    let description = owner.map(|owner| owner.to_string());
    match source {
        IpNet::V4(range) => Either::Left(IpRange::builder().cidr_ip(range.to_string()).set_description(description).build()),
        IpNet::V6(range) => Either::Right(Ipv6Range::builder().cidr_ipv6(range.to_string()).set_description(description).build()),
    }
    .either_with(native, IpPermissionBuilder::ip_ranges, IpPermissionBuilder::ipv6_ranges)
    .build()
}
