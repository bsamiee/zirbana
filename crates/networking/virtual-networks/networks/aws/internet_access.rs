use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use aws_sdk_ec2::types::{AttributeBooleanValue, InternetGateway, IpPermission, IpRange, Ipv6Range, ResourceType, Route, RouteState, RouteTable, SecurityGroupRule};
use futures::future::join4;
use ipnet::IpNet;
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Operation, ProviderError};

use super::{Networks, PROVIDER, filter, is_owned, missing, owner_tags, refused};
use crate::internet_access::{IngressProvider, IngressRule, InternetAccess};
use crate::networks::{Network, NetworkSpec, prefix_name};

// --- [VALUES] --------------------------------------------------------------------------

const INTERNET: &str = "0.0.0.0/0";

// --- [TYPES] ---------------------------------------------------------------------------

struct Observation {
    gateway: Option<String>,
    routes: Vec<DefaultRoute>,
    group: String,
    rules: Vec<SecurityRule>,
    unassigned: Vec<String>,
}

struct DefaultRoute {
    table: String,
    route: Option<Route>,
    role: RouteTableRole,
}

enum RouteTableRole {
    Main,
    ManagedSubnet,
    OtherSubnet,
}

enum RouteUpdate {
    Create,
    Replace,
}

impl DefaultRoute {
    fn of(table: &RouteTable, role: RouteTableRole, subject: &str) -> Result<Self, ProviderError> {
        let table_id = table.route_table_id().ok_or_else(|| missing(subject))?;
        let route = table.routes().iter().find(|route| route.destination_cidr_block() == Some(INTERNET)).cloned();
        Ok(Self { table: table_id.to_owned(), route, role })
    }

    fn update(&self, gateway: Option<&str>) -> Result<Option<RouteUpdate>, ProviderError> {
        let managed = !matches!(self.role, RouteTableRole::OtherSubnet);
        match &self.route {
            Some(route) if route.state() == Some(&RouteState::Active) && gateway.is_some_and(|id| route.gateway_id() == Some(id)) => Ok(None),
            Some(route) if route.state() == Some(&RouteState::Active) && route.network_interface_id().is_some() && matches!(self.role, RouteTableRole::ManagedSubnet) => Ok(None),
            Some(route) if managed && route.state() == Some(&RouteState::Blackhole) && route.gateway_id().is_some_and(|id| id.starts_with("igw-")) => Ok(Some(RouteUpdate::Replace)),
            None if managed => Ok(Some(RouteUpdate::Create)),
            _ => Err(refused(&self.table, "the route table has a different internet path")),
        }
    }
}

