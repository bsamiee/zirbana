use core::num::NonZero;
use core::{future::ready, iter};
use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, Address, AvailabilityZone, AvailabilityZoneOptInStatus, AvailabilityZoneState, CapacityReservation, CapacityReservationInstancePlatform, CapacityReservationState,
    CapacityReservationTenancy, CapacityReservationType, Filter, Image, InstanceMatchCriteria, InstanceStateName, InstanceStorageInfo, InstanceType, LocationType, ProductCodeValues, Snapshot, Subnet,
    Tenancy, Volume, VolumeModificationState, VolumeType,
};
use bytesize::{GB, GIB};
use futures::future::{OptionFuture, join, join3, join4};
use futures::{Stream, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use zirbana_accounts::aws::ec2::{Native, filter, is_named};
use zirbana_accounts::aws::{Account, ServiceQuotas, items, read_error};
use zirbana_accounts::quotas::Quota;
use zirbana_accounts::{Location, ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Estimate, PriceList, Product, Query};

use super::{Availability, Catalog, DiskOrder, MachineOrder, Offer, Order, Place, Storage, boot_disk, notes};
use crate::addresses::AddressFamily;
use crate::hardware::aws::{boot_image, hardware, instance_type, instance_types, root_bytes, sells_on_demand};
use crate::machines::aws::{Launch, PROVIDER, performance};
use crate::quotas::Reservation;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, machine: Option<&MachineOrder<'_>>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (client, region) = (Client::new(self.config()), self.region()?);
        let size = machine.map(|machine| machine.size.name(PROVIDER)).transpose()?;
        let types = async {
            match size {
                Some(size) => instance_type(self, region, size).await.map(|spec| spec.into_iter().collect()),
                None => items(client.describe_instance_types().into_paginator().items().send()).try_collect::<Vec<_>>().await,
            }
        };
        let filters = size.map(|size| vec![filter("instance-type", size)]);
        let offerings = client.describe_instance_type_offerings().location_type(LocationType::AvailabilityZoneId).set_filters(filters).into_paginator().items().send();
        let listed = async {
            let image = machine.and_then(MachineOrder::launch::<Launch>).map(|launch| boot_image(self, &launch.image));
            let image = OptionFuture::from(image).await.transpose()?;
            let is_sold = |image: &&Image| image.product_codes().iter().any(|code| code.product_code_type() == Some(&ProductCodeValues::Marketplace));
            let software = image.as_ref().filter(is_sold).map(|image| format!("AWS Marketplace bills {} beside the machine, at a price its seller states", image.name().unwrap_or("the image")));
            let operation = image.as_ref().and_then(Image::usage_operation).unwrap_or("RunInstances");
            let terms = [("marketoption", "OnDemand"), ("tenancy", "Shared"), ("capacitystatus", "Used"), ("operation", operation)];
            let terms = terms.into_iter().chain(size.map(|size| ("instanceType", size))).collect::<Vec<_>>();
            Ok::<_, ProviderError>((products(self, "AmazonEC2", &terms, at).await?, software))
        };
        let (types, offerings, zones, listed) = join4(types, items(offerings).try_collect::<Vec<_>>(), self.zones(), listed).await;
        let (types, notes) = (types?, notes([offerings.as_ref().err(), zones.as_ref().err()]));
        let sales = offerings.as_ref().ok().map(|rows| rows.iter().filter_map(|row| Some((row.instance_type()?, row.location()?))).collect::<BTreeSet<_>>());
        let within = |zone: Option<&str>, availability| Place { location: Location { region: Some(region.to_owned()), zone: zone.map(str::to_owned) }, availability, .. };
        let place = |zone: &AvailabilityZone| Some(within(Some(zone.zone_id()?), availability(zone)));
        let places = match (&zones, self.location().zone.as_deref()) {
            (Err(_), _) => vec![within(None, Availability::Unknown)],
            (Ok(zones), None) => zones.iter().filter(|zone| zone.network_border_group() == Some(region)).filter_map(place).collect(),
            (Ok(zones), Some(name)) => vec![zones.iter().find(|zone| is_named(zone, name)).and_then(place).unwrap_or_else(|| within(Some(name), Availability::Unavailable))],
        };
        let offers = types.iter().filter_map(|spec| {
            let kind = spec.instance_type()?;
            let is_sold = sells_on_demand(spec);
            let locations = places.iter().map(|place| {
                let availability = match &sales {
                    None if is_sold => place.availability.max(Availability::Unknown),
                    Some(sales) if is_sold && place.location.zone.as_deref().is_none_or(|zone| sales.contains(&(kind, zone))) => place.availability,
                    _ => Availability::Unavailable,
                };
                Place { availability, ..place.clone() }
            });
            let local = spec.instance_storage_info().and_then(InstanceStorageInfo::total_size_in_gb).and_then(|gb| u64::try_from(gb).ok()?.checked_mul(GB));
            let estimate = |(products, software): &(Arc<[Product]>, Option<String>)| {
                Estimate::of(kind.as_str(), products.iter().filter(|product| product.has("instanceType", kind.as_str()))).omit(software.clone())
            };
            Some(Offer {
                provider: PROVIDER,
                name: kind.as_str().to_owned(),
                hardware: hardware(spec),
                free_tier_eligible: spec.free_tier_eligible(),
                storage: local.or_else(|| (spec.instance_storage_supported() == Some(false)).then_some(0)).map(Storage::Local),
                locations: locations.collect(),
                estimate: listed.as_ref().map_or_else(Estimate::unknown, estimate),
                notes: notes.clone(),
                ..
            })
        });
        Ok(offers.collect())
    }

    async fn launch_orders(&self, machine: &MachineOrder<'_>) -> Vec<Result<Order<'static>, ProviderError>> {
        const UNDECIDED: Refusal = Refusal::Unsupported("its subnet decides about one, and no subnet is known. Set `public_ip` to know the price");
        let launch = machine.launch::<Launch>();
        let disk = async {
            let bytes = match (machine.boot.bytes, launch) {
                (None, Some(launch)) => root_bytes(&boot_image(self, &launch.image).await?).and_then(NonZero::new),
                (bytes, _) => bytes,
            };
            boot_disk(PROVIDER, bytes, machine.boot.kind.cloned())
        };
        let address = async {
            let is_public = match launch {
                None => false,
                Some(Launch { public_ip: Some(is_public), .. }) => *is_public,
                Some(_) => subnet(self, machine).await?.ok_or_else(|| PROVIDER.refuse("the public address", UNDECIDED))?.map_public_ip_on_launch() == Some(true),
            };
            Ok::<_, ProviderError>(is_public.then_some(Order::PublicAddress))
        };
        let (disk, address) = join(disk, address).await;
        iter::once(disk).chain(address.transpose()).collect()
    }

    async fn estimate(&self, order: &Order<'_>, at: Timestamp) -> Result<Estimate, ProviderError> {
        let estimate = async |service: &str, terms: &[(&str, &str)], usage: &str| {
            let is_usage = |product: &Product| product.attribute("usagetype").is_some_and(|kind| kind.ends_with(usage));
            Estimate::new(&order.to_string(), &products(self, service, terms, at).await, is_usage)
        };
        Ok(match order {
            Order::Server(machine) => self.offer(machine, at).await?.estimate,
            Order::Disk(disk) => volume(self, disk, at).await,
            Order::Snapshot | Order::Image => estimate("AmazonEC2", &[("productFamily", "Storage Snapshot")], "EBS:SnapshotUsage").await,
            Order::PublicAddress | Order::Address(AddressFamily::Ipv4) => estimate("AmazonVPC", &[("group", "VPCPublicIPv4Address")], "PublicIPv4:InUseAddress").await,
            Order::Address(AddressFamily::Ipv6(_)) => Estimate::free(&order.to_string()),
        })
    }

    async fn quotas(&self, order: &Order<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let client = Client::new(self.config());
        let snapshots = || counted(self, ("ebs", "Snapshots per Region"), Snapshot::list(&client, None), at);
        Ok(match order {
            Order::Server(machine) => on_demand(self, &client, machine.size.name(PROVIDER)?, at).await?,
            Order::Disk(disk) => block_storage(self, &client, disk, at).await?,
            Order::Snapshot => vec![snapshots().await],
            Order::Image => {
                let (images, snapshots) = join(counted(self, ("ec2", "AMIs"), Image::list(&client, None), at), snapshots()).await;
                vec![images, snapshots]
            }
            Order::PublicAddress | Order::Address(AddressFamily::Ipv6(_)) => Vec::new(),
            Order::Address(AddressFamily::Ipv4) => {
                let addresses = Address::list(&client, None).try_filter(|address| ready(address.public_ipv4_pool().is_none_or(|pool| pool == "amazon")));
                vec![counted(self, ("ec2", "EC2-VPC Elastic IPs"), addresses, at).await]
            }
        })
    }

    async fn reservations(&self, machine: &MachineOrder<'_>, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let size = machine.size.name(PROVIDER)?;
        let image = OptionFuture::from(machine.launch::<Launch>().map(|launch| boot_image(self, &launch.image))).await.transpose()?;
        let linux = CapacityReservationInstancePlatform::LinuxUnix;
        let platform = image.as_ref().and_then(Image::platform_details).unwrap_or(linux.as_str());
        let filters = vec![
            filter("state", CapacityReservationState::Active.as_str()),
            filter("instance-type", size),
            filter("instance-platform", platform),
            filter("tenancy", CapacityReservationTenancy::Default.as_str()),
            filter("instance-match-criteria", InstanceMatchCriteria::Open.as_str()),
        ];
        let client = Client::new(self.config());
        let zones = async {
            let subnet = if self.location().zone.is_none() { subnet(self, machine).await? } else { None };
            let named = subnet.into_iter().flat_map(|subnet| [subnet.availability_zone_id, subnet.availability_zone]).flatten();
            Ok::<_, ProviderError>(self.location().zone.clone().into_iter().chain(named).collect_vec())
        };
        let (open, zones) = join(capacity_reservations(&client, Some(filters)), zones).await;
        let slots = open?.into_iter().filter(|row| !is_revocable(row) && row.placement_group_arn().is_none() && row.outpost_arn().is_none()).filter_map(|row| {
            let available = u32::try_from(row.available_instance_count?).ok().filter(|&count| count > 0)?;
            let names = [row.availability_zone_id.clone(), row.availability_zone.clone()];
            Some((names, Reservation { id: row.capacity_reservation_id?, account: row.owner_id?, zone: row.availability_zone_id.or(row.availability_zone)?, available, observed }))
        });
        let (slots, zones) = (slots.collect_vec(), zones?);
        let unplaced = "EC2 picks its zone, so the free slots of Capacity Reservations are not counted. Name a zone or a subnet";
        (slots.is_empty() || !zones.is_empty()).ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported(unplaced)))?;
        Ok(slots.into_iter().filter(|(names, _)| names.iter().flatten().any(|name| zones.contains(name))).map(|(_, slots)| slots).collect())
    }
}

