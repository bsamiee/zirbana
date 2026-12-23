use std::collections::BTreeSet;

use async_trait::async_trait;
use aws_sdk_ec2::types::{AttributeBooleanValue, InternetGateway, IpPermission, IpRange, Ipv6Range, ResourceType, RouteState, SecurityGroupRule};
use futures::future::join4;
use ipnet::IpNet;
use uuid::Uuid;
use zirbana_accounts::aws::{read_error, write_error};
use zirbana_accounts::{Operation, ProviderError};

use super::{Networks, filter, missing, owner_tags};
use crate::internet_access::{IngressProvider, IngressRule, InternetAccess};
use crate::networks::{Network, NetworkSpec};

// --- [VALUES] --------------------------------------------------------------------------

const INTERNET: &str = "0.0.0.0/0";

// --- [TYPES] ---------------------------------------------------------------------------

struct Observation {
    gateway: Option<String>,
    table: String,
    route: Option<RouteState>,
    group: String,
    rules: Vec<Admission>,
    unassigned: Vec<String>,
}

struct Admission {
    managed: bool,
    rule: Option<IngressRule>,
    id: Option<String>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait(?Send)]
impl IngressProvider for Networks {
    async fn internet_access(&self, network: &Network, _: &NetworkSpec, owner: &str) -> Result<InternetAccess, ProviderError> {
        let Observation { gateway, route, rules, unassigned, .. } = self.observe(network, owner).await?;
        let admitted = |managed| rules.iter().filter(|held| held.managed == managed).filter_map(|held| held.rule).collect();
        let ready = gateway.is_some() && route.as_ref().is_some_and(|state| *state != RouteState::Blackhole) && unassigned.is_empty() && rules.iter().all(|held| !held.managed || held.rule.is_some());
        Ok(InternetAccess { ready, ingress: admitted(true), unmanaged: admitted(false) })
    }

    async fn open(&self, network: &Network, _: &NetworkSpec, ingress: &BTreeSet<IngressRule>, owner: &str, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        let Observation { gateway, table, route, group, rules, unassigned } = self.observe(network, owner).await?;
        let gateway = match gateway {
            Some(attached) => attached,
            None => self.attach_internet_gateway(network, owner, request).await?,
        };
        match route {
            None =>
                self.client.create_route().route_table_id(table).destination_cidr_block(INTERNET).gateway_id(gateway).send().await.map(drop).map_err(write_error("create the route to the internet")),
            Some(RouteState::Blackhole) =>
                self.client.replace_route().route_table_id(table).destination_cidr_block(INTERNET).gateway_id(gateway).send().await.map(drop).map_err(write_error("replace the route to the internet")),
            Some(_) => Ok(()),
        }?;
        let admitted = rules.iter().filter_map(|held| held.rule).collect::<BTreeSet<_>>();
        let added = ingress.difference(&admitted).map(|rule| permission(rule, owner)).collect::<Vec<_>>();
        if !added.is_empty() {
            let authorized = self.client.authorize_security_group_ingress().group_id(&group).set_ip_permissions(Some(added)).send().await;
            authorized.map_err(write_error("admit traffic from the internet"))?;
        }
        let stale = rules.into_iter().filter(|held| held.managed && held.rule.is_none_or(|rule| !ingress.contains(&rule))).filter_map(|held| held.id).collect::<Vec<_>>();
        if !stale.is_empty() {
            let revoked = self.client.revoke_security_group_ingress().group_id(group).set_security_group_rule_ids(Some(stale)).send().await;
            revoked.map_err(write_error("revoke traffic from the internet"))?;
        }
        for subnet in unassigned {
            let enabled = AttributeBooleanValue::builder().value(true).build();
            let changed = self.client.modify_subnet_attribute().subnet_id(subnet).map_public_ip_on_launch(enabled).send().await;
            changed.map_err(write_error("assign public addresses in the subnet"))?;
        }
        Ok(None)
    }

