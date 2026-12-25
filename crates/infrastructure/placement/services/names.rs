use core::iter;
use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana::errors::{Refusal, Site, Subject, repeated};
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::names::Name;
use zirbana::provider::aws;
use zirbana::reference::{Address, Origin, Segment};
use zirbana_postgres::connection::ADMINISTRATOR;
use zirbana_postgres::pgbouncer;
use zirbana_postgres::server::MAX_IDENTIFIER_LENGTH;

use super::{Instance, ServicePlacement, Share, ShareKind};
use crate::catalog::{instance, interface};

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
    #[display("the queue or stream name `{_0}`")]
    Message(&'instance str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn spelled(owner: &Address, separator: &str) -> String { owner.segments().iter().filter_map(Segment::name).map(|name| name.to_string().replace('_', separator)).join(separator).to_ascii_lowercase() }

#[must_use]
pub fn resource_name(owner: &Address, category: ServiceKind) -> String { spelled(owner, &interface(category).separator.to_string()) }

pub(crate) fn sender_role(sender: &Address) -> String { resource_name(sender, ServiceKind::Resource(ResourceKind::Postgres)) }

fn companion(category: ServiceKind) -> Option<&'static str> { (category == ServiceKind::Resource(ResourceKind::Postgres)).then_some(pgbouncer::NAME) }

#[expect(clippy::expect_used, reason = "A category's word, `-` and the 32 digits of a digest are a name, with room for the pooler's suffix")]
pub(super) fn derived(category: ServiceKind, claim: &str) -> Name { Name::derived(&instance(category), claim, companion(category)).expect("a category's word and a digest") }

pub(super) fn server(category: ServiceKind, owner: &Address) -> Name { derived(category, &format!("{}-{}", owner.parent().map_or("shared", |_| "app"), spelled(owner, "-"))) }

// --- [REFUSALS]

fn unusable<P: ServicePlacement>(instance: &Instance<P>, share: &Share) -> impl Iterator<Item = Refusal> {
    let object = share.object();
    let own = if matches!(share.kind, ShareKind::Bucket(_)) { object } else { share.native_name.as_str() };
    let reserved = match (instance.placed.provider(), &share.kind) {
        (Some(HostedService::AwsObjectStorage(_)), _) if share.origin == Origin::Create && aws::reserves_bucket_name(own) => Some(format!("Amazon S3 reserves the bucket name `{own}`")),
        (_, ShareKind::Database { .. }) if matches!(object, "." | "..") || object.contains(['/', '?', '#', '\t', '\n', '\r']) =>
            Some(format!("connection URLs cannot name the database {object:?}, because clients read `/`, `?`, `#`, line breaks and lone dots there in different ways")),
        (None, ShareKind::Database { .. }) if object == pgbouncer::NAME => Some(format!("pool URLs cannot name the database `{object}`, because PgBouncer opens its console under that name")),
        (_, ShareKind::Database { .. }) if own == ADMINISTRATOR || own.starts_with("pg_") =>
            Some(format!("PostgreSQL reserves the login `{own}`, which `adopt` takes over with the database. `existing` gives the app a login of its own")),
        _ => None,
    };
    let senders = share.kind.received().flat_map(|(_, senders)| senders.keys()).map(|sender| (sender, sender_role(sender), 1..=MAX_IDENTIFIER_LENGTH));
    let names = iter::chain([(&share.owner, own.to_owned(), interface(instance.category).lengths)], senders);
    let unfit = names
        .filter(|(_, name, lengths)| !lengths.contains(&name.len()))
        .map(|(owner, name, lengths)| (owner, format!("its name at the server, `{name}`, has {} bytes, where {} to {} fit", name.len(), lengths.start(), lengths.end())));
    unfit.chain(reserved.map(|reason| (&share.owner, reason))).map(|(owner, reason)| Site::from(owner.clone()).refuse(reason))
}

pub(crate) fn collisions<P: ServicePlacement>(instances: &[Instance<P>], within: &Subject) -> Vec<Refusal> {
    let services = instances.iter().flat_map(|instance| {
        let pooler = companion(instance.category).filter(|_| instance.placed.engine().is_some()).map(|suffix| Name::try_new(format!("{}-{suffix}", instance.name())));
        iter::chain([Ok(instance.name().clone())], pooler).map(move |name| match name {
            Ok(name) => Ok((Claim::Service(name), instance.site(within))),
            Err(invalid) => Err(instance.site(within).refuse(invalid.to_string())),
        })
    });
    let (services, long): (Vec<_>, Vec<_>) = services.partition_result();
    let shares = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
    let claimed = shares.clone().flat_map(|(instance, share)| {
        let server = instance.name();
        let scope = match instance.placed.provider() {
            Some(HostedService::AwsObjectStorage(_)) => "Amazon S3".to_owned(),
            Some(HostedService::DigitaloceanSpaces(spaces)) => format!("DigitalOcean Spaces in {}", spaces.region),
            Some(offering) if instance.category == ServiceKind::Resource(ResourceKind::Bucket) => offering.to_string(),
            Some(_) | None => format!("`{server}`"),
        };
        let is_exclusive = !share.is_read() || matches!(share.kind, ShareKind::Database { .. });
        let object = is_exclusive.then(|| (Claim::Object { within: scope, name: share.object() }, &share.owner));
        let logins = share.logins().map(move |(holder, login)| (Claim::Login { server, login }, holder));
        let messages = share.kind.received().map(|(message, _)| (Claim::Message(&message.native_name), &message.name));
        iter::chain(object, logins).chain(messages).map(|(claim, owner)| (claim, Site::from(owner.clone())))
    });
    let clashes = repeated(services.into_iter().chain(claimed), |claim| format!("{claim} also belongs to"));
    let clashes = clashes.into_iter().unique_by(|Refusal { at, related, .. }| iter::chain([at], related).join(" "));
    let clashes = clashes.map(|refusal| Refusal { reason: format!("{} {}", refusal.reason, refusal.related.iter().format(", ")).into(), ..refusal });
    long.into_iter().chain(shares.flat_map(|(instance, share)| unusable(instance, share))).chain(clashes).collect()
}
