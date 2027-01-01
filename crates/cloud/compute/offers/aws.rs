use core::{future::ready, iter, num::NonZero};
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
use futures::{FutureExt, Stream, TryStreamExt};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::Decimal;
use zirbana_accounts::aws::ec2::{Native, filter, is_named};
use zirbana_accounts::aws::{Account, PROVIDER, items, read_error};
use zirbana_accounts::quotas::{Quota, Reservation, ServiceLimits};
use zirbana_accounts::{Location, ProviderError, Refusal, Scope};
use zirbana_costs::prices::{Meters, Price, PriceList, Product, Quantity, Query};
use zirbana_costs::{Gap, Partial, quotes::Quote};

use super::{Availability, Catalog, DiskOrder, Offer, Order, Place, Storage, boot_disk};
use crate::addresses::AddressFamily;
use crate::hardware::aws::{boot_image, hardware, instance_type, instance_types, root_bytes, sells_on_demand};
use crate::machines::MachineOrder;
use crate::machines::aws::{Launch, performance};

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Account {
    async fn offers(&self, machine: Option<&MachineOrder>, at: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (client, region) = (Client::new(self.config()), self.region()?);
        let size = machine.map(|machine| machine.size.name(PROVIDER)).transpose()?;
        let types = async {
            match size {
                Some(size) => instance_type(self, region, size).await.map(|spec| vec![spec]),
                None => items(client.describe_instance_types().into_paginator().items().send()).try_collect::<Vec<_>>().await,
            }
        };
        let filters = size.map(|size| vec![filter("instance-type", size)]);
        let offerings = client.describe_instance_type_offerings().location_type(LocationType::AvailabilityZoneId).set_filters(filters).into_paginator().items().send();
        let listed = async {
            let image = machine.map(|machine| machine.launch::<Launch>(PROVIDER)).transpose()?.flatten().map(|launch| boot_image(self, &launch.image));
            let image = OptionFuture::from(image).await.transpose()?;
            let is_sold = |image: &&Image| image.product_codes().iter().any(|code| code.product_code_type() == Some(&ProductCodeValues::Marketplace));
            let software = image.as_ref().filter(is_sold).map(|image| format!("AWS Marketplace bills {} beside the machine, at a price its seller states", image.name().unwrap_or("the image")));
            let operation = image.as_ref().and_then(Image::usage_operation).unwrap_or("RunInstances");
            let terms = [("marketoption", "OnDemand"), ("tenancy", "Shared"), ("capacitystatus", "Used"), ("operation", operation)];
            let terms = terms.into_iter().chain(size.map(|size| ("instanceType", size))).collect::<Vec<_>>();
            let instances = products(self, "AmazonEC2", &terms, at).await?;
            Ok::<_, ProviderError>((Meters::by(instances, |product| product.attribute("instanceType"), str::to_ascii_lowercase), software))
        };
        let (types, offerings, zones, listed) = join4(types, items(offerings).try_collect::<Vec<_>>(), self.zones(), listed).await;
        let (types, gaps) = (types?, [offerings.as_ref().err(), zones.as_ref().err()].into_iter().flatten().map(Gap::from).collect_vec());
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
            let sale = |zone: Option<&str>| match &sales {
                _ if !is_sold => Availability::Unavailable,
                None => Availability::Unknown,
                Some(sales) if zone.is_none_or(|zone| sales.contains(&(kind, zone))) => Availability::Offered,
                Some(_) => Availability::Unavailable,
            };
            let locations = places.iter().map(|place| Place { availability: place.availability.max(sale(place.location.zone.as_deref())), ..place.clone() });
            let local = spec.instance_storage_info().and_then(InstanceStorageInfo::total_size_in_gb).and_then(|gb| u64::try_from(gb).ok()?.checked_mul(GB));
            let estimate = listed.as_ref().map(|(sizes, software)| sizes.estimate(kind.as_str(), Quantity::ONE).omit(software.clone()));
            Some(Offer {
                provider: PROVIDER,
                name: kind.as_str().to_owned(),
                hardware: hardware(spec),
                free_tier_eligible: spec.free_tier_eligible(),
                storage: local.or_else(|| (spec.instance_storage_supported() == Some(false)).then_some(0)).map(Storage::Local),
                locations: locations.collect(),
                estimate: estimate.into(),
                gaps: gaps.clone(),
                ..
            })
        });
        Ok(offers.collect())
    }

    async fn launch_orders(&self, machine: &MachineOrder) -> Vec<Result<Order<'static>, ProviderError>> {
        const UNDECIDED: Refusal = Refusal::Unsupported("its subnet decides about one, and no subnet is known. Set `public_ip` to know the price");
        let disk = async {
            let bytes = match (machine.boot.bytes, machine.launch::<Launch>(PROVIDER)?) {
                (None, Some(launch)) => root_bytes(&boot_image(self, &launch.image).await?).and_then(NonZero::new),
                (bytes, _) => bytes,
            };
            boot_disk(PROVIDER, bytes, machine.boot.kind.clone())
        };
        let address = async {
            let is_public = match machine.launch::<Launch>(PROVIDER)?.map(|launch| launch.public_ip) {
                None => false,
                Some(Some(is_public)) => is_public,
                Some(None) => subnet(self, machine).await?.ok_or_else(|| PROVIDER.refuse("the public address", UNDECIDED))?.map_public_ip_on_launch() == Some(true),
            };
            Ok::<_, ProviderError>(is_public.then_some(Order::PublicAddress))
        };
        let (disk, address) = join(disk, address).await;
        iter::once(disk).chain(address.transpose()).collect()
    }

    async fn quotas(&self, machine: &MachineOrder, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
        let (limits, reservations) = join(on_demand(self, machine.size.name(PROVIDER)?, at), reservations(self, machine, at)).await;
        Ok(Partial::from(limits).reserved(reservations))
    }

    async fn quote<'order>(&'order self, order: &'order Order<'_>, at: Timestamp) -> Result<Quote<'order>, ProviderError> {
        let client = Client::new(self.config());
        let stored = usage(self, "AmazonEC2", ("productFamily", "Storage Snapshot"), "EBS:SnapshotUsage", Quantity::Metered, at);
        let address = usage(self, "AmazonVPC", ("group", "VPCPublicIPv4Address"), "PublicIPv4:InUseAddress", Quantity::ONE, at);
        let snapshots = counted(self, ("ebs", "Snapshots per Region"), Snapshot::list(&client, &[]), at);
        Ok(match order {
            Order::Disk(disk) => Quote::new(volume(self, disk, at), block_storage(self, client, disk, at)),
            Order::Snapshot => Quote::new(stored, snapshots),
            Order::Image => {
                let images = counted(self, ("ec2", "AMIs"), Image::list(&client, &[]), at);
                Quote::new(stored, join(images, snapshots).map(<[_; 2]>::from).map(Partial::<Quota>::from_iter))
            }
            Order::PublicAddress => Quote::new(address, ready(None::<Quota>)),
            Order::Address(AddressFamily::Ipv4) => {
                let addresses = Address::list(&client, &[]).try_filter(|address| ready(address.public_ipv4_pool().is_none_or(|pool| pool == "amazon")));
                Quote::new(address, counted(self, ("ec2", "EC2-VPC Elastic IPs"), addresses, at))
            }
            Order::Address(AddressFamily::Ipv6(_)) => Quote::new(ready(Price::free(order)), ready(None::<Quota>)),
        })
    }
}

