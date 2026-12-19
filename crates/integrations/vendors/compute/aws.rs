use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::collections::BTreeMap;

use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    InstanceIpv6Address, InstanceNetworkInterface, InstanceNetworkInterfaceAssociation, InstancePrivateIpAddress, InstanceStateName, IpSource, Ipv6AddressAttribute, Reservation,
};
use aws_types::SdkConfig;
use futures::future::{self, OptionFuture};
use ipnet::Ipv6Net;
use itertools::{Either, Itertools};
use zirbana_document::aws::Ec2;

use super::Instance;
use crate::capacity::{Hardware, aws};
use crate::{Provider, VendorsError, sdk};

// --- [OPERATIONS] -----------------------------------------------------------------------

pub(super) async fn observe(spec: &Ec2, id: &str, config: SdkConfig) -> Result<Instance, VendorsError> {
    let provider = Provider::Aws;
    let region = config.region().ok_or_else(|| sdk(provider, "read the EC2 client region")("no AWS region resolved"))?.as_ref().to_owned();
    let client = Client::new(&config);
    let response = client.describe_instances().instance_ids(id).send().await.map_err(sdk(provider, "describe the EC2 instance"))?;
    let found = response
        .reservations()
        .iter()
        .flat_map(Reservation::instances)
        .filter(|instance| instance.instance_id() == Some(id))
        .exactly_one()
        .map_err(|_| sdk(provider, "identify the EC2 instance")(format!("AWS did not return exactly one instance with ID {id}")))?;
    let missing = |field| sdk(provider, "read EC2 instance details")(format!("{id} has no {field}"));
    let instance_id = found.instance_id().ok_or_else(|| missing("instance ID"))?;
    let status = found.state().and_then(|state| state.name()).ok_or_else(|| missing("state"))?;
    let size = found.instance_type().ok_or_else(|| missing("instance type"))?;
    let placement = found.placement();
    let zone_id = placement.and_then(|place| place.availability_zone_id());
    let zone_name = placement.and_then(|place| place.availability_zone());
    let zone = zone_id.or(zone_name);
    let () = match spec.zone.as_deref() {
        Some(wanted) if zone_id != Some(wanted) && zone_name != Some(wanted) =>
            Err(sdk(provider, "match the EC2 instance's Availability Zone")(format!("{id} is in {}, expected {wanted}", zone.unwrap_or("an unreported zone")))),
        _ => Ok(()),
    }?;
    let nics = found.network_interfaces();
    let secondary = nics.iter().flat_map(InstanceNetworkInterface::private_ip_addresses);
    let association = nics.iter().filter_map(|nic| nic.association()).chain(secondary.clone().filter_map(InstancePrivateIpAddress::association));
    let public_ipv4 = found.public_ip_address().into_iter().chain(association.filter_map(InstanceNetworkInterfaceAssociation::public_ip));
    let private_ipv4 = found.private_ip_address().into_iter().chain(nics.iter().filter_map(|nic| nic.private_ip_address())).chain(secondary.filter_map(InstancePrivateIpAddress::private_ip_address));
    let parse = |ip: &str| ip.parse::<Ipv4Addr>().map(IpAddr::V4);
    let ipv4 = public_ipv4
        .map(Either::Left)
        .chain(private_ipv4.map(Either::Right))
        .map(|ip| ip.map_either(parse, parse).factor_err())
        .collect::<Result<Vec<_>, _>>()
        .map_err(sdk(provider, "decode an EC2 IPv4 address"))?;
    let ipv6 = found
        .ipv6_address()
        .map(|ip| (found.subnet_id(), ip))
        .into_iter()
        .chain(nics.iter().flat_map(|nic| nic.ipv6_addresses().iter().filter_map(InstanceIpv6Address::ipv6_address).map(move |ip| (nic.subnet_id(), ip))))
        .map(|(subnet, ip)| {
            let subnet = subnet.ok_or_else(|| missing("subnet ID for an IPv6 address"))?;
            let ip = ip.parse::<Ipv6Addr>().map_err(sdk(provider, "decode an EC2 IPv6 address"))?;
            Ok::<_, VendorsError>((subnet, ip))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let subnets = OptionFuture::from(
        (!ipv6.is_empty())
            .then(|| client.describe_subnets().set_subnet_ids(Some(ipv6.iter().map(|(subnet, _)| (*subnet).to_owned()).unique().collect())).into_paginator().items().send().try_collect()),
    );
    let (subnets, specification) = future::join(subnets, aws::specification(&client, size, &region)).await;
    let subnets = subnets.transpose().map_err(sdk(provider, "read the EC2 IPv6 subnets"))?.unwrap_or_default();
    let hardware = specification.as_ref().map_or_else(Hardware::unread, aws::hardware);
    let cpus = found
        .cpu_options()
        .and_then(|options| {
            let cores = u32::try_from(options.core_count()?).ok()?;
            let threads = u32::try_from(options.threads_per_core()?).ok()?;
            cores.checked_mul(threads).filter(|&cpus| cpus > 0)
        })
        .or(hardware.vcpus);
    let prefixes = subnets
        .iter()
        .filter_map(|subnet| {
            let blocks = subnet.ipv6_cidr_block_association_set().iter().filter_map(|block| {
                let cidr = block.ipv6_cidr_block()?.parse::<Ipv6Net>().ok()?;
                Some((cidr, block.ipv6_address_attribute(), block.ip_source()))
            });
            Some((subnet.subnet_id()?, blocks.collect::<Vec<_>>()))
        })
        .collect::<BTreeMap<_, _>>();
    let ipv6 = ipv6
        .into_iter()
        .map(|(subnet, ip)| {
            let (_, attribute, source) = prefixes
                .get(subnet)
                .into_iter()
                .flatten()
                .find(|(cidr, _, _)| cidr.contains(&ip))
                .ok_or_else(|| sdk(provider, "match the EC2 IPv6 address to its subnet")(format!("{ip} was not in a reported CIDR for {subnet}")))?;
            match (attribute, source) {
                (Some(Ipv6AddressAttribute::Public), _) | (None, Some(IpSource::Amazon | IpSource::Byoip)) => Ok(Either::Left(IpAddr::V6(ip))),
                (Some(Ipv6AddressAttribute::Private), _) | (None, Some(IpSource::None)) => Ok(Either::Right(IpAddr::V6(ip))),
                _ => Err(sdk(provider, "read EC2 IPv6 address scope")(format!("{subnet} did not report a known scope for {ip}"))),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (public, private) = ipv4.into_iter().chain(ipv6).unique().partition_map(core::convert::identity);
    Ok(Instance {
        id: instance_id.to_owned(),
        state: status.as_str().to_owned(),
        running: status == &InstanceStateName::Running,
        region,
        zone: zone.map(str::to_owned),
        size: size.as_str().to_owned(),
        hardware: Hardware { vcpus: cpus, architectures: found.architecture().map_or(hardware.architectures, |arch| vec![aws::architecture(arch.as_str())]), ..hardware },
        public,
        private,
    })
}
