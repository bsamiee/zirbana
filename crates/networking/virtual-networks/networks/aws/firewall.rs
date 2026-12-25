use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::builders::IpPermissionBuilder;
use aws_sdk_ec2::types::{AttributeBooleanValue, Filter, InternetGateway, IpPermission, IpRange, Ipv6Range, ResourceType, RouteState, RouteTable, SecurityGroup, Subnet};
use futures::{StreamExt, TryStreamExt, future, stream};
use ipnet::IpNet;
use itertools::{Either, Itertools};
use uuid::Uuid;
use zirbana_accounts::aws::{Account, write_error};
use zirbana_accounts::ec2::{Native as _, filter, owner, owner_tags, selection};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, ProviderError, Supplier};

use super::routes::{INTERNET, main_table, route_at, write};
use super::{PROVIDER, missing};
use crate::resources::{Firewall, IngressRule, NextHop, Perimeter, Ports, Protocol};

// --- [TYPES] ---------------------------------------------------------------------------

struct Native {
    group: SecurityGroup,
    main: Option<RouteTable>,
    gateway: Option<InternetGateway>,
    subnets: Vec<(Subnet, bool)>,
    network: String,
}

impl Native {
    fn opens(&self) -> bool {
        let gateway = self.gateway.as_ref().and_then(InternetGateway::internet_gateway_id);
        let route = self.main.as_ref().and_then(|main| route_at(main, INTERNET));
        gateway.is_some() && route.is_some_and(|route| route.state() == Some(&RouteState::Active) && route.gateway_id() == gateway)
    }

