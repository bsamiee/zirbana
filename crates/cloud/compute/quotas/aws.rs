use core::{future::ready, iter};

use async_trait::async_trait;
use aws_sdk_ec2::Client;
use aws_sdk_ec2::types::{
    self, CapacityReservation, CapacityReservationInstancePlatform, CapacityReservationState, CapacityReservationTenancy, CapacityReservationType, Filter, Image, InstanceMatchCriteria,
    InstanceStateName, InstanceType, Subnet, Tenancy, Volume, VolumeModificationState, VolumeType,
};
use aws_sdk_servicequotas::types::ServiceQuota;
use bytesize::GIB;
use futures::future::{OptionFuture, join, join3};
use futures::{Stream, StreamExt, TryFutureExt, TryStreamExt, stream, stream::BoxStream};
use itertools::Itertools;
use jiff::Timestamp;
use rust_decimal::prelude::ToPrimitive;
use zirbana_accounts::aws::ec2::filter;
use zirbana_accounts::aws::{Account, items, read_error};
use zirbana_accounts::quotas::{Quota, QuotaScope};
use zirbana_accounts::{ProviderError, Refusal, Scope};

use super::{Allowance, DiskOrder, MachineOrder, Order, Reservation};
use crate::addresses::AddressFamily;
use crate::hardware::aws::{boot_image, instance_type, instance_types, sells_on_demand, vcpus};
use crate::machines::aws::{Launch, PROVIDER, performance};

// --- [TYPES] ---------------------------------------------------------------------------

struct Count {
    name: String,
    limit: Option<u64>,
    used: Option<u64>,
    required: Option<u64>,
}

impl Count {
    fn new(quota: &ServiceQuota, used: Option<u64>, required: Option<u64>) -> Self {
        Self { name: quota.quota_name().unwrap_or_default().to_owned(), limit: quota.value().and_then(|limit| limit.to_u64()), used, required }
    }

