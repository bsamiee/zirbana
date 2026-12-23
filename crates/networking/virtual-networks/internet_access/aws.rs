use std::collections::{BTreeMap, BTreeSet};

use aws_sdk_ec2::types::{AttributeBooleanValue, InternetGateway, IpPermission, IpRange, ResourceType, RouteState};
use itertools::Itertools;
use uuid::Uuid;
use zirbana_accounts::ProviderError;
use zirbana_accounts::aws::{read_error, write_error};

use super::Ingress;
use crate::networks::aws::{Networks, filter, missing, once, owner_tags};
use crate::networks::{Network, NetworkSpec};

// --- [VALUES] --------------------------------------------------------------------------

const INTERNET: &str = "0.0.0.0/0";

// --- [TYPES] ---------------------------------------------------------------------------

type Rule = (Option<String>, Option<i32>, Option<i32>, Option<String>);

// --- [OPERATIONS] ----------------------------------------------------------------------

impl Networks {
    pub(super) async fn enable_internet_access(&self, network: &Network, _: &NetworkSpec, ingress: &Ingress, owner: &str, request: Uuid) -> Result<(), ProviderError> {
        let gateway = self.attach_internet_gateway(network, owner, request).await?;
        self.route_to_internet(network, &gateway).await?;
        self.admit(network, ingress, owner).await?;
        self.assign_public_addresses(network).await
    }

    pub(super) async fn disable_internet_access(&self, network: &Network, owner: &str, _: Uuid) -> Result<(), ProviderError> {
        for gateway in self.internet_gateways("tag:owner", owner).await? {
            if gateway.attachments().iter().any(|attachment| attachment.vpc_id() == Some(&network.id)) {
                let detached = self.client.detach_internet_gateway().set_internet_gateway_id(gateway.internet_gateway_id.clone()).vpc_id(&network.id).send().await;
                detached.map_err(write_error("detach the internet gateway"))?;
            }
            self.client.delete_internet_gateway().set_internet_gateway_id(gateway.internet_gateway_id).send().await.map_err(write_error("delete the internet gateway"))?;
        }
        Ok(())
    }

    async fn internet_gateways(&self, name: &str, value: &str) -> Result<Vec<InternetGateway>, ProviderError> {
        self.client.describe_internet_gateways().filters(filter(name, value)).into_paginator().items().send().try_collect().await.map_err(read_error("read internet gateways"))
    }

    async fn attach_internet_gateway(&self, network: &Network, owner: &str, request: Uuid) -> Result<String, ProviderError> {
        let identified = |gateway: InternetGateway| gateway.internet_gateway_id.ok_or_else(|| missing(owner));
        if let Some(attached) = self.internet_gateways("attachment.vpc-id", &network.id).await?.pop() {
            return identified(attached);
        }
        let gateway = match self.internet_gateways("tag:owner", owner).await?.into_iter().find(|gateway| gateway.attachments().is_empty()) {
            Some(created) => identified(created)?,
            None => {
                let created = self.client.create_internet_gateway().tag_specifications(owner_tags(owner, ResourceType::InternetGateway, request)).customize().config_override(once()).send().await;
                created.map_err(write_error("create the internet gateway"))?.internet_gateway.ok_or_else(|| missing(owner)).and_then(identified).map_err(ProviderError::unconfirmed)?
            }
        };
        self.client.attach_internet_gateway().internet_gateway_id(&gateway).vpc_id(&network.id).send().await.map_err(write_error("attach the internet gateway"))?;
        Ok(gateway)
    }

