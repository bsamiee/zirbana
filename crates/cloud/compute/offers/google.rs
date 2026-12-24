use std::collections::BTreeSet;

use async_trait::async_trait;
use bytesize::{GB, GIB};
use futures::{TryStreamExt, future};
use google_cloud_billing_v1::model::Sku;
use google_cloud_compute_v1::client::{MachineTypes, Zones};
use google_cloud_compute_v1::model::deprecation_status::State;
use google_cloud_compute_v1::model::zone::Status;
use google_cloud_compute_v1::model::{MachineType, machine_type};
use itertools::Itertools;
use jiff::Timestamp;
use oci_spec::image::Arch;
use rust_decimal::Decimal;
use zirbana_accounts::google::{Project, items, optional};
use zirbana_accounts::{ProviderError, Refusal, Scope};
use zirbana_costs::prices::google::{covers, price, skus};
use zirbana_costs::prices::{Measure, Period, Price};

use super::{Availability, Catalog, Location, LocationKind, Offer, Storage};
use crate::hardware::{Hardware, architecture};
use crate::machines::Size;
use crate::machines::google::{PROVIDER, zone_of};
use crate::quotas;
use crate::quotas::{Quota, Reservation};

// --- [VALUES] --------------------------------------------------------------------------

const COMPUTE_ENGINE: &str = "6F81-5844-456A";
const CURRENCY: &str = "USD";

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Catalog for Project {
    async fn offers(&self, size: Option<&Size>, _: Timestamp) -> Result<Vec<Offer>, ProviderError> {
        let (zone, name) = (zone_of(self, self.location())?, size.map(|size| size.name(PROVIDER)).transpose()?);
        let machines = async {
            match name {
                None => {
                    let types = self.client.open(MachineTypes::builder()).await?.list().set_project(&self.id).set_zone(zone);
                    items(types.by_item()).map_ok(|machine| (machine, None)).try_collect().await.map_err(ProviderError::sdk(PROVIDER, "list the Compute Engine machine types"))
                }
                Some(name) => {
                    let custom = || Some((custom_machine_type(name)?, Some(format!("Compute Engine does not list custom machine type {name}, so its shape and zone are unconfirmed"))));
                    Ok(machine_type(self, zone, name).await?.map(|machine| (machine, None)).or_else(custom).into_iter().collect())
                }
            }
        };
        let status = async {
            let found = self.client.open(Zones::builder()).await?.get().set_project(&self.id).set_zone(zone).send().await;
            found.map(|found| found.status).map_err(ProviderError::sdk(PROVIDER, "read the Compute Engine zone"))
        };
        let (machines, status, catalog) = Box::pin(future::join3(machines, status, skus(&self.client, COMPUTE_ENGINE, CURRENCY))).await;
        let machines: Vec<(MachineType, Option<String>)> = machines?;
        let meters = catalog.as_ref().map(|skus| meters(skus, region(zone)));
        let offers = machines.into_iter().map(|(machine, unlisted)| {
            let availability = match (machine.deprecated.as_ref().and_then(|deprecation| deprecation.state.as_ref()), status.as_ref()) {
                (Some(State::Obsolete | State::Deleted), _) | (_, Ok(Some(Status::Down))) => Availability::Unavailable,
                (None | Some(State::Active | State::Deprecated), Ok(Some(Status::Up))) if unlisted.is_none() => Availability::Offered,
                _ => Availability::Unknown,
            };
            let hardware = hardware(&machine);
            let limit = machine.maximum_persistent_disks_size_gb.and_then(|maximum| u64::try_from(maximum).ok()?.checked_mul(GIB));
            let quoted = match meters.as_ref() {
                Ok(meters) => hourly(meters, &machine, &hardware),
                Err(error) => Err(error.to_string()),
            };
            let shared = (machine.is_shared_cpu == Some(true)).then(|| "Compute Engine reports shared vCPUs without a sustained capacity guarantee".to_owned());
            Offer {
                provider: PROVIDER,
                name: machine.name.unwrap_or_default(),
                hardware,
                storage: limit.map(|total_bytes| Storage::AttachmentLimit { total_bytes, devices: machine.maximum_persistent_disks.and_then(|count| count.try_into().ok()) }),
                locations: [Location { kind: LocationKind::Zone { region: Some(region(zone).to_owned()) }, id: zone.to_owned(), availability }].into(),
                prices: quoted.iter().cloned().collect(),
                warnings: status.as_ref().err().map(ToString::to_string).into_iter().chain(unlisted).chain(shared).collect(),
                price_warnings: quoted.err().into_iter().collect(),
                ..
            }
        });
        Ok(offers.collect())
    }

    async fn quotas(&self, size: &Size, at: Timestamp) -> Result<Vec<Result<Quota, ProviderError>>, ProviderError> {
        let (name, zone) = (size.name(PROVIDER)?, zone_of(self, self.location())?);
        let machine = machine_type(self, zone, name).await?.or_else(|| custom_machine_type(name)).ok_or_else(|| PROVIDER.refuse(name, Refusal::Unsupported("the zone lists no such machine type")))?;
        quotas::google::read(self, region(zone), &machine, at).await
    }

    async fn reservations(&self, size: &Size, at: Timestamp) -> Result<Vec<Reservation>, ProviderError> {
        let (name, zone) = (size.name(PROVIDER)?, zone_of(self, self.location())?);
        let accelerators = machine_type(self, zone, name).await?.map_or_default(|machine| machine.accelerators);
        quotas::google::reservations(self, zone, name, &accelerators, at).await
    }

    async fn storage_prices(&self, kind: Option<&str>, _: Timestamp) -> Result<Vec<Price>, ProviderError> {
        let region = region(zone_of(self, self.location())?);
        let group = match kind.unwrap_or("pd-standard") {
            "pd-standard" => "PDStandard",
            "pd-ssd" => "SSD",
            kind => return Err(PROVIDER.refuse(kind, Refusal::Unsupported("the catalog groups no single rate under this disk type"))),
        };
        let catalog = skus(&self.client, COMPUTE_ENGINE, CURRENCY).await?;
        let sold = catalog.iter().filter(|sku| on_demand_group(sku) == Some(group) && covers(sku, region) && !sku.description.contains("Regional"));
        Ok(sold.filter_map(|sku| price(sku).ok()).filter(|price| (price.measure, price.period) == (Measure::Gibibyte, Period::Month)).collect())
    }
}