// --- [PRICES]

async fn usage(account: &Account, service: &str, term: (&str, &str), usage: &str, quantity: Quantity, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    let products = products(account, service, &[term], at).await?;
    Ok(Partial::of(usage, products.iter().filter(|product| product.attribute("usagetype").is_some_and(|kind| kind.ends_with(usage))), quantity))
}

async fn volume(account: &Account, disk: &DiskOrder<'_>, at: Timestamp) -> Result<Partial<Price>, ProviderError> {
    const TIERS: [(&str, u64); 3] = [("EBS IOPS", 0), ("EBS IOPS Tier 2", 32_000), ("EBS IOPS Tier 3", 64_000)];
    let ((kind, ..), [iops, throughput]) = (performance(disk.kind.as_ref()), disk.rates());
    let products = products(account, "AmazonEC2", &[("volumeApiName", kind.as_str()), ("ebsAzConfiguration", "single-az")], at).await?;
    let consumed = products.iter().any(|product| product.attribute("usagetype").is_some_and(|usage| usage.contains("VolumeConsumedUsage")));
    let groups = Meters::by(products, |product| product.attribute("group"), str::to_ascii_lowercase);
    if consumed {
        return Ok(groups.estimate("EBS Storage", Quantity::Metered).omit([format!("{kind} is billed for the data it stores and for all its IOPS and throughput, so its size gives no total")]));
    }
    let unstated = (iops.is_none() && matches!(kind, VolumeType::Io1 | VolumeType::Io2)).then(|| format!("{kind} is billed for its IOPS too, and the order states none"));
    let [free_iops, free_throughput] = if kind == VolumeType::Gp3 { [3_000, 125] } else { [0, 0] };
    let (iops, mebibytes) = (iops.unwrap_or(0).saturating_sub(free_iops), throughput.unwrap_or(0).saturating_sub(free_throughput));
    let tiers = TIERS.into_iter().filter(|&(group, start)| start < iops && (start == 0 || groups.contains(group)));
    let ends = tiers.clone().skip(1).map(|(_, start)| start).chain([iops]);
    let operations = tiers.zip(ends).map(|((group, start), end)| groups.estimate(group, Quantity::Pieces((end - start).into())));
    let transfer = (mebibytes > 0).then(|| groups.estimate("EBS Throughput", Quantity::Pieces(Decimal::from(mebibytes) / Decimal::from(1_024))));
    Ok(iter::once(groups.estimate("EBS Storage", Quantity::capacity(disk.bytes)).omit(unstated)).chain(operations).chain(transfer).collect())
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

async fn subnet(account: &Account, machine: &MachineOrder) -> Result<Option<Subnet>, ProviderError> {
    let Some(id) = machine.launch::<Launch>(PROVIDER)?.and_then(|launch| launch.subnet.as_deref()) else { return Ok(None) };
    let read = async || {
        let answer = Client::new(account.config()).describe_subnets().subnet_ids(id).send().await.map_err(read_error)?;
        Ok(answer.subnets.unwrap_or_default().into_iter().next())
    };
    account.cache.get(id, read).await
}

// --- [LIMITS]

async fn counted<T>(account: &Account, (service, name): (&str, &str), rows: impl Stream<Item = Result<T, ProviderError>> + Send, at: Timestamp) -> Result<Quota, ProviderError> {
    let (limits, used) = join(account.service_limits(service, at), rows.try_fold(0, |count, _| ready(Ok(count + 1)))).await;
    limits?.count(name, None, Some(used?), Some(1))
}

async fn on_demand(account: &Account, size: &str, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
    let (limits, spec) = join(account.service_limits("ec2", at), instance_type(account, account.region()?, size)).await;
    let (limits, spec) = (limits?, spec?);
    if !sells_on_demand(&spec) {
        return Ok(Partial::default());
    }
    let name = on_demand_quota(&limits, size).ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("Service Quotas lists no On-Demand quota for its family")))?;
    let used = running_vcpus(account, |kind| on_demand_quota(&limits, kind) == Some(name)).await?;
    Ok(limits.count(name, None, used, hardware(&spec).vcpus.map(u64::from))?.into())
}