struct SecurityRule {
    managed: bool,
    rule: Option<IngressRule>,
    id: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl IngressProvider for Networks {
    async fn internet_access(&self, network: &Network, spec: &NetworkSpec, owner: &str) -> Result<InternetAccess, ProviderError> {
        let Observation { gateway, routes, rules, unassigned, .. } = self.observe(network, spec, owner).await?;
        let allowed = |managed| rules.iter().filter(|held| held.managed == managed).filter_map(|held| held.rule).collect();
        let ready = gateway.is_some()
            && routes.iter().all(|route| matches!(route.update(gateway.as_deref()), Ok(None)))
            && unassigned.is_empty()
            && rules.iter().all(|held| !held.managed || held.rule.is_some());
        Ok(InternetAccess { ready, ingress: allowed(true), unmanaged: allowed(false) })
    }

    async fn open(&self, network: &Network, spec: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Observation { gateway, routes, group, rules, unassigned } = self.observe(network, spec, owner).await?;
        let changes = routes.iter().filter_map(|route| route.update(gateway.as_deref()).map(|change| change.map(|change| (&route.table, change))).transpose()).collect::<Result<Vec<_>, _>>()?;
        let gateway = match gateway {
            Some(attached) => attached,
            None => self.attach_internet_gateway(network, owner, request).await?,
        };
        for (table, change) in changes {
            match change {
                RouteUpdate::Create =>
                    self.once.create_route().route_table_id(table).destination_cidr_block(INTERNET).gateway_id(&gateway).send().await.map(drop).map_err(write_error("create the internet route")),
                RouteUpdate::Replace =>
                    self.client.replace_route().route_table_id(table).destination_cidr_block(INTERNET).gateway_id(&gateway).send().await.map(drop).map_err(write_error("replace the internet route")),
            }?;
        }
        let allowed = rules.iter().filter_map(|held| held.rule).collect::<BTreeSet<_>>();
        let added = ingress.difference(&allowed).map(|rule| permission(rule, owner)).collect::<Vec<_>>();
        if !added.is_empty() {
            let authorized = self.client.authorize_security_group_ingress().group_id(&group).set_ip_permissions(Some(added)).send().await;
            authorized.map_err(write_error("authorize traffic from the internet"))?;
        }
        let stale = rules.into_iter().filter(|held| held.managed && held.rule.is_none_or(|rule| !ingress.contains(&rule))).filter_map(|held| held.id).collect::<Vec<_>>();
        if !stale.is_empty() {
            let revoked = self.client.revoke_security_group_ingress().group_id(group).set_security_group_rule_ids(Some(stale)).send().await;
            revoked.map_err(write_error("revoke traffic from the internet"))?;
        }
        for subnet in unassigned {
            let enabled = AttributeBooleanValue::builder().value(true).build();
            let assignment = self.client.modify_subnet_attribute().subnet_id(subnet).map_public_ip_on_launch(enabled).send().await;
            assignment.map_err(write_error("assign public addresses in the subnet"))?;
        }
        Ok(None)
    }

    async fn close(&self, network: &Network, owner: &str, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let gateways = self
            .internet_gateways("tag:owner", owner)
            .await?
            .into_iter()
            .filter(|gateway| is_owned(gateway.tags(), owner) && gateway.attachments().iter().all(|attachment| attachment.vpc_id() == Some(&network.id)));
        for gateway in gateways {
            if !gateway.attachments().is_empty() {
                let detached = self.client.detach_internet_gateway().set_internet_gateway_id(gateway.internet_gateway_id.clone()).vpc_id(&network.id).send().await;
                detached.map_err(write_error("detach the internet gateway"))?;
            }
            self.client.delete_internet_gateway().set_internet_gateway_id(gateway.internet_gateway_id).send().await.map_err(write_error("delete the internet gateway"))?;
        }
        Ok(None)
    }
}

impl Networks {
    async fn observe(&self, network: &Network, spec: &NetworkSpec, owner: &str) -> Result<Observation, ProviderError> {
        let within = || filter("vpc-id", &network.id);
        let (gateways, tables, groups, subnets) = join4(
            self.internet_gateways("attachment.vpc-id", &network.id),
            self.route_tables(&network.id),
            async { self.client.describe_security_groups().filters(within()).filters(filter("group-name", "default")).send().await.map_err(read_error("read the default security group")) },
            async { self.client.describe_subnets().filters(within()).into_paginator().items().send().try_collect().await.map_err(read_error("read the network's subnets")) },
        )
        .await;
        let gateway = gateways?.into_iter().at_most_one().map_err(|_| ProviderError::ambiguous(PROVIDER, &network.id))?;
        let gateway = gateway.map(|gateway| gateway.internet_gateway_id.ok_or_else(|| missing(&network.id))).transpose()?;
        let (tables, groups, subnets) = (tables?, groups?, subnets?);
        let main = tables.iter().find(|table| table.associations().iter().any(|association| association.main() == Some(true))).ok_or_else(|| missing(&network.id))?;
        let wanted = spec.subnets.iter().map(|prefix| prefix.trunc().to_string()).collect::<BTreeSet<_>>();
        let subnets = subnets
            .iter()
            .filter_map(|subnet| {
                let prefix = subnet.cidr_block()?;
                let id = subnet.subnet_id()?;
                (wanted.is_empty() || wanted.contains(prefix)).then_some((id, subnet))
            })
            .collect::<BTreeMap<_, _>>();
        let attached = tables.iter().filter(|table| table.route_table_id() != main.route_table_id()).filter_map(|table| {
            let members = table.associations().iter().filter_map(|association| association.subnet_id()).collect::<Vec<_>>();
            let member = members.iter().find_map(|subnet| subnets.get(subnet))?;
            let managed = members.len() == 1
                && member.cidr_block().and_then(|block| block.parse().ok()).is_some_and(|subnet| {
                    let expected = prefix_name(owner, subnet);
                    is_owned(member.tags(), &expected) && is_owned(table.tags(), &expected)
                });
            let role = if managed { RouteTableRole::ManagedSubnet } else { RouteTableRole::OtherSubnet };
            Some((table, role))
        });
        let routes = iter::once((main, RouteTableRole::Main)).chain(attached).map(|(table, role)| DefaultRoute::of(table, role, &network.id)).collect::<Result<_, _>>()?;
        let group = groups.security_groups().first().and_then(|group| group.group_id()).ok_or_else(|| missing(&network.id))?;
        let rules = self.client.describe_security_group_rules().filters(filter("group-id", group)).into_paginator().items().send();
        let rules = rules.try_collect().await.map_err(read_error("read the rules of the default security group"))?;
        Ok(Observation {
            gateway,
            routes,
            group: group.to_owned(),
            rules: rules
                .into_iter()
                .filter(|rule| rule.is_egress() == Some(false))
                .map(|rule| SecurityRule { managed: rule.description() == Some(owner), rule: ingress_rule(&rule), id: rule.security_group_rule_id })
                .collect(),
            unassigned: subnets.into_iter().filter(|(_, subnet)| subnet.map_public_ip_on_launch() != Some(true)).map(|(id, _)| id.to_owned()).collect(),
        })
    }