    fn observe(&self, asked: Option<Uuid>) -> Result<Observation<Firewall>, ProviderError> {
        let id = self.group.group_id().ok_or_else(|| missing(&self.network))?;
        let rules = self.group.ip_permissions().iter().flat_map(|permission| rules(permission, id)).collect_vec();
        let opener = self.gateway.as_ref().and_then(|gateway| owner(gateway.tags())?.request());
        let owner = asked.or(opener).or_else(|| rules.iter().find_map(|(mark, _)| *mark));
        let open = self.subnets.iter().filter(|(subnet, is_diverted)| !is_diverted && subnet.map_public_ip_on_launch() == Some(true));
        let subnets = self.opens().then(|| open.filter_map(|(subnet, _)| subnet.cidr_block()?.parse().ok()).collect());
        Ok(Observation::new(&self.network, id, owner.map(Owner::Request), true, Firewall::new(owner, subnets, rules)))
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Firewall> for Account {
    fn list(&self) -> Discovery<'_, Firewall> {
        self.discover(|config| {
            stream::once(async move { natives(&Client::new(&config), None).await }).map_ok(|natives| stream::iter(natives).map(|native| native.observe(None))).try_flatten().boxed()
        })
    }

    async fn recover(&self, wanted: &Perimeter<'_>, owner: Uuid) -> Result<Option<Observation<Firewall>>, ProviderError> {
        natives(&Client::new(self.config()), Some(vec![filter("vpc-id", wanted.network)])).await?.first().map(|native| native.observe(Some(owner))).transpose()
    }

    fn marks(&self) -> bool { false }

    async fn apply(&self, found: &Observation<Firewall>, wanted: &Perimeter<'_>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = &self.writer(&found.location);
        let (network, group) = (&found.identity.id, &found.identity.immutable);
        let owner = found.owning_request().ok_or_else(|| PROVIDER.refuse(network, "its rules need an owner"))?;
        if !found.observed.covers(&wanted.subnets) {
            let natives = natives(&Client::new(self.config()), Some(vec![filter("vpc-id", network)])).await?;
            cover(client, natives.first().ok_or_else(|| missing(network))?, wanted, owner).await?;
        }
        let opened = wanted.open.iter().filter(|rule| !found.observed.admits(rule)).map(|rule| permission(*rule, Some(owner))).collect_vec();
        if !opened.is_empty() {
            let request = client.authorize_security_group_ingress().group_id(group).set_ip_permissions(Some(opened));
            request.send().await.map_err(write_error("authorize the ingress rules"))?;
        }
        close(client, group, wanted.close.intersection(&found.observed.ingress)).await.map(|()| None)
    }

    async fn delete(&self, found: &Observation<Firewall>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let client = &self.writer(&found.location);
        if let Some(owner) = found.owning_request() {
            for gateway in InternetGateway::list(client, Some(vec![selection("internet-gateway-id", Lookup::Owner(owner))])).try_collect::<Vec<_>>().await? {
                for attachment in gateway.attachments() {
                    let detachment = client.detach_internet_gateway().set_internet_gateway_id(gateway.internet_gateway_id.clone()).set_vpc_id(attachment.vpc_id.clone());
                    detachment.send().await.map_err(write_error("detach the internet gateway"))?;
                }
                client.delete_internet_gateway().set_internet_gateway_id(gateway.internet_gateway_id).send().await.map_err(write_error("delete the internet gateway"))?;
            }
        }
        close(client, &found.identity.immutable, &found.observed.ingress).await.map(|()| None)
    }
}

async fn natives(client: &Client, filters: Option<Vec<Filter>>) -> Result<Vec<Native>, ProviderError> {
    let named = filters.iter().flatten().cloned().chain([filter("group-name", "default")]).collect();
    let (groups, tables) = (SecurityGroup::list(client, Some(named)).try_collect::<Vec<_>>(), RouteTable::list(client, filters.clone()).try_collect::<Vec<_>>());
    let (subnets, gateways) = (Subnet::list(client, filters).try_collect::<Vec<_>>(), InternetGateway::list(client, None).try_collect::<Vec<_>>());
    let (groups, tables, subnets, gateways) = future::join4(groups, tables, subnets, gateways).await;
    let (tables, subnets, gateways) = (tables?, subnets?, gateways?);
    let native = |group: SecurityGroup| {
        let network = group.vpc_id()?.to_owned();
        let tables = tables.iter().filter(|table| table.vpc_id() == Some(&network)).cloned().collect_vec();
        let closed = tables.iter().filter(|table| owner(table.tags()).is_none() && route_at(table, INTERNET).is_none());
        let diverted = closed.flat_map(RouteTable::associations).filter_map(|association| association.subnet_id()).collect_vec();
        let held = subnets.iter().filter(|subnet| subnet.vpc_id() == Some(&network));
        Some(Native {
            group,
            main: main_table(&tables).cloned(),
            gateway: gateways.iter().find(|gateway| gateway.attachments().iter().any(|attachment| attachment.vpc_id() == Some(&network))).cloned(),
            subnets: held.map(|subnet| (subnet.clone(), subnet.subnet_id().is_some_and(|id| diverted.contains(&id)))).collect(),
            network,
        })
    };
    Ok(groups?.into_iter().filter_map(native).collect())
}

async fn cover(client: &Client, held: &Native, wanted: &Perimeter<'_>, owner: Uuid) -> Result<(), ProviderError> {
    let network = held.network.as_str();
    let private = held.subnets.iter().filter(|(subnet, is_diverted)| {
        let is_wanted = subnet.subnet_id().is_some_and(|id| wanted.subnets.values().any(|wanted| *wanted == id));
        is_wanted && (*is_diverted || subnet.map_public_ip_on_launch() != Some(true))
    });
    let private = private.collect_vec();
    private.iter().all(|(_, is_diverted)| !is_diverted).ok_or_else(|| PROVIDER.refuse(network, "a subnet's own route table has no path to the internet"))?;
    let gateway = match held.gateway.as_ref().map(InternetGateway::internet_gateway_id) {
        Some(attached) => attached.ok_or_else(|| missing(network))?.to_owned(),
        None => attach_internet_gateway(client, network, owner).await?,
    };
    if !held.opens() {
        let main = held.main.as_ref().ok_or_else(|| missing(network))?;
        let route = route_at(main, INTERNET);
        route.is_none_or(|route| route.state() == Some(&RouteState::Blackhole)).ok_or_else(|| PROVIDER.refuse(network, "the main route table has a different internet path"))?;
        write(client, main.route_table_id().ok_or_else(|| missing(network))?, INTERNET, &NextHop::InternetGateway(gateway), route.is_some()).await?;
    }
    for (subnet, _) in private {
        let enabled = AttributeBooleanValue::builder().value(true).build();
        let assignment = client.modify_subnet_attribute().set_subnet_id(subnet.subnet_id.clone()).map_public_ip_on_launch(enabled).send().await;
        assignment.map_err(write_error("assign public addresses in the subnet"))?;
    }
    Ok(())
}

async fn attach_internet_gateway(client: &Client, network: &str, owner: Uuid) -> Result<String, ProviderError> {
    let lookup = Lookup::Owner(owner);
    let detached = InternetGateway::list(client, Some(vec![selection("internet-gateway-id", lookup)])).try_collect::<Vec<_>>().await?.into_iter().filter(|gateway| gateway.attachments().is_empty());
    let gateway = match PROVIDER.unique(lookup, detached)? {
        Some(gateway) => Some(gateway),
        None => {
            let creation = client.create_internet_gateway().tag_specifications(owner_tags(ResourceType::InternetGateway, owner));
            creation.send().await.map_err(write_error("create the internet gateway"))?.internet_gateway
        }
    };
    let id = gateway.and_then(|gateway| gateway.internet_gateway_id).ok_or_else(|| missing(owner).unconfirmed())?;
    client.attach_internet_gateway().internet_gateway_id(&id).vpc_id(network).send().await.map(|_| id).map_err(write_error("attach the internet gateway"))
}

async fn close(client: &Client, group: &str, rules: impl IntoIterator<Item = &IngressRule>) -> Result<(), ProviderError> {
    let permissions = rules.into_iter().map(|rule| permission(*rule, None)).collect_vec();
    if permissions.is_empty() {
        return Ok(());
    }
    client.revoke_security_group_ingress().group_id(group).set_ip_permissions(Some(permissions)).send().await.map(drop).map_err(write_error("revoke the ingress rules"))
}

fn rules(native: &IpPermission, group: &str) -> Vec<(Option<Uuid>, Result<IngressRule, String>)> {
    let name = native.ip_protocol().unwrap_or_default();
    let (first, last) = (native.from_port().unwrap_or(-1), native.to_port().unwrap_or(-1));
    let protocol = if name == "-1" { Some(Protocol::Any) } else { name.parse().ok() };
    let ports = match protocol {
        Some(Protocol::Any) => Some(Ports::ALL),
        _ if first < 0 && last < 0 => Some(Ports::ALL),
        Some(Protocol::Icmp) => None,
        _ => first.try_into().ok().zip(last.try_into().ok()).map(|(first, last)| Ports { first, last }),
    };
    let text = |source: &str| format!("{name} {first}-{last} from {source}");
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
