use core::iter;
use std::borrow::Cow;
use std::collections::BTreeMap;

use itertools::Itertools;
use zirbana::errors::{Refusal, Site, Subject, repeated};
use zirbana::hosting::{HostedService, ResourceKind, ServiceKind};
use zirbana::reference::{Address, Id, Kind, Origin, Segment};
use zirbana::{names::Name, provider::aws};
use zirbana_postgres::installation::{MAX_IDENTIFIER_LENGTH, POOLER};

use super::{Instance, ServicePlacement, Share, ShareKind};
use crate::catalog::{instance, interface};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NativeNames {
    pub prefix: Option<Name>,
    pub instances: BTreeMap<Address, Name>,
    pub resources: BTreeMap<Address, String>,
    pub retained: BTreeMap<Name, ServiceKind>,
}

impl NativeNames {
    pub fn resource(&self, owner: &Address, category: ServiceKind) -> String { self.resources.get(owner).cloned().unwrap_or_else(|| self.derived(owner, category)) }

    pub(super) fn reader(&self, owner: &Address, category: ServiceKind, object: &str) -> String {
        let own = self.resources.get(owner).cloned().unwrap_or_else(|| self.derived(owner, category));
        [own, self.derived(owner, category)].into_iter().find(|name| *name != object).unwrap_or_else(|| format!("{object}{}shared", interface(category).separator))
    }

    fn derived(&self, owner: &Address, category: ServiceKind) -> String {
        self.prefix.iter().map(ToString::to_string).chain([resource_name(owner, category)]).join(&interface(category).separator.to_string())
    }

    pub(super) fn instance(&self, declared: &Id<{ Kind::Instance }>) -> Name { self.instances.get(&Address::from(declared)).unwrap_or_else(|| declared.name()).clone() }

    pub(super) fn server(&self, owner: &Address, category: ServiceKind) -> Name {
        let scope = owner.parent().map_or("shared", |_| "app");
        self.instances.get(owner).cloned().unwrap_or_else(|| server_name(category, &format!("{scope}-{}", joined(owner, "-"))))
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord, derive_more::Display)]
enum Claim<'instance> {
    #[display("the address `{_0}`")]
    Address(Address),
    #[display("the service name `{_0}`")]
    Service(Name),
    #[display("the name `{name}` at {within}")]
    Object { within: String, name: &'instance str },
    #[display("the login `{login}` at `{server}`")]
    Login { server: &'instance Name, login: Cow<'instance, str> },
    #[display("the queue or stream name `{_0}`")]
    Message(&'instance str),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [NAMES]

fn joined(owner: &Address, separator: &str) -> String { owner.segments().iter().filter_map(Segment::name).map(|name| name.to_string().replace('_', separator)).join(separator).to_ascii_lowercase() }

pub fn resource_name(owner: &Address, category: ServiceKind) -> String { joined(owner, &interface(category).separator.to_string()) }

fn pooler(category: ServiceKind) -> Option<&'static str> { (category == ServiceKind::Resource(ResourceKind::Postgres)).then_some(POOLER) }

#[expect(clippy::expect_used, reason = "A category's word, `-` and the 32 digits of a digest are a name, with room for the pooler's suffix")]
pub(super) fn server_name(category: ServiceKind, subject: &str) -> Name { Name::derived(&instance(category), subject, pooler(category)).expect("a category's word and a digest") }

// --- [REFUSALS]

impl<H: ServicePlacement> Instance<H> {
    fn servers(&self, within: &Subject) -> impl Iterator<Item = Result<(Claim<'_>, Site), Refusal>> {
        let at = self.site(within);
        let beside = pooler(self.category).filter(|_| self.hosting.engine().is_some()).map(|suffix| Name::try_new(format!("{}-{suffix}", self.name)));
        let names = iter::chain([Ok(self.name.clone())], beside).map(|name| name.map(Claim::Service)).chain([Ok(Claim::Address(self.address()))]);
        names.map(move |claim| claim.map(|claim| (claim, at.clone())).map_err(|invalid| at.clone().refuse(invalid.to_string())))
    }

    fn objects<'instance>(&'instance self, share: &'instance Share) -> impl Iterator<Item = (Claim<'instance>, Site)> {
        let within = match self.hosting.provider() {
            Some(HostedService::AwsObjectStorage(_)) => "Amazon S3".to_owned(),
            Some(HostedService::DigitaloceanSpaces(spaces)) => format!("DigitalOcean Spaces in {}", spaces.region),
            Some(offering) if self.category == ServiceKind::Resource(ResourceKind::Bucket) => offering.to_string(),
            Some(_) | None => format!("`{}`", self.name),
        };
        let object = (!share.is_read()).then(|| (Claim::Object { within, name: share.object() }, &share.owner));
        let logins = share.logins().map(move |(owner, login)| (Claim::Login { server: &self.name, login }, owner));
        let messages = share.kind.messages().filter(|message| message.delivery.is_stored()).map(|message| (Claim::Message(&message.native_name), &message.name));
        iter::chain(object, logins).chain(messages).map(|(claim, owner)| (claim, Site::from(owner.clone())))
    }

    fn invalid_names<'instance>(&'instance self, share: &'instance Share) -> impl Iterator<Item = Refusal> {
        let object = share.object();
        let own = if matches!(share.kind, ShareKind::Bucket(_)) { object } else { share.native_name.as_str() };
        let reserved = match (self.hosting.provider(), &share.kind) {
            (Some(HostedService::AwsObjectStorage(_)), _) if share.origin == Origin::Create && aws::reserves_bucket_name(own) => Some(format!("Amazon S3 reserves the bucket name `{own}`")),
            (None, ShareKind::Database { .. }) if object == POOLER => Some(format!("pool URLs cannot name the database `{object}`, because PgBouncer opens its console under that name")),
            _ => None,
        };
        let senders = share.kind.senders().map(|(owner, sender)| (owner, sender.role.as_str(), 1..=MAX_IDENTIFIER_LENGTH));
        let unfit = iter::chain([(&share.owner, own, interface(self.category).lengths)], senders).filter(|(_, name, lengths)| !lengths.contains(&name.len()));
        let unfit = unfit.map(|(owner, name, lengths)| (owner, format!("its name at the server, `{name}`, has {} bytes, where {} to {} fit", name.len(), lengths.start(), lengths.end())));
        unfit.chain(reserved.map(|reason| (&share.owner, reason))).map(|(owner, reason)| Site::from(owner.clone()).refuse(reason))
    }
}

pub(crate) fn collisions<H: ServicePlacement>(instances: &[Instance<H>], within: &Subject) -> Vec<Refusal> {
    let shares = instances.iter().flat_map(|instance| instance.shares.iter().map(move |share| (instance, share)));
    let (servers, invalid): (Vec<_>, Vec<_>) = instances.iter().sorted_by_key(|instance| instance.declared.is_some()).flat_map(|instance| instance.servers(within)).partition_result();
    let claims = servers.into_iter().chain(shares.clone().flat_map(|(instance, share)| instance.objects(share)));
    let clashes = repeated(claims, |claim| format!("{claim} also belongs to")).into_iter().unique_by(|Refusal { at, related, .. }| iter::chain([at], related).join(" "));
    let clashes = clashes.map(|refusal| Refusal { reason: format!("{} {}", refusal.reason, refusal.related.iter().format(", ")).into(), ..refusal });
    invalid.into_iter().chain(shares.flat_map(|(instance, share)| instance.invalid_names(share))).chain(clashes).collect()
}