// --- [PRICES]

async fn volume(account: &Account, disk: &DiskOrder<'_>, at: Timestamp) -> Estimate {
    let (kind, iops, throughput) = performance(disk.kind.as_ref());
    let listed = async |family: &str| products(account, "AmazonEC2", &[("productFamily", family), ("volumeApiName", kind.as_str()), ("ebsAzConfiguration", "single-az")], at).await;
    let storage = listed("Storage").await;
    let capacity = Estimate::new(kind.as_str(), &storage, |product| product.has("group", "EBS Storage"));
    let is_consumed = |product: &Product| product.attribute("usagetype").is_some_and(|usage| usage.contains("VolumeConsumedUsage"));
    if storage.is_ok_and(|products| products.iter().any(is_consumed)) {
        return capacity.omit([format!("{kind} is billed for the data it stores and for all its IOPS and throughput, so its size gives no total")]);
    }
    let unstated = (iops.is_none() && matches!(kind, VolumeType::Io1 | VolumeType::Io2)).then(|| format!("{kind} is billed for its IOPS too, and the order states none"));
    let [free_iops, free_throughput] = if kind == VolumeType::Gp3 { [3_000, 125] } else { [0, 0] };
    let billed = |rate: Option<i32>, free: u64| rate.and_then(|rate| u64::try_from(rate).ok()?.checked_sub(free)).filter(|&units| units > 0);
    let operations = billed(iops, free_iops).map(async |iops| tiered(&format!("IOPS of {kind}"), &listed("System Operation").await, iops));
    let transfer = billed(throughput, free_throughput)
        .map(async |mebibytes| Estimate::new(&format!("throughput of {kind}"), &listed("Provisioned Throughput").await, |_| true).times(Decimal::from(mebibytes) / Decimal::from(1_024)));
    let (operations, transfer) = join(OptionFuture::from(operations), OptionFuture::from(transfer)).await;
    iter::once(capacity.of_bytes(disk.bytes).omit(unstated)).chain(operations).chain(transfer).sum()
}

