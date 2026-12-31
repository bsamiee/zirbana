use core::future::ready;
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_ec2::types::{
    self, Address, Filter, Image, ImageState, Instance, InstanceStateName, InternetGateway, NatGateway, NetworkAcl, NetworkInterface, ResourceType, RouteTable, SecurityGroup, SecurityGroupRule,
    Snapshot, Subnet, Tag, TagSpecification, Volume, VolumeState, Vpc, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode,
};
use aws_sdk_ec2::{Client, config::Builder};
use aws_types::SdkConfig;
use futures::{FutureExt, StreamExt, TryFutureExt, TryStreamExt, future::BoxFuture, stream, stream::BoxStream};
use uuid::Uuid;

use super::{Account, AvailabilityZone, home_region, items, read_error, write_error};
use crate::aws_sdk::SafeMutationRetries;
use crate::errors::{ProviderError, Refusal};
use crate::natives::Natives;
use crate::operations::Operation;
use crate::orders::Submission;
use crate::provider::Provider;
use crate::resource::{Condition, Discovery, Location, Lookup, Observation, Owner};
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Native: Clone + Send + Sync + 'static {
    fn list(client: &Client, filters: Option<Vec<Filter>>) -> BoxStream<'static, Result<Self, ProviderError>>;

    fn id(&self) -> Option<&str>;

    fn marks(&self) -> &[Tag];

    fn zone(&self) -> AvailabilityZone<&str> { AvailabilityZone::default() }

    fn delete(_: Client, id: String) -> BoxFuture<'static, Result<(), ProviderError>> { ready(Err(PROVIDER.unchangeable(&id))).boxed() }
}

#[derive(Debug, Clone, derive_more::Deref)]
pub struct Regional<Native> {
    pub region: String,
    pub zone: Option<String>,
    #[deref]
    pub native: Native,
}

impl<N: Native> Regional<N> {
    pub fn observation<T>(&self, condition: Condition, observed: T) -> Result<Observation<T>, ProviderError> {
        Ok(Observation { location: Location { region: Some(self.region.clone()), zone: self.zone.clone() }, ..observation(&self.native, condition, observed)? })
    }
}

macro_rules! paged {
    ($describe:ident $(.$setting:ident($value:expr))*) => {
        |client: &Client, filters: Option<Vec<Filter>>| {
            items(client.$describe()$(.$setting(($value)(filters.as_ref())))*.set_filters(filters).into_paginator().items().send())
        }
    };
}

macro_rules! natives {
    ($($native:ident $id:ident $tags:ident ($rows:expr) $([$delete:ident $named:ident $(.$option:ident($choice:expr))*])? $(except $gone:expr)? $(, at $placement:expr)?;)+) => {$(
        impl Native for $native {
            fn list(client: &Client, filters: Option<Vec<Filter>>) -> BoxStream<'static, Result<Self, ProviderError>> {
                let rows = ($rows)(client, filters);
                $(let rows = rows.try_filter(|native| ready(!($gone)(native)));)?
                rows.boxed()
            }

            fn id(&self) -> Option<&str> { self.$id() }

            fn marks(&self) -> &[Tag] { self.$tags() }

            $(fn zone(&self) -> AvailabilityZone<&str> { ($placement)(self).map_or_default(|at| AvailabilityZone { id: at.availability_zone_id(), name: at.availability_zone() }) })?

            $(fn delete(client: Client, id: String) -> BoxFuture<'static, Result<(), ProviderError>> {
                async move { client.$delete().$named(id)$(.$option($choice))*.send().await.map(drop).map_err(write_error) }.boxed()
            })?
        }
    )+};
}