fn region(zone: &str) -> &str { zone.rsplit_once('-').map_or(zone, |(region, _)| region) }

// --- [PRICES]

fn on_demand_group(sku: &Sku) -> Option<&str> { sku.category.as_ref().filter(|category| category.usage_type == "OnDemand").map(|category| category.resource_group.as_str()) }

struct Meter<'catalog> {
    subject: &'catalog str,
    group: &'catalog str,
    sku: &'catalog Sku,
}

impl Meter<'_> {
    fn hourly_cost(&self, quantity: Decimal) -> Result<Decimal, String> {
        let Price { amount, measure, .. } = price(self.sku).map_err(|error| error.to_string())?;
        let unit = match measure {
            Measure::Item => 1,
            Measure::Gibibyte => GIB,
            Measure::Gigabyte => GB,
        };
        amount.checked_mul(quantity).map(|cost| cost / Decimal::from(unit)).ok_or_else(|| format!("{}: hourly cost out of range", self.subject))
    }
}

fn meters<'catalog>(skus: &'catalog [Sku], region: &str) -> Vec<Meter<'catalog>> {
    let compute = skus.iter().filter(|sku| sku.category.as_ref().is_some_and(|category| category.resource_family == "Compute") && covers(sku, region));
    let hourly = compute.filter(|sku| price(sku).map_or(true, |price| price.period == Period::Hour));
    hourly.filter_map(|sku| Some(Meter { subject: sku.description.split_once(" running in ")?.0, group: on_demand_group(sku)?, sku })).collect()
}

