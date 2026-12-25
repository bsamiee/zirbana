use core::future::ready;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::config::Builder;
use aws_sdk_ec2::types::{
    Address, Filter, Image, ImageState, Instance, InstanceStateName, InternetGateway, NatGateway, NetworkAcl, NetworkInterface, ResourceType, RouteTable, SecurityGroup, Snapshot, Subnet, Tag,
    TagSpecification, Volume, VolumeState, Vpc, VpcPeeringConnection, VpcPeeringConnectionStateReasonCode as PeeringCode,
};
use aws_types::SdkConfig;
use futures::future::BoxFuture;
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt, TryFutureExt, TryStreamExt, stream};
use uuid::Uuid;

use crate::aws::{Account, home_region, items, read_error, write_error};
use crate::aws_sdk::ThrottledAlone;
use crate::errors::ProviderError;
use crate::kind::Natives;
use crate::provider::{Operation, Provider, Submission};
use crate::resource::{Discovery, Location, Lookup, Observation, Owner};
use crate::supplier::Scope;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Aws;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [NATIVES]

pub trait Native: Sized + Send + Sync + 'static {
    fn list(client: &Client, filters: Option<Vec<Filter>>) -> BoxStream<'static, Result<Self, ProviderError>>;

    fn id(&self) -> Option<&str>;

    fn marks(&self) -> &[Tag];

    fn delete(_: Client, id: String) -> BoxFuture<'static, Result<(), ProviderError>> { ready(Err(PROVIDER.unchangeable(&id))).boxed() }
}

#[derive(Debug, Clone, derive_more::Deref)]
pub struct Regional<Native> {
    pub region: String,
    #[deref]
    pub native: Native,
}

impl<N: Native> Regional<N> {
    pub fn observation<T>(&self, ready: bool, observed: T) -> Result<Observation<T>, ProviderError> {
        Ok(Observation { location: Location { region: Some(self.region.clone()), zone: None }, ..observation(&self.native, ready, observed)? })
    }
}

macro_rules! natives {
    ($($native:ident $id:ident $tags:ident [$describe:ident $(.$setting:ident($value:expr))*] $([$delete:ident $named:ident $(.$option:ident($choice:expr))*])? $(except $gone:expr)?;)+) => {$(
        impl Native for $native {
            fn list(client: &Client, filters: Option<Vec<Filter>>) -> BoxStream<'static, Result<Self, ProviderError>> {
                let rows = items(client.$describe()$(.$setting(($value)(filters.as_ref())))*.set_filters(filters).into_paginator().items().send(), concat!("call ec2.", stringify!($describe)));
                $(let rows = rows.try_filter(|native| ready(!($gone)(native)));)?
                rows.boxed()
            }

            fn id(&self) -> Option<&str> { self.$id() }

            fn marks(&self) -> &[Tag] { self.$tags() }

            $(deleted!($delete $named $(.$option($choice))*);)?
        }
    )+};
}

macro_rules! deleted {
    ($delete:ident $named:ident $(.$option:ident($choice:expr))*) => {
        fn delete(client: Client, id: String) -> BoxFuture<'static, Result<(), ProviderError>> {
            async move { client.$delete().$named(id)$(.$option($choice))*.send().await.map(drop).map_err(write_error(concat!("call ec2.", stringify!($delete)))) }.boxed()
        }
    };
}

natives! {
    Image image_id tags [describe_images.include_disabled(|_: Option<&_>| true).set_owners(own)] [deregister_image image_id.delete_associated_snapshots(true)]
        except |held: &Self| held.state() == Some(&ImageState::Deregistered);
    InternetGateway internet_gateway_id tags [describe_internet_gateways];
    NetworkAcl network_acl_id tags [describe_network_acls];
    NetworkInterface network_interface_id tag_set [describe_network_interfaces];
    RouteTable route_table_id tags [describe_route_tables] [delete_route_table route_table_id];
    SecurityGroup group_id tags [describe_security_groups];
    Snapshot snapshot_id tags [describe_snapshots.set_owner_ids(own)] [delete_snapshot snapshot_id];
    Subnet subnet_id tags [describe_subnets] [delete_subnet subnet_id];
    Volume volume_id tags [describe_volumes] [delete_volume volume_id] except |held: &Self| matches!(held.state(), Some(VolumeState::Deleted | VolumeState::Deleting));
    Vpc vpc_id tags [describe_vpcs] [delete_vpc vpc_id];
    VpcPeeringConnection vpc_peering_connection_id tags [describe_vpc_peering_connections] [delete_vpc_peering_connection vpc_peering_connection_id]
        except |held: &Self| matches!(held.status().and_then(|status| status.code()), Some(PeeringCode::Deleted | PeeringCode::Rejected | PeeringCode::Expired));
}