    async fn internet_gateways(&self, name: &str, value: &str) -> Result<Vec<InternetGateway>, ProviderError> {
        self.client.describe_internet_gateways().filters(filter(name, value)).into_paginator().items().send().try_collect().await.map_err(read_error("read internet gateways"))
    }

    async fn attach_internet_gateway(&self, network: &Network, owner: &str, request: Uuid) -> Result<String, ProviderError> {
        let identified = |gateway: &InternetGateway| gateway.internet_gateway_id().map(str::to_owned).ok_or_else(|| missing(owner));
        let found = self.internet_gateways("tag:owner", owner).await?;
        let candidates = || found.iter().filter(|gateway| is_owned(gateway.tags(), owner));
        let attached = candidates().filter(|gateway| gateway.attachments().iter().any(|attachment| attachment.vpc_id() == Some(&network.id)));
        let ambiguous = || ProviderError::ambiguous(PROVIDER, owner);
        if let Some(attached) = attached.at_most_one().map_err(|_| ambiguous())? {
            return identified(attached);
        }
        let gateway = match candidates().filter(|gateway| gateway.attachments().is_empty()).at_most_one().map_err(|_| ambiguous())? {
            Some(created) => identified(created)?,
            None => {
                let created = self.once.create_internet_gateway().tag_specifications(owner_tags(owner, ResourceType::InternetGateway, request)).send().await;
                created.map_err(write_error("create the internet gateway"))?.internet_gateway().ok_or_else(|| missing(owner)).and_then(identified).map_err(ProviderError::unconfirmed)?
            }
        };
        self.client.attach_internet_gateway().internet_gateway_id(&gateway).vpc_id(&network.id).send().await.map_err(write_error("attach the internet gateway"))?;
        Ok(gateway)
    }
}

fn ingress_rule(native: &SecurityGroupRule) -> Option<IngressRule> {
    let port = native.from_port().filter(|port| native.to_port() == Some(*port))?;
    Some(IngressRule { protocol: native.ip_protocol()?.parse().ok()?, port: port.try_into().ok()?, source: native.cidr_ipv4().or(native.cidr_ipv6())?.parse().ok()? })
}

fn permission(IngressRule { protocol, port, source }: &IngressRule, owner: &str) -> IpPermission {
    let permission = IpPermission::builder().ip_protocol(protocol.to_string()).from_port((*port).into()).to_port((*port).into());
    match source {
        IpNet::V4(_) => permission.ip_ranges(IpRange::builder().cidr_ip(source.to_string()).description(owner).build()),
        IpNet::V6(_) => permission.ipv6_ranges(Ipv6Range::builder().cidr_ipv6(source.to_string()).description(owner).build()),
    }
    .build()
}