    async fn close(&self, network: &Network, owner: &str, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        for gateway in self.internet_gateways("tag:owner", owner).await? {
            if gateway.attachments().iter().any(|attachment| attachment.vpc_id() == Some(&network.id)) {
                let detached = self.client.detach_internet_gateway().set_internet_gateway_id(gateway.internet_gateway_id.clone()).vpc_id(&network.id).send().await;
                detached.map_err(write_error("detach the internet gateway"))?;
            }
            self.client.delete_internet_gateway().set_internet_gateway_id(gateway.internet_gateway_id).send().await.map_err(write_error("delete the internet gateway"))?;
        }
        Ok(None)
    }
}

impl Networks {
    async fn observe(&self, network: &Network, owner: &str) -> Result<Observation, ProviderError> {
        let within = || filter("vpc-id", &network.id);
        let (gateways, tables, groups, subnets) = join4(
            self.internet_gateways("attachment.vpc-id", &network.id),
            async { self.client.describe_route_tables().filters(within()).filters(filter("association.main", "true")).send().await.map_err(read_error("read the main route table")) },
            async { self.client.describe_security_groups().filters(within()).filters(filter("group-name", "default")).send().await.map_err(read_error("read the default security group")) },
            async { self.client.describe_subnets().filters(within()).into_paginator().items().send().try_collect().await.map_err(read_error("read the network's subnets")) },
        )
        .await;
        let (mut gateways, tables, groups, subnets) = (gateways?, tables?, groups?, subnets?);
        let table = tables.route_tables().first().ok_or_else(|| missing(&network.id))?;
        let group = groups.security_groups().first().and_then(|group| group.group_id()).ok_or_else(|| missing(&network.id))?;
        let rules = self.client.describe_security_group_rules().filters(filter("group-id", group)).into_paginator().items().send();
        let rules = rules.try_collect().await.map_err(read_error("read the rules of the default security group"))?;
        Ok(Observation {
            gateway: gateways.pop().and_then(|gateway| gateway.internet_gateway_id),
            table: table.route_table_id().ok_or_else(|| missing(&network.id))?.to_owned(),
            route: table.routes().iter().find(|route| route.destination_cidr_block() == Some(INTERNET)).and_then(|route| route.state().cloned()),
            group: group.to_owned(),
            rules: rules
                .into_iter()
                .filter(|rule| rule.is_egress() == Some(false))
                .map(|rule| Admission { managed: rule.description() == Some(owner), rule: admitted(&rule), id: rule.security_group_rule_id })
                .collect(),
            unassigned: subnets.into_iter().filter(|subnet| subnet.cidr_block().is_some() && subnet.map_public_ip_on_launch() != Some(true)).filter_map(|subnet| subnet.subnet_id).collect(),
        })
    }

    async fn internet_gateways(&self, name: &str, value: &str) -> Result<Vec<InternetGateway>, ProviderError> {
        self.client.describe_internet_gateways().filters(filter(name, value)).into_paginator().items().send().try_collect().await.map_err(read_error("read internet gateways"))
    }

    async fn attach_internet_gateway(&self, network: &Network, owner: &str, request: Uuid) -> Result<String, ProviderError> {
        let identified = |gateway: InternetGateway| gateway.internet_gateway_id.ok_or_else(|| missing(owner));
        let gateway = match self.internet_gateways("tag:owner", owner).await?.into_iter().find(|gateway| gateway.attachments().is_empty()) {
            Some(created) => identified(created)?,
            None => {
                let created = self.once.create_internet_gateway().tag_specifications(owner_tags(owner, ResourceType::InternetGateway, request)).send().await;
                created.map_err(write_error("create the internet gateway"))?.internet_gateway.ok_or_else(|| missing(owner)).and_then(identified).map_err(ProviderError::unconfirmed)?
            }
        };
        self.client.attach_internet_gateway().internet_gateway_id(&gateway).vpc_id(&network.id).send().await.map_err(write_error("attach the internet gateway"))?;
        Ok(gateway)
    }
}

fn admitted(native: &SecurityGroupRule) -> Option<IngressRule> {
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