impl Native for Instance {
    fn list(client: &Client, filters: Option<Vec<Filter>>) -> BoxStream<'static, Result<Self, ProviderError>> {
        let reservations = items(client.describe_instances().set_filters(filters).into_paginator().items().send(), "call ec2.describe_instances");
        reservations.map_ok(|reservation| stream::iter(reservation.instances.into_iter().flatten().filter(|native| !is_ended(native)).map(Ok))).try_flatten().boxed()
    }

    fn id(&self) -> Option<&str> { self.instance_id() }

    fn marks(&self) -> &[Tag] { self.tags() }

    deleted!(terminate_instances instance_ids);
}

impl Native for NatGateway {
    fn list(client: &Client, filters: Option<Vec<Filter>>) -> BoxStream<'static, Result<Self, ProviderError>> {
        items(client.describe_nat_gateways().set_filter(filters).into_paginator().items().send(), "call ec2.describe_nat_gateways").boxed()
    }

    fn id(&self) -> Option<&str> { self.nat_gateway_id() }

    fn marks(&self) -> &[Tag] { self.tags() }

    deleted!(delete_nat_gateway nat_gateway_id);
}

impl Native for Address {
    fn list(client: &Client, filters: Option<Vec<Filter>>) -> BoxStream<'static, Result<Self, ProviderError>> {
        let answer = client.describe_addresses().set_filters(filters).send().map_err(read_error("call ec2.describe_addresses"));
        answer.map_ok(|answer| stream::iter(answer.addresses.into_iter().flatten().map(Ok))).try_flatten_stream().boxed()
    }

    fn id(&self) -> Option<&str> { self.allocation_id() }

    fn marks(&self) -> &[Tag] { self.tags() }

    deleted!(release_address allocation_id);
}

fn own(filters: Option<&Vec<Filter>>) -> Option<Vec<String>> { filters.is_none().then(|| vec!["self".to_owned()]) }

fn is_ended(native: &Instance) -> bool {
    let by_request = |code: &str| ["Client.InstanceInitiatedShutdown", "Client.UserInitiatedShutdown", "Server.SpotInstanceTermination"].contains(&code);
    let is_terminated = native.state().and_then(|state| state.name()) == Some(&InstanceStateName::Terminated);
    is_terminated && native.state_reason().and_then(|reason| reason.code()).is_none_or(by_request)
}

// --- [ACCOUNTS]

impl Account {
    #[must_use]
    pub fn writer(&self, location: &Location) -> Client { Client::from_conf(Builder::from(&self.at(location)).retry_classifier(ThrottledAlone).build()) }

    pub fn discover<'scope, T: Send + 'scope>(&'scope self, list: impl Fn(SdkConfig) -> Discovery<'scope, T> + Send + 'scope) -> Discovery<'scope, T> {
        let placed = |Regional { region, native: found }: Regional<Observation<T>>| Observation { location: Location { region: Some(region), ..found.location }, ..found };
        self.regional(list).map_ok(placed).boxed()
    }

    pub async fn tag_owner<T: Sync>(&self, found: &Observation<T>, owner: Uuid) -> Result<(), ProviderError> {
        let call = self.writer(&found.location).create_tags().resources(&found.identity.id).tags(tag(Owner::KEY, owner));
        call.send().await.map(drop).map_err(write_error("tag the EC2 resource with its owner"))
    }

    pub fn regional<'scope, Item: Send + 'scope>(
        &'scope self,
        list: impl Fn(SdkConfig) -> BoxStream<'scope, Result<Item, ProviderError>> + Send + 'scope,
    ) -> BoxStream<'scope, Result<Regional<Item>, ProviderError>> {
        let within = move |region: String| {
            let rows = list(self.at(&Location { region: Some(region.clone()), zone: None })).map_err(ProviderError::unread(region.clone()));
            rows.map_ok(move |native| Regional { region: region.clone(), native })
        };
        self.regions().map_ok(|regions| stream::iter(regions).map(Ok)).try_flatten_stream().map_ok(within).try_flatten_unordered(None).boxed()
    }