fn hourly(meters: &[Meter<'_>], machine: &MachineType, hardware: &Hardware) -> Result<Price, String> {
    let name = machine.name.as_deref().unwrap_or_default();
    if let Some(count) = machine.bundled_local_ssds.as_ref().and_then(|disks| disks.partition_count).filter(|&count| count > 0) {
        return Err(format!("{name} bundles {count} local SSD partitions of unreported billed capacity"));
    }
    let parts = components(meters, name, machine, hardware).ok_or_else(|| format!("The regional catalog has no unique on-demand price for every part of {name}"))?;
    let amount = parts.iter().map(|(meter, quantity)| meter.hourly_cost(*quantity)).sum::<Result<_, _>>()?;
    let product = format!("{name} ({})", parts.iter().map(|(meter, _)| meter.subject).format(", "));
    Ok(Price { product, currency: CURRENCY.to_owned(), amount, period: Period::Hour, .. })
}

fn components<'meters>(meters: &'meters [Meter<'meters>], name: &str, machine: &MachineType, hardware: &Hardware) -> Option<Vec<(&'meters Meter<'meters>, Decimal)>> {
    let only = |select: &dyn Fn(&Meter<'_>) -> bool| meters.iter().filter(|meter| select(meter)).exactly_one().ok();
    if matches!(name, "f1-micro" | "g1-small") {
        let group = name.replace('-', "");
        return Some(vec![(only(&|meter| meter.group.eq_ignore_ascii_case(&group))?, Decimal::ONE)]);
    }
    let cores = match shared_cores(name) {
        Some(fraction) => fraction,
        None if machine.is_shared_cpu == Some(true) => return None,
        None => Decimal::from(hardware.vcpus?),
    };
    let memory = Decimal::from(hardware.memory_bytes?);
    let series = name.split('-').next()?;
    let normal = match (name.ends_with("-ext"), series) {
        (false, _) => memory,
        (true, "n1" | "custom") => (cores * Decimal::new(65, 1) * Decimal::from(GIB)).min(memory),
        (true, _) => return None,
    };
    let families = meters.iter().filter_map(|meter| Some((specificity(name, series, meter.subject.strip_suffix(" Core")?)?, meter)));
    let (_, core) = families.max_set_by_key(|(specificity, _)| *specificity).into_iter().exactly_one().ok()?;
    let family = core.subject.strip_suffix("Core")?;
    let ram = only(&|meter| meter.subject.strip_suffix("Ram") == Some(family))?;
    let extended = (memory > normal).then(|| Some((only(&|meter| meter.subject == "Custom Extended Instance Ram")?, memory - normal)));
    let premiums = (series == "m2").then(|| {
        let premium = |part: &str, quantity| Some((only(&|meter| meter.subject.strip_prefix("Memory Optimized Upgrade Premium for Memory-optimized Instance ") == Some(part))?, quantity));
        [premium("Core", cores), premium("Ram", memory)]
    });
    let model = |text: &str| text.to_ascii_lowercase().split(['-', ' ']).filter(|word| !matches!(*word, "tesla" | "gpu" | "")).map(str::to_owned).collect::<BTreeSet<_>>();
    let cards = machine.accelerators.iter().map(|unit| {
        let wanted = model(unit.guest_accelerator_type.as_deref()?);
        Some((only(&|meter| meter.group == "GPU" && model(meter.subject) == wanted)?, unit.guest_accelerator_count?.into()))
    });
    [Some((core, cores)), Some((ram, normal))].into_iter().chain(extended).chain(premiums.into_iter().flatten()).chain(cards).collect()
}

fn specificity(name: &str, series: &str, family: &str) -> Option<usize> {
    let custom = name.contains("custom-");
    match series {
        "c2" => matches!(family, "Compute optimized" | "Compute optimized Instance").then_some(0),
        "m1" | "m2" => (family == "Memory-optimized Instance").then_some(0),
        "custom" | "n1" if custom => (family == "Custom Instance").then_some(0),
        _ => {
            let text = family.strip_suffix("Instance")?.to_ascii_lowercase();
            let mut words = text.split_whitespace();
            let prefix = words.next()?.replace('-', "");
            let compatible = name.replace('-', "").starts_with(&prefix) && prefix.starts_with(series);
            (compatible && words.clone().any(|word| word == "custom") == custom && !words.any(|word| matches!(word, "sole" | "extended"))).then_some(prefix.len())
        }
    }
}

fn shared_cores(name: &str) -> Option<Decimal> {
    let kind = name.strip_prefix("e2-")?;
    match kind.strip_prefix("custom-").unwrap_or(kind).split('-').next()? {
        "micro" => Some(Decimal::new(25, 2)),
        "small" => Some(Decimal::new(5, 1)),
        "medium" => Some(Decimal::ONE),
        _ => None,
    }
}

// --- [SPECIFICATIONS]

pub(crate) async fn machine_type(project: &Project, zone: &str, name: &str) -> Result<Option<MachineType>, ProviderError> {
    let read = async || {
        let types = project.client.open(MachineTypes::builder()).await?;
        optional(types.get().set_project(&project.id).set_zone(zone).set_machine_type(name).send().await, "read the Compute Engine machine type")
    };
    project.client.cached(&format!("{}/{zone}/{name}", project.id), read).await
}

pub(crate) fn custom_machine_type(name: &str) -> Option<MachineType> {
    let (_, shape) = name.split_once("custom-")?;
    let (cpus, memory) = shape.strip_suffix("-ext").unwrap_or(shape).split_once('-')?;
    let shared = shared_cores(name).is_some();
    let cpus = if shared { 2 } else { cpus.parse().ok()? };
    Some(MachineType::new().set_name(name).set_guest_cpus(cpus).set_memory_mb(memory.parse::<i32>().ok()?).set_is_shared_cpu(shared))
}

pub(crate) fn hardware(found: &MachineType) -> Hardware {
    let architectures = found.architecture.iter().filter_map(|arch| match arch {
        machine_type::Architecture::Arm64 => Some(Arch::ARM64),
        machine_type::Architecture::X8664 => Some(Arch::Amd64),
        machine_type::Architecture::Unspecified => None,
        other => other.name().map(architecture),
    });
    Hardware {
        gpus: found.accelerators.iter().try_fold(0_u32, |total, unit| total.checked_add(unit.guest_accelerator_count?.try_into().ok()?)),
        architectures: architectures.collect(),
        ..Hardware::sized(found.guest_cpus, found.memory_mb)
    }
}