fn tiered(subject: &str, list: &Result<Arc<[Product]>, ProviderError>, iops: u64) -> Estimate {
    const FIRST: (&str, u64) = ("EBS IOPS", 0);
    const FURTHER: [(&str, u64); 2] = [("EBS IOPS Tier 2", 32_000), ("EBS IOPS Tier 3", 64_000)];
    let is_sold = |(group, _): &(&str, u64)| list.as_ref().is_ok_and(|products| products.iter().any(|product| product.has("group", group)));
    let tiers = iter::once(FIRST).chain(FURTHER.into_iter().filter(is_sold)).filter(|&(_, start)| start < iops).collect::<Vec<_>>();
    let ends = tiers.iter().skip(1).map(|&(_, start)| start).chain([iops]);
    let parts = tiers.iter().zip(ends).map(|(&(group, start), end)| Estimate::new(subject, list, |product| product.has("group", group)).times((end - start).into()));
    parts.sum()
}

async fn products(account: &Account, service: &str, terms: &[(&str, &str)], at: Timestamp) -> Result<Arc<[Product]>, ProviderError> {
    let group = account.border_group().await?.map_or_else(|| account.region().map(str::to_owned), Ok)?;
    account.products(Query { service, region: Some(&group), terms }, at).await
}

// --- [LOCATIONS]