    async fn regions(&self) -> Result<Vec<String>, ProviderError> {
        match &self.location().region {
            Some(region) => Ok(vec![region.clone()]),
            None => {
                let home = home_region(self.config().region().map_or("", AsRef::as_ref)).to_owned();
                let answer = Client::new(&self.at(&Location { region: Some(home), zone: None })).describe_regions().send().await.map_err(read_error("list the account's regions"))?;
                Ok(answer.regions.into_iter().flatten().filter_map(|region| region.region_name).collect())
            }
        }
    }
}

#[async_trait]
impl<N: Native> Natives<Regional<N>> for Account {
    type Endpoint = &'static str;

    fn rows(&self, filter: &'static str, lookup: Option<Lookup<'_>>) -> BoxStream<'_, Result<Regional<N>, ProviderError>> {
        let filters = lookup.map(|lookup| vec![selection(filter, lookup)]);
        self.regional(move |config| N::list(&Client::new(&config), filters.clone()))
    }

    async fn fetch(&self, filter: &'static str, id: &str) -> Result<Option<Regional<N>>, ProviderError> { PROVIDER.unique(id, self.rows(filter, Some(Lookup::Id(id))).try_collect::<Vec<_>>().await?) }

    async fn tag<T: Sync>(&self, _: &'static str, found: &Observation<T>, owner: Uuid) -> Result<Option<Operation>, ProviderError> { self.tag_owner(found, owner).await.map(|()| None) }

    async fn erase<T: Sync>(&self, _: &'static str, found: &Observation<T>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        N::delete(self.writer(&found.location), found.identity.id.clone()).await.map(|()| None)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn made(id: Option<String>, owner: Uuid) -> Result<Submission, ProviderError> {
    id.map(|id| Submission::new(id, None)).ok_or_else(|| ProviderError::incomplete(PROVIDER, format_args!("the resource created for {owner}")).unconfirmed())
}

pub fn observation<T>(native: &impl Native, ready: bool, observed: T) -> Result<Observation<T>, ProviderError> {
    let id = native.id().ok_or_else(|| ProviderError::incomplete(PROVIDER, "an EC2 resource"))?;
    let name = marks(native.marks()).find(|(key, name)| *key == "Name" && !name.is_empty()).map(|(_, name)| name.to_owned());
    Ok(Observation { name, ..Observation::new(id, id, owner(native.marks()), ready, observed) })
}

fn marks(tags: &[Tag]) -> impl Iterator<Item = (&str, &str)> { tags.iter().filter_map(|tag| tag.key().zip(tag.value())) }

#[must_use]
pub fn owner(tags: &[Tag]) -> Option<Owner> { Owner::among(marks(tags)) }

pub fn filter(name: &str, value: impl Into<String>) -> Filter { Filter::builder().name(name).values(value).build() }

#[must_use]
pub fn selection(name: &str, lookup: Lookup<'_>) -> Filter {
    match lookup {
        Lookup::Id(id) => filter(name, id),
        Lookup::Owner(owner) => filter(&format!("tag:{}", Owner::KEY), owner),
    }
}

pub fn tag(key: &str, value: impl Into<String>) -> Tag { Tag::builder().key(key).value(value).build() }

#[must_use]
pub fn owner_tags(resource: ResourceType, owner: Uuid) -> TagSpecification { TagSpecification::builder().resource_type(resource).tags(tag(Owner::KEY, owner)).build() }
