use core::iter;
use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana::errors::{InvalidValue, Refusal, Site, Subject, repeated};
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::provider::aws;
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana_postgres::connection::ADMINISTRATOR;

use super::{Instance, ServicePlacement, Share, ShareKind};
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

#[derive(PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
enum Claim<'instance> {
    #[display("the service name `{_0}`")]
    Service(Name),
    #[display("the name `{name}` at {within}")]
    Object { within: String, name: &'instance str },
    #[display("the login `{login}` at `{server}`")]
    Login { server: &'instance Name, login: String },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn spelled(owner: &Address, separator: &str) -> String { owner.segments().iter().filter_map(Segment::name).map(|name| name.to_string().replace('_', separator)).join(separator).to_ascii_lowercase() }

#[must_use]
pub fn resource_name(owner: &Address, category: ServiceKind) -> String { spelled(owner, &interface(category).separator.to_string()) }

pub(crate) fn sender_role(sender: &Address) -> String { resource_name(sender, ServiceKind::Resource(ResourceKind::Postgres)) }

fn companion(category: ServiceKind) -> Option<&'static str> { (category == ServiceKind::Resource(ResourceKind::Postgres)).then_some(POOLER) }

pub(super) fn derived(category: ServiceKind, owner: Option<&Address>) -> Result<Name, InvalidValue> {
    let service = instance(category);
    let claim = owner.map(|owner| format!("{}-{}", owner.parent().map_or("shared", |_| "app"), spelled(owner, "-")));
    claim.map_or_else(|| Ok(service.clone()), |claim| Name::derived(&service, &claim, companion(category)))
}

// --- [COLLISIONS]

pub(super) fn site(declared: Option<&Id<{ Kind::Instance }>>, shares: &[Share], within: &Subject) -> Site {
    let owner = || shares.first().map(|share| Site::from(share.owner.clone()));
    declared.map(Site::from).or_else(owner).unwrap_or_else(|| Site::from(within.clone()))
}

pub(crate) fn collisions<P: ServicePlacement>(instances: &[Instance<P>], within: &Subject) -> Vec<Refusal> {
    let services = instances.iter().flat_map(|instance| {
        let pooler = companion(instance.category).filter(|_| instance.placed.engine().is_some()).map(|suffix| Name::try_new(format!("{}-{suffix}", instance.name())));
        let site = || instance.site(within);
        iter::chain([Ok(instance.name().clone())], pooler).map(|name| name.map(|name| (Claim::Service(name), site())).map_err(|invalid| site().refuse(invalid.to_string()))).collect_vec()
    });
    let (services, long): (Vec<_>, Vec<_>) = services.partition_result();
    let shares = instances.iter().flat_map(|instance| {
        let server = instance.name();
        let scope = match instance.placed.provider().filter(|_| instance.category == ServiceKind::Resource(ResourceKind::Bucket)) {
            Some(HostedService::AwsObjectStorage(_)) => "Amazon S3".to_owned(),
            Some(HostedService::DigitaloceanSpaces(spaces)) => format!("DigitalOcean Spaces in {}", spaces.region),
            Some(offering) => offering.to_string(),
            None => format!("`{server}`"),
        };
        instance.shares.iter().flat_map(move |share| {
            let is_exclusive = !share.is_read() || matches!(share.kind, ShareKind::Database { .. });
            let object = is_exclusive.then(|| (Claim::Object { within: scope.clone(), name: share.object() }, Site::from(share.owner.clone())));
            iter::chain(object, share.logins().map(move |(holder, login)| (Claim::Login { server, login }, Site::from(holder.clone()))))
        })
    });
    let clashes = repeated(services.into_iter().chain(shares), |claim| format!("{claim} also belongs to"));
    let clashes = clashes.into_iter().unique_by(|Refusal { at, related, .. }| iter::chain([at], related).join(" "));
    let clashes = clashes.map(|refusal| Refusal { reason: format!("{} {}", refusal.reason, refusal.related.iter().format(", ")).into(), ..refusal });
    let requested = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance.placed.provider(), share)));
    let reserved = requested.filter_map(|(offering, Share { owner, kind, native_name, origin, .. })| {
        let reason = match (offering, kind) {
            (Some(HostedService::AwsObjectStorage(_)), _) if *origin == Origin::Create && aws::reserves_bucket_name(native_name) => format!("Amazon S3 reserves the bucket name `{native_name}`"),
            (_, ShareKind::Database { .. }) if native_name == ADMINISTRATOR || native_name.starts_with("pg_") =>
                format!("PostgreSQL reserves the login `{native_name}`, which `adopt` takes over with the database. `existing` gives the app a login of its own"),
            _ => return None,
        };
        Some(Site::from(owner.clone()).refuse(reason))
    });
    long.into_iter().chain(reserved).chain(clashes).collect()
}