fn availability(zone: &AvailabilityZone) -> Availability {
    match (zone.opt_in_status(), zone.state()) {
        (Some(AvailabilityZoneOptInStatus::NotOptedIn), _) | (_, Some(AvailabilityZoneState::Unavailable)) => Availability::Unavailable,
        (Some(AvailabilityZoneOptInStatus::OptedIn | AvailabilityZoneOptInStatus::OptInNotRequired), Some(AvailabilityZoneState::Available)) => Availability::Offered,
        _ => Availability::Unknown,
    }
}

async fn subnet(account: &Account, machine: &MachineOrder<'_>) -> Result<Option<Subnet>, ProviderError> {
    let id = machine.network.map(|network| network.subnet.as_str()).or_else(|| machine.launch::<Launch>()?.subnet.as_deref());
    let Some(id) = id else { return Ok(None) };
    let read = async || {
        let answer = Client::new(account.config()).describe_subnets().subnet_ids(id).send().await.map_err(read_error)?;
        Ok(answer.subnets.unwrap_or_default().into_iter().next())
    };
    account.cache.get(id, read).await
}

// --- [LIMITS]

async fn counted<T>(account: &Account, (service, name): (&str, &str), rows: impl Stream<Item = Result<T, ProviderError>> + Send, at: Timestamp) -> Result<Quota, ProviderError> {
    let (limits, used) = join(ServiceQuotas::read(account, service, at), rows.try_fold(0, |count, _| ready(Ok(count + 1)))).await;
    limits?.quota(name, None, Some(used?), Some(1))
}

// --- [MACHINES]

async fn on_demand(account: &Account, client: &Client, size: &str, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (limits, spec) = join(ServiceQuotas::read(account, "ec2", at), instance_type(account, account.region()?, size)).await;
    let (limits, spec) = (limits?, spec?.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type")))?);
    if !sells_on_demand(&spec) {
        return Ok(Vec::new());
    }
    let name = on_demand_quota(&limits, size).ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("Service Quotas lists no On-Demand quota for its family")))?;
    let used = running_vcpus(account, client, |kind| on_demand_quota(&limits, kind) == Some(name)).await?;
    Ok(vec![limits.quota(name, None, used, hardware(&spec).vcpus.map(u64::from)).map(|quota| Quota { counts_reservations: true, ..quota })])
}

fn on_demand_quota<'limits>(limits: &'limits ServiceQuotas, size: &str) -> Option<&'limits str> {
    let family = if size.starts_with('u') { "high memory" } else { size };
    let counting = limits.names().filter_map(|name| {
        let classes = name.strip_prefix("Running On-Demand ")?.strip_suffix(" instances")?.to_ascii_lowercase();
        let class = classes.split(|letter: char| !letter.is_ascii_alphanumeric()).filter(|class| !class.is_empty() && family.starts_with(class)).map(str::len).max()?;
        Some((class, name))
    });
    counting.max_by_key(|(class, _)| *class).map(|(_, name)| name)
}

