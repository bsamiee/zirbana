use core::iter;
use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana::errors::{InvalidValue, Refusal, Site, Subject, repeated};
use zirbana::hosting::{HostedService, ServiceKind};
use zirbana::names::Name;
use zirbana::provider::aws;
use zirbana::reference::{Address, Id, Kind, Segment};

use super::{Instance, ServicePlacement, Share};
use crate::catalog::{instance, interface};
use crate::postgres::POOLER;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeNames {
    pub instances: BTreeMap<Address, Name>,
    pub resources: BTreeMap<Address, String>,
}

impl NativeNames {
    #[must_use]
    pub fn resource(&self, owner: &Address, category: ServiceKind) -> String { self.resources.get(owner).cloned().unwrap_or_else(|| resource_name(owner, category)) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn resource_name(owner: &Address, category: ServiceKind) -> String {
    let native_name = match owner.segments() {
        [Segment::App(app), request] => {
            let separator = interface(category).separator;
            format!("{app}{separator}{}", request.name().into_iter().format("").to_string().replace('_', &separator.to_string()).to_ascii_lowercase())
        }
        shared => shared.iter().filter_map(Segment::name).format("").to_string(),
    };
    match (category, native_name.strip_prefix("pg_")) {
        (ServiceKind::RelationalDatabase | ServiceKind::Stream, Some(name)) => format!("_pg{name}"),
        _ => native_name,
    }
}

pub(crate) fn sender_role(sender: &Address) -> String { resource_name(sender, ServiceKind::RelationalDatabase) }

pub(super) fn site(declared: Option<&Id<{ Kind::Instance }>>, shares: &[Share], within: &Subject) -> Site {
    let owner = || shares.first().map(|share| Site::from(share.owner.clone()));
    declared.map(Site::from).or_else(owner).unwrap_or_else(|| Site::from(within.clone()))
}

fn pooler(category: ServiceKind, name: &str) -> Option<String> { (category == ServiceKind::RelationalDatabase).then(|| format!("{name}-{POOLER}")) }

pub(super) fn derived(category: ServiceKind, owner: Option<&Address>) -> Result<Name, InvalidValue> {
    let service = instance(category);
    let Some(owner) = owner else { return Ok(service) };
    let claim = match owner.segments() {
        [Segment::App(app), request] => format!("app-{app}-{}", request.name().into_iter().format("")).replace('_', "-").to_ascii_lowercase(),
        shared => format!("shared-{}", shared.iter().filter_map(Segment::name).format("-")),
    };
    Name::derived(&service, &claim, (category == ServiceKind::RelationalDatabase).then_some(POOLER))
}

pub(crate) fn collisions<P: ServicePlacement>(instances: &[Instance<P>], within: &Subject) -> Vec<Refusal> {
    let claims = instances.iter().flat_map(|instance| {
        let name = instance.name();
        let pooled = pooler(instance.category, name.as_ref()).filter(|_| instance.placed.engine().is_some());
        iter::once((name.to_string(), instance.site(within))).chain(pooled.map(|unit| (unit, instance.site(within))))
    });
    let shares = instances.iter().flat_map(|instance| {
        let namespace = match instance.placed.provider().filter(|_| instance.category == ServiceKind::ObjectStorage) {
            Some(HostedService::AwsObjectStorage(_)) => "Amazon S3".to_owned(),
            Some(HostedService::DigitaloceanSpaces(spaces)) => format!("DigitalOcean Spaces in {}", spaces.region),
            Some(offering) => offering.to_string(),
            None => format!("`{}`", instance.name()),
        };
        instance.shares.iter().filter(|share| !share.is_read()).map(move |share| ((namespace.clone(), &share.native_name), Site::from(share.owner.clone())))
    });
    let reserved = instances.iter().filter(|instance| matches!(instance.placed.provider(), Some(HostedService::AwsObjectStorage(_)))).flat_map(|instance| {
        instance
            .shares
            .iter()
            .filter(|share| aws::reserves_bucket_name(&share.native_name))
            .map(|share| Site::from(share.owner.clone()).refuse(format!("Amazon S3 reserves the bucket name {} in its global namespace", share.native_name)))
    });
    let names = repeated(claims, |name| format!("another instance is named `{name}`"));
    let long = instances.iter().filter(|instance| instance.placed.engine().is_some()).filter_map(|instance| {
        let invalid = Name::try_new(pooler(instance.category, instance.name().as_ref())?).err()?;
        Some(instance.site(within).refuse(invalid.to_string()))
    });
    long.chain(reserved).chain(names).chain(repeated(shares, |(namespace, native_name)| format!("another resource is named `{native_name}` at {namespace}"))).collect()
}