fn on_demand_quota<'limits>(limits: &'limits ServiceLimits, size: &str) -> Option<&'limits str> {
    let family = if size.starts_with('u') { "high memory" } else { size };
    let counting = limits.limits.keys().filter_map(|name| {
        let classes = name.strip_prefix("Running On-Demand ")?.strip_suffix(" instances")?.to_ascii_lowercase();
        let class = classes.split(|letter: char| !letter.is_ascii_alphanumeric()).filter(|class| !class.is_empty() && family.starts_with(class)).map(str::len).max()?;
        Some((class, name.as_str()))
    });
    counting.max_by_key(|(class, _)| *class).map(|(_, name)| name)
}

async fn running_vcpus(account: &Account, is_counted: impl Fn(&str) -> bool + Send) -> Result<Option<u64>, ProviderError> {
    let client = Client::new(account.config());
    let filters = vec![
        Filter::builder().name("instance-state-name").values(InstanceStateName::Pending.as_str()).values(InstanceStateName::Running.as_str()).build(),
        Filter::builder().name("tenancy").values(Tenancy::Default.as_str()).values(Tenancy::Dedicated.as_str()).build(),
    ];
    let launches = items(client.describe_instances().set_filters(Some(filters)).include_managed_resources(true).into_paginator().items().send()).try_collect::<Vec<_>>();
    let (owner, launches, reserved) = join3(account.account_id(), launches, capacity_reservations(&client, None)).await;
    let (owner, launches, reserved) = (owner?, launches?, reserved?);
    let unreserved = launches.iter().flat_map(types::Reservation::instances).filter(|instance| instance.instance_lifecycle().is_none() && instance.capacity_reservation_id().is_none());
    let counted = reserved.iter().filter(|row| row.owner_id() == Some(owner.as_str()) && !is_revocable(row)).filter(|row| {
        use CapacityReservationState::{Active, Assessing, Delayed, Pending, Scheduled};
        matches!(row.state(), Some(Active | Assessing | Delayed | Pending | Scheduled))
    });
    let counted = counted.filter_map(|row| Some((row.instance_type()?, row.total_instance_count().and_then(|count| u64::try_from(count).ok()))));
    let running = unreserved.filter_map(|instance| Some((instance.instance_type()?.as_str(), Some(1_u64)))).chain(counted);
    let groups = running.sorted_by_key(|(kind, _)| *kind).chunk_by(|(kind, _)| *kind);
    let by_size = groups.into_iter().filter(|(kind, _)| is_counted(kind)).map(|(kind, rows)| (kind, rows.map(|(_, count)| count).sum::<Option<u64>>())).collect_vec();
    let specs = instance_types(&client, by_size.iter().map(|&(kind, _)| InstanceType::from(kind)).collect()).await?;
    Ok(by_size.into_iter().map(|(kind, count)| count?.checked_mul(hardware(specs.get(kind)?).vcpus?.into())).sum())
}