async fn running_vcpus(account: &Account, client: &Client, is_counted: impl Fn(&str) -> bool + Send) -> Result<Option<u64>, ProviderError> {
    let filters = vec![
        Filter::builder().name("instance-state-name").values(InstanceStateName::Pending.as_str()).values(InstanceStateName::Running.as_str()).build(),
        Filter::builder().name("tenancy").values(Tenancy::Default.as_str()).values(Tenancy::Dedicated.as_str()).build(),
    ];
    let launches = items(client.describe_instances().set_filters(Some(filters)).include_managed_resources(true).into_paginator().items().send()).try_collect::<Vec<_>>();
    let (owner, launches, reserved) = join3(account.account_id(), launches, capacity_reservations(client, None)).await;
    let (owner, launches, reserved) = (owner?, launches?, reserved?);
    let unreserved = launches.iter().flat_map(types::Reservation::instances).filter(|instance| instance.instance_lifecycle().is_none() && instance.capacity_reservation_id().is_none());
    let counted = reserved.iter().filter(|row| row.owner_id() == Some(owner.as_str()) && !is_revocable(row)).filter(|row| {
        use CapacityReservationState::{Active, Assessing, Delayed, Pending, Scheduled};
        matches!(row.state(), Some(Active | Assessing | Delayed | Pending | Scheduled))
    });
    let counted = counted.filter_map(|row| Some((row.instance_type()?, row.total_instance_count().and_then(|count| u64::try_from(count).ok()))));
    let running = unreserved.filter_map(|instance| Some((instance.instance_type()?.as_str(), Some(1)))).chain(counted).filter(|(kind, _)| is_counted(kind)).collect_vec();
    let specs = instance_types(client, running.iter().map(|&(kind, _)| kind).unique().map(InstanceType::from).collect()).await?;
    Ok(running.iter().map(|&(kind, count)| count?.checked_mul(hardware(specs.get(kind)?).vcpus?.into())).sum())
}

async fn capacity_reservations(client: &Client, filters: Option<Vec<Filter>>) -> Result<Vec<CapacityReservation>, ProviderError> {
    items(client.describe_capacity_reservations().set_filters(filters).into_paginator().items().send()).try_collect().await
}

fn is_revocable(row: &CapacityReservation) -> bool { row.interruptible() == Some(true) || row.reservation_type() == Some(&CapacityReservationType::CapacityBlock) }

// --- [DISKS]

async fn block_storage(account: &Account, client: &Client, disk: &DiskOrder<'_>, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
    let (kind, iops, _) = performance(disk.kind.as_ref());
    let volumes = Volume::list(client, Some(vec![filter("volume-type", kind.as_str())])).try_collect::<Vec<_>>();
    let changing = OptionFuture::from(disk.current.map(async |current| Ok::<_, ProviderError>((current.bytes.div_ceil(GIB), changing_gibibytes(client, &kind).await?))));
    let (limits, volumes, changing) = join3(ServiceQuotas::read(account, "ebs", at), volumes, changing).await;
    let (limits, volumes, changing) = (limits?, volumes?, changing.transpose()?);
    let counted = volumes.iter().filter(|volume| volume.multi_availability_zone_configuration().is_none());
    let used = |measure: fn(&Volume) -> Option<i32>| counted.clone().map(|volume| u64::try_from(measure(volume)?).ok()).sum::<Option<u64>>();
    let find = |subject: &str, unit: &str| {
        limits.names().find(|name| {
            let named = name.split_once(" for ").filter(|(title, _)| title.strip_prefix("Provisioned ").unwrap_or(title).eq_ignore_ascii_case(subject));
            named.is_some_and(|(_, volumes)| volumes.ends_with(&format!("({kind}) volumes{unit}")))
        })
    };
    let storage = find("storage", ", in TiB").ok_or_else(|| PROVIDER.refuse(&kind, Refusal::Unsupported("Service Quotas lists no storage quota for this kind of disk")))?;
    let storage = limits.quota(storage, None, used(Volume::size), Some(disk.added_gibibytes()));
    let further = match changing {
        Some((current, changing)) => find("storage modifications", ", in TiB").map(|name| limits.quota(name, None, changing, Some(current))),
        None => find("IOPS", "").zip(iops).map(|(name, required)| limits.quota(name, None, used(Volume::iops), required.try_into().ok())),
    };
    Ok(iter::once(storage).chain(further).collect())
}

async fn changing_gibibytes(client: &Client, kind: &VolumeType) -> Result<Option<u64>, ProviderError> {
    let [modifying, optimizing] = [VolumeModificationState::Modifying, VolumeModificationState::Optimizing];
    let unfinished = Filter::builder().name("modification-state").values(modifying.as_str()).values(optimizing.as_str()).build();
    let changes = client.describe_volumes_modifications().filters(unfinished).filters(filter("original-volume-type", kind.as_str())).into_paginator().items().send();
    let sizes = items(changes).map_ok(|change| u64::try_from(change.original_size()?).ok()).try_collect::<Vec<_>>().await?;
    Ok(sizes.into_iter().sum())
}