    fn of_gibibytes(quota: &ServiceQuota, used: Option<u64>, required: u64) -> Self {
        let limit = quota.value().and_then(|tebibytes| (tebibytes * 1024.0).to_u64());
        Self { name: quota.quota_name().unwrap_or_default().replace("TiB", "GiB"), limit, used, required: Some(required) }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Allowance for Account {
    fn quotas<'order>(&'order self, order: Order<'order>, at: Timestamp) -> BoxStream<'order, Result<Quota, ProviderError>> {
        let read = async move {
            let client = Client::new(self.config());
            let snapshots = || {
                let snapshots = client.describe_snapshots().owner_ids("self").max_results(1000).into_paginator().items().send();
                counted(self, ("ebs", "Snapshots per Region"), items(snapshots, "list the EBS snapshots"))
            };
            let counts = async {
                match order {
                    Order::Server(machine) => on_demand(self, &client, machine.size.name(PROVIDER)?).await,
                    Order::Disk(disk) => block_storage(self, &client, &disk).await,
                    Order::Snapshot => Ok(vec![snapshots().await?]),
                    Order::Image => {
                        let images = client.describe_images().owners("self").include_disabled(true).max_results(1000).into_paginator().items().send();
                        let (images, snapshots) = join(counted(self, ("ec2", "AMIs"), items(images, "list the AMIs of the account")), snapshots()).await;
                        Ok(vec![images?, snapshots?])
                    }
                    Order::PublicAddress | Order::Address(AddressFamily::Ipv6(_)) => Ok(Vec::new()),
                    Order::Address(AddressFamily::Ipv4) => {
                        let read = client.describe_addresses().send().map_err(read_error("list the Elastic IPs"));
                        let addresses = read.map_ok(|answer| stream::iter(answer.addresses.unwrap_or_default()).map(Ok::<_, ProviderError>)).try_flatten_stream();
                        let addresses = addresses.try_filter(|address| ready(address.public_ipv4_pool().is_none_or(|pool| pool == "amazon")));
                        Ok(vec![counted(self, ("ec2", "EC2-VPC Elastic IPs"), addresses).await?])
                    }
                }
            };
            let (owner, counts) = join(self.account(), counts).await;
            let account = owner?.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the account"))?;
            let scope = QuotaScope { provider: PROVIDER, account, region: Some(self.region()?.to_owned()) };
            let quota = move |Count { name, limit, used, required }| {
                let quota = scope.quota(&name, used, limit, required, at)?;
                Ok(Quota { counts_reservations: matches!(order, Order::Server(_)), ..quota })
            };
            Ok::<_, ProviderError>(stream::iter(counts?).map(quota))
        };
        read.try_flatten_stream().boxed()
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
        let (open, zones) = join(capacity_reservations(&client, Some(filters)), zones(self, machine)).await;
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

// --- [LOCATIONS]

pub(crate) async fn subnet(account: &Account, machine: &MachineOrder<'_>) -> Result<Option<Subnet>, ProviderError> {
    let id = machine.network.map(|network| network.subnet.as_str()).or_else(|| machine.launch::<Launch>()?.subnet.as_deref());
    let Some(id) = id else { return Ok(None) };
    let read = async || {
        let answer = Client::new(account.config()).describe_subnets().subnet_ids(id).send().await.map_err(read_error("read the subnet of the instance"))?;
        Ok(answer.subnets.unwrap_or_default().into_iter().next())
    };
    account.cache.get(id, read).await
}

async fn zones(account: &Account, machine: &MachineOrder<'_>) -> Result<Vec<String>, ProviderError> {
    match account.location().zone.clone() {
        Some(zone) => Ok(vec![zone]),
        None => Ok(subnet(account, machine).await?.into_iter().flat_map(|subnet| [subnet.availability_zone_id, subnet.availability_zone]).flatten().collect()),
    }
}

// --- [LIMITS]

fn limit(quotas: &[ServiceQuota], is_named: impl Fn(&str) -> bool) -> Option<&ServiceQuota> { quotas.iter().find(|quota| quota.quota_name().is_some_and(&is_named)) }

async fn counted<T>(account: &Account, (service, name): (&str, &str), rows: impl Stream<Item = Result<T, ProviderError>> + Send) -> Result<Count, ProviderError> {
    let (quotas, used) = join(account.service_quotas(service), rows.try_fold(0, |count, _| ready(Ok(count + 1)))).await;
    let quotas = quotas?;
    let quota = limit(&quotas, |listed| listed == name).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("Service Quotas lists no quota of this name")))?;
    Ok(Count::new(quota, Some(used?), Some(1)))
}

// --- [MACHINES]

async fn on_demand(account: &Account, client: &Client, size: &str) -> Result<Vec<Count>, ProviderError> {
    let (quotas, spec) = join(account.service_quotas("ec2"), instance_type(account, account.region()?, size)).await;
    let (quotas, spec) = (quotas?, spec?.ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("the region lists no such instance type")))?);
    if !sells_on_demand(&spec) {
        return Ok(Vec::new());
    }
    let quota = on_demand_quota(&quotas, size).ok_or_else(|| PROVIDER.refuse(size, Refusal::Unsupported("Service Quotas lists no On-Demand quota for its family")))?;
    let is_counted = |kind: &str| on_demand_quota(&quotas, kind).is_some_and(|counted| counted.quota_code == quota.quota_code);
    let used = running_vcpus(account, client, is_counted).await?;
    Ok(vec![Count::new(quota, used, vcpus(&spec))])
}

fn on_demand_quota<'quotas>(quotas: &'quotas [ServiceQuota], size: &str) -> Option<&'quotas ServiceQuota> {
    let family = if size.starts_with('u') { "high memory" } else { size };
    let counting = quotas.iter().filter_map(|quota| {
        let classes = quota.quota_name()?.strip_prefix("Running On-Demand ")?.strip_suffix(" instances")?.to_ascii_lowercase();
        let class = classes.split(|letter: char| !letter.is_ascii_alphanumeric()).filter(|class| !class.is_empty() && family.starts_with(class)).map(str::len).max()?;
        Some((class, quota))
    });
    counting.max_by_key(|(class, _)| *class).map(|(_, quota)| quota)
}