natives! {
    Address allocation_id tags (|client: &Client, filters| {
        let answer = client.describe_addresses().set_filters(filters).send().map_err(read_error);
        answer.map_ok(|answer| stream::iter(answer.addresses.into_iter().flatten().map(Ok))).try_flatten_stream()
    }) [release_address allocation_id];
    Image image_id tags (paged!(describe_images.include_disabled(|_: Option<&_>| true).set_owners(self_owned_without_filters))) [deregister_image image_id.delete_associated_snapshots(true)]
        except |held: &Self| held.state() == Some(&ImageState::Deregistered);
    Instance instance_id tags (|client: &Client, filters| {
        paged!(describe_instances)(client, filters).map_ok(|reservation| stream::iter(reservation.instances.into_iter().flatten().map(Ok))).try_flatten()
    }) [terminate_instances instance_ids] except is_ended, at Self::placement;
    InternetGateway internet_gateway_id tags (paged!(describe_internet_gateways));
    NatGateway nat_gateway_id tags (|client: &Client, filters| {
        items(client.describe_nat_gateways().set_filter(filters).into_paginator().items().send())
    }) [delete_nat_gateway nat_gateway_id];
    NetworkAcl network_acl_id tags (paged!(describe_network_acls));
    NetworkInterface network_interface_id tag_set (paged!(describe_network_interfaces));
    RouteTable route_table_id tags (paged!(describe_route_tables)) [delete_route_table route_table_id];
    SecurityGroup group_id tags (paged!(describe_security_groups));
    SecurityGroupRule security_group_rule_id tags (paged!(describe_security_group_rules));
    Snapshot snapshot_id tags (paged!(describe_snapshots.set_owner_ids(self_owned_without_filters))) [delete_snapshot snapshot_id];
    Subnet subnet_id tags (paged!(describe_subnets)) [delete_subnet subnet_id], at Some;
    Volume volume_id tags (paged!(describe_volumes)) [delete_volume volume_id] except |held: &Self| matches!(held.state(), Some(VolumeState::Deleted | VolumeState::Deleting)), at Some;
    Vpc vpc_id tags (paged!(describe_vpcs)) [delete_vpc vpc_id];
    VpcPeeringConnection vpc_peering_connection_id tags (paged!(describe_vpc_peering_connections)) [delete_vpc_peering_connection vpc_peering_connection_id]
        except |held: &Self| matches!(held.status().and_then(|status| status.code()), Some(VpcPeeringConnectionStateReasonCode::Deleted | VpcPeeringConnectionStateReasonCode::Rejected |
            VpcPeeringConnectionStateReasonCode::Expired));
}

fn self_owned_without_filters(filters: Option<&Vec<Filter>>) -> Option<Vec<String>> { filters.is_none().then(|| vec!["self".to_owned()]) }

fn is_ended(native: &Instance) -> bool {
    let by_request = |code: &str| ["Client.InstanceInitiatedShutdown", "Client.UserInitiatedShutdown", "Server.SpotInstanceTermination"].contains(&code);
    let is_terminated = native.state().and_then(|state| state.name()) == Some(&InstanceStateName::Terminated);
    is_terminated && native.state_reason().and_then(|reason| reason.code()).is_none_or(by_request)
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ACCOUNTS]

impl Account {
    pub fn writer(&self, location: &Location) -> Client { Client::from_conf(Builder::from(&self.at(location)).retry_classifier(SafeMutationRetries).build()) }

    pub fn located<N: Native>(&self, native: N) -> Result<Regional<N>, ProviderError> { Ok(Regional { region: self.region()?.to_owned(), zone: self.zone(native.zone()), native }) }

    pub fn discover<'scope, T: Send + 'scope>(&'scope self, list: impl Fn(SdkConfig) -> Discovery<'scope, T> + Send + 'scope) -> Discovery<'scope, T> {
        let placed = |Regional { region, native: found, .. }: Regional<Observation<T>>| Observation { location: Location { region: Some(region), ..found.location }, ..found };
        self.regional(list).map_ok(placed).boxed()
    }

    pub fn regional<'scope, Item: Send + 'scope>(
        &'scope self,
        list: impl Fn(SdkConfig) -> BoxStream<'scope, Result<Item, ProviderError>> + Send + 'scope,
    ) -> BoxStream<'scope, Result<Regional<Item>, ProviderError>> {
        let within = move |region: String| {
            let rows = list(self.at(&Location { region: Some(region.clone()), zone: None })).map_err(ProviderError::unread(region.clone()));
            rows.map_ok(move |native| Regional { region: region.clone(), zone: None, native })
        };
        self.regions().map_ok(|regions| stream::iter(regions).map(Ok)).try_flatten_stream().map_ok(within).try_flatten_unordered(None).boxed()
    }

    pub async fn zones(&self) -> Result<Arc<[types::AvailabilityZone]>, ProviderError> {
        let read = async || {
            let answer = Client::new(self.config()).describe_availability_zones().all_availability_zones(true).send().await;
            answer.map(|answer| answer.availability_zones.unwrap_or_default().into()).map_err(read_error)
        };
        self.cache.get("zones", read).await
    }