async fn capacity_reservations(client: &Client, filters: Option<Vec<Filter>>) -> Result<Vec<CapacityReservation>, ProviderError> {
    items(client.describe_capacity_reservations().set_filters(filters).into_paginator().items().send()).try_collect().await
}

async fn reservations(account: &Account, machine: &MachineOrder, observed: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
    let size = machine.size.name(PROVIDER)?;
    let image = OptionFuture::from(machine.launch::<Launch>(PROVIDER)?.map(|launch| boot_image(account, &launch.image))).await.transpose()?;
    let linux = CapacityReservationInstancePlatform::LinuxUnix;
    let platform = image.as_ref().and_then(Image::platform_details).unwrap_or(linux.as_str());
    let filters = vec![
        filter("state", CapacityReservationState::Active.as_str()),
        filter("instance-type", size),
        filter("instance-platform", platform),
        filter("tenancy", CapacityReservationTenancy::Default.as_str()),
        filter("instance-match-criteria", InstanceMatchCriteria::Open.as_str()),
    ];
    let client = Client::new(account.config());
    let zones = async {
        let subnet = if account.location().zone.is_none() { subnet(account, machine).await? } else { None };
        let named = subnet.into_iter().flat_map(|subnet| [subnet.availability_zone_id, subnet.availability_zone]).flatten();
        Ok::<_, ProviderError>(account.location().zone.clone().into_iter().chain(named).collect_vec())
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

fn is_revocable(row: &CapacityReservation) -> bool { row.interruptible() == Some(true) || row.reservation_type() == Some(&CapacityReservationType::CapacityBlock) }

async fn block_storage(account: &Account, client: Client, disk: &DiskOrder<'_>, at: Timestamp) -> Result<Partial<Quota>, ProviderError> {
    let ((kind, ..), [iops, _]) = (performance(disk.kind.as_ref()), disk.rates());
    let volumes = Volume::list(&client, &[filter("volume-type", kind.as_str())]).try_collect::<Vec<_>>();
    let changing = OptionFuture::from(disk.current.map(async |current| Ok::<_, ProviderError>((current.bytes.div_ceil(GIB), changing_gibibytes(&client, &kind).await?))));
    let (limits, volumes, changing) = join3(account.service_limits("ebs", at), volumes, changing).await;
    let (limits, volumes, changing) = (limits?, volumes?, changing.transpose()?);
    let counted = volumes.iter().filter(|volume| volume.multi_availability_zone_configuration().is_none());
    let used = |measure: fn(&Volume) -> Option<i32>| counted.clone().map(|volume| u64::try_from(measure(volume)?).ok()).sum::<Option<u64>>();
    let find = |subject: &str, unit: &str| {
        limits.limits.keys().find(|name| {
            let named = name.split_once(" for ").filter(|(title, _)| title.strip_prefix("Provisioned ").unwrap_or(title).eq_ignore_ascii_case(subject));
            named.is_some_and(|(_, volumes)| volumes.ends_with(&format!("({kind}) volumes{unit}")))
        })
    };
    let storage = find("storage", ", in GiB").ok_or_else(|| PROVIDER.refuse(&kind, Refusal::Unsupported("Service Quotas lists no storage quota for this kind of disk")))?;
    let storage = limits.count(storage, None, used(Volume::size), Some(disk.added_gibibytes()));
    let further = match changing {
        Some((current, changing)) => find("storage modifications", ", in GiB").map(|name| limits.count(name, None, changing, Some(current))),
        None => find("IOPS", "").filter(|_| iops.is_some()).map(|name| limits.count(name, None, used(Volume::iops), iops)),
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