async fn running_vcpus(account: &Account, client: &Client, is_counted: impl Fn(&str) -> bool + Send) -> Result<Option<u64>, ProviderError> {
    let filters = vec![
        Filter::builder().name("instance-state-name").values(InstanceStateName::Pending.as_str()).values(InstanceStateName::Running.as_str()).build(),
        Filter::builder().name("tenancy").values(Tenancy::Default.as_str()).values(Tenancy::Dedicated.as_str()).build(),
    ];
    let launches = client.describe_instances().set_filters(Some(filters)).include_managed_resources(true).max_results(1000).into_paginator().items().send();
    let launches = items(launches, "list the running EC2 instances").try_collect::<Vec<_>>();
    let (owner, launches, reserved) = join3(account.account(), launches, capacity_reservations(client, None)).await;
    let (owner, launches, reserved) = (owner?, launches?, reserved?);
    let unreserved = launches.iter().flat_map(types::Reservation::instances).filter(|instance| instance.instance_lifecycle().is_none() && instance.capacity_reservation_id().is_none());
    let counted = reserved.iter().filter(|row| row.owner_id() == owner.as_deref() && !is_revocable(row)).filter(|row| {
        use CapacityReservationState::{Active, Assessing, Delayed, Pending, Scheduled};
        matches!(row.state(), Some(Active | Assessing | Delayed | Pending | Scheduled))
    });
    let counted = counted.filter_map(|row| Some((row.instance_type()?, row.total_instance_count().and_then(|count| u64::try_from(count).ok()))));
    let running = unreserved.filter_map(|instance| Some((instance.instance_type()?.as_str(), Some(1)))).chain(counted).filter(|(kind, _)| is_counted(kind)).collect_vec();
    let specs = instance_types(client, running.iter().map(|&(kind, _)| kind).unique().map(InstanceType::from).collect()).await?;
    Ok(running.iter().map(|&(kind, count)| count?.checked_mul(vcpus(specs.get(kind)?)?)).sum())
}

async fn capacity_reservations(client: &Client, filters: Option<Vec<Filter>>) -> Result<Vec<CapacityReservation>, ProviderError> {
    let reservations = client.describe_capacity_reservations().set_filters(filters).max_results(1000).into_paginator().items().send();
    items(reservations, "list the EC2 Capacity Reservations").try_collect().await
}

fn is_revocable(row: &CapacityReservation) -> bool { row.interruptible() == Some(true) || row.reservation_type() == Some(&CapacityReservationType::CapacityBlock) }

// --- [DISKS]

async fn block_storage(account: &Account, client: &Client, disk: &DiskOrder<'_>) -> Result<Vec<Count>, ProviderError> {
    let (kind, iops, _) = performance(disk.kind);
    let volumes = client.describe_volumes().filters(filter("volume-type", kind.as_str())).max_results(1000).into_paginator().items().send();
    let volumes = items(volumes, "list the EBS volumes").try_collect::<Vec<_>>();
    let changing = OptionFuture::from(disk.current.map(async |current| Ok::<_, ProviderError>((current.bytes.div_ceil(GIB), changing_gibibytes(client, &kind).await?))));
    let (quotas, volumes, changing) = join3(account.service_quotas("ebs"), volumes, changing).await;
    let (quotas, volumes, changing) = (quotas?, volumes?, changing.transpose()?);
    let counted = volumes.iter().filter(|volume| volume.multi_availability_zone_configuration().is_none());
    let used = |measure: fn(&Volume) -> Option<i32>| counted.clone().map(|volume| u64::try_from(measure(volume)?).ok()).sum::<Option<u64>>();
    let find = |subject: &str, unit: &str| {
        limit(&quotas, |name| {
            let named = name.split_once(" for ").filter(|(title, _)| title.strip_prefix("Provisioned ").unwrap_or(title).eq_ignore_ascii_case(subject));
            named.is_some_and(|(_, volumes)| volumes.ends_with(&format!("({kind}) volumes{unit}")))
        })
    };
    let storage = find("storage", ", in TiB").ok_or_else(|| PROVIDER.refuse(&kind, Refusal::Unsupported("Service Quotas lists no storage quota for this kind of disk")))?;
    let storage = Count::of_gibibytes(storage, used(Volume::size), disk.added_gibibytes());
    let further = match changing {
        Some((current, changing)) => find("storage modifications", ", in TiB").map(|quota| Count::of_gibibytes(quota, changing, current)),
        None => find("IOPS", "").zip(iops).map(|(quota, required)| Count::new(quota, used(Volume::iops), required.try_into().ok())),
    };
    Ok(iter::once(storage).chain(further).collect())
}

async fn changing_gibibytes(client: &Client, kind: &VolumeType) -> Result<Option<u64>, ProviderError> {
    let [modifying, optimizing] = [VolumeModificationState::Modifying, VolumeModificationState::Optimizing];
    let unfinished = Filter::builder().name("modification-state").values(modifying.as_str()).values(optimizing.as_str()).build();
    let changes = client.describe_volumes_modifications().filters(unfinished).filters(filter("original-volume-type", kind.as_str())).into_paginator().items().send();
    let changes = items(changes, "list the changes of EBS volumes").try_collect::<Vec<_>>().await?;
    Ok(changes.iter().map(|change| u64::try_from(change.original_size()?).ok()).sum())
}