    pub async fn zone_name(&self) -> Result<Option<String>, ProviderError> {
        let stated = self.location().zone.as_deref();
        let AvailabilityZone { id: Some(id), .. } = self.zone_reference(stated) else { return Ok(stated.map(str::to_owned)) };
        let zones = self.zones().await?;
        let zone = zones.iter().find(|zone| zone.zone_id() == Some(id.as_str())).and_then(|zone| zone.zone_name());
        zone.map(|name| Some(name.to_owned())).ok_or_else(|| PROVIDER.refuse(&id, "the region has no zone of this ID"))
    }

    pub async fn border_group(&self) -> Result<Option<String>, ProviderError> {
        const UNPLACED: &str = "the region has no zone of this name, whose network border group decides. Name one that `aws ec2 describe-availability-zones --all-availability-zones` lists";
        let Some(name) = self.location().zone.as_deref() else { return Ok(None) };
        let zones = self.zones().await?;
        let zone = zones.iter().find(|zone| is_named(zone, name)).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported(UNPLACED)))?;
        Ok(zone.network_border_group().map(str::to_owned))
    }

    async fn regions(&self) -> Result<Vec<String>, ProviderError> {
        match &self.location().region {
            Some(region) => Ok(vec![region.clone()]),
            None => {
                let home = home_region(self.config().region().map_or("", AsRef::as_ref));
                let answer = Client::new(&self.at(&Location { region: Some(home), zone: None })).describe_regions().send().await.map_err(read_error)?;
                Ok(answer.regions.into_iter().flatten().filter_map(|region| region.region_name).collect())
            }
        }
    }
}

#[async_trait]
impl<N: Native> Natives<Regional<N>> for Account {
    type Endpoint = &'static str;

    fn rows(&self, field: &'static str, lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Regional<N>, ProviderError>> {
        let filters = lookup.map(|lookup| match lookup {
            Lookup::Id(id) => vec![filter(field, id)],
            Lookup::Owner(owner) => vec![filter(&format!("tag:{}", Owner::KEY), owner)],
        });
        let rows = self.regional(move |config| N::list(&Client::new(&config), filters.clone()));
        rows.map_ok(|row| Regional { zone: self.zone(row.zone()), ..row }).boxed()
    }

    async fn fetch(&self, field: &'static str, id: &str) -> Result<Option<Regional<N>>, ProviderError> { PROVIDER.unique(id, self.rows(field, Some(Lookup::Id(id))).try_collect::<Vec<_>>().await?) }

    async fn tag<T: Sync>(&self, _: &'static str, found: &Observation<T>, owner: Uuid) -> Result<Operation, ProviderError> {
        let call = self.writer(&found.location).create_tags().resources(&found.identity.id).tags(tag(Owner::KEY, owner));
        call.send().await.map(|_| Operation::default()).map_err(write_error)
    }

    async fn erase<T: Sync>(&self, _: &'static str, found: &Observation<T>, _: Uuid) -> Result<Operation, ProviderError> {
        N::delete(self.writer(&found.location), found.identity.id.clone()).await.map(Operation::from)
    }
}

// --- [RESOURCES]

pub fn is_named(zone: &types::AvailabilityZone, name: &str) -> bool { [zone.zone_id(), zone.zone_name()].contains(&Some(name)) }

pub fn observation<T>(native: &impl Native, condition: Condition, observed: T) -> Result<Observation<T>, ProviderError> {
    let (id, tags) = (native.id().ok_or_else(|| ProviderError::incomplete(PROVIDER, "an EC2 resource"))?, native.marks());
    let name = marks(tags).find(|(key, name)| *key == "Name" && !name.is_empty()).map(|(_, name)| name.to_owned());
    Ok(Observation { name, ..Observation::new(id, id, owner(tags), condition, observed) })
}

pub fn made(id: Option<String>, owner: Uuid) -> Result<Submission, ProviderError> {
    id.map(|id| Submission::new(id, ())).ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("the resource created for {owner}")).unconfirmed())
}

fn marks(tags: &[Tag]) -> impl Iterator<Item = (&str, &str)> { tags.iter().filter_map(|tag| tag.key().zip(tag.value())) }

pub fn owner(tags: &[Tag]) -> Option<Owner> { Owner::among(marks(tags)) }

pub fn filter(name: &str, value: impl Into<String>) -> Filter { Filter::builder().name(name).values(value).build() }

pub fn tag(key: &str, value: impl Into<String>) -> Tag { Tag::builder().key(key).value(value).build() }

pub fn owner_tags(resource: ResourceType, owner: Uuid) -> TagSpecification { TagSpecification::builder().resource_type(resource).tags(tag(Owner::KEY, owner)).build() }