    async fn route_to_internet(&self, network: &Network, gateway: &str) -> Result<(), ProviderError> {
        let main = [filter("vpc-id", &network.id), filter("association.main", "true")];
        let tables = self.client.describe_route_tables().set_filters(Some(main.into())).send().await.map_err(read_error("read the main route table"))?;
        let table = tables.route_tables().first().ok_or_else(|| missing(&network.id))?;
        let (id, held) = (table.route_table_id(), table.routes().iter().find(|route| route.destination_cidr_block() == Some(INTERNET)));
        match held.map(|route| route.state() == Some(&RouteState::Blackhole)) {
            Some(false) => Ok(()),
            Some(true) => {
                let replaced = self.client.replace_route().set_route_table_id(id.map(str::to_owned)).destination_cidr_block(INTERNET).gateway_id(gateway).send().await;
                replaced.map(drop).map_err(write_error("replace the route to the internet"))
            }
            None => {
                let created = self.client.create_route().set_route_table_id(id.map(str::to_owned)).destination_cidr_block(INTERNET).gateway_id(gateway).send().await;
                created.map(drop).map_err(write_error("create the route to the internet"))
            }
        }
    }

    async fn admit(&self, network: &Network, ingress: &Ingress, owner: &str) -> Result<(), ProviderError> {
        let default = [filter("vpc-id", &network.id), filter("group-name", "default")];
        let groups = self.client.describe_security_groups().set_filters(Some(default.into())).send().await.map_err(read_error("read the default security group"))?;
        let group = groups.security_groups().first().and_then(|group| group.group_id()).ok_or_else(|| missing(&network.id))?;
        let held = self.client.describe_security_group_rules().filters(filter("group-id", group)).into_paginator().items().send();
        let held = held.try_collect().await.map_err(read_error("read the rules of the default security group"))?;
        let (managed, unmanaged): (BTreeMap<Rule, _>, BTreeMap<Rule, _>) = held
            .into_iter()
            .filter(|rule| rule.is_egress() == Some(false))
            .map(|rule| ((rule.ip_protocol, rule.from_port, rule.to_port, rule.cidr_ipv4), (rule.description, rule.security_group_rule_id)))
            .partition(|(_, (description, _))| description.as_deref() == Some(owner));
        let ports = ingress.tcp_ports.iter().map(|port| ("tcp", *port)).chain(ingress.udp_ports.iter().map(|port| ("udp", *port)));
        let desired = ports
            .cartesian_product(&ingress.sources)
            .map(|((protocol, port), source)| (Some(protocol.to_owned()), Some(i32::from(port)), Some(i32::from(port)), Some(source.to_string())))
            .collect::<BTreeSet<Rule>>();
        let stale = managed.iter().filter(|(rule, _)| !desired.contains(rule)).filter_map(|(_, (_, id))| id.clone()).collect::<Vec<_>>();
        let added = desired
            .into_iter()
            .filter(|rule| !managed.contains_key(rule) && !unmanaged.contains_key(rule))
            .map(|(protocol, from, to, source)| {
                IpPermission::builder().set_ip_protocol(protocol).set_from_port(from).set_to_port(to).ip_ranges(IpRange::builder().set_cidr_ip(source).description(owner).build()).build()
            })
            .collect::<Vec<_>>();
        if !added.is_empty() {
            let authorized = self.client.authorize_security_group_ingress().group_id(group).set_ip_permissions(Some(added)).send().await;
            authorized.map_err(write_error("admit traffic from the internet"))?;
        }
        if !stale.is_empty() {
            let revoked = self.client.revoke_security_group_ingress().group_id(group).set_security_group_rule_ids(Some(stale)).send().await;
            revoked.map_err(write_error("revoke traffic from the internet"))?;
        }
        Ok(())
    }

    async fn assign_public_addresses(&self, network: &Network) -> Result<(), ProviderError> {
        let subnets = self.client.describe_subnets().filters(filter("vpc-id", &network.id)).into_paginator().items().send().try_collect().await.map_err(read_error("read the network's subnets"))?;
        for subnet in subnets.into_iter().filter(|subnet| subnet.cidr_block().is_some() && subnet.map_public_ip_on_launch() != Some(true)) {
            let enabled = AttributeBooleanValue::builder().value(true).build();
            let changed = self.client.modify_subnet_attribute().set_subnet_id(subnet.subnet_id).map_public_ip_on_launch(enabled).send().await;
            changed.map_err(write_error("assign public addresses in the subnet"))?;
        }
        Ok(())
    }
}
