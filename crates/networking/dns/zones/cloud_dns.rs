use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_dns_v1::client::{Changes, ManagedZones, ResourceRecordSets};
use google_cloud_dns_v1::model::change::Status;
use google_cloud_dns_v1::model::{Change, ManagedZone, ResourceRecordSet, managed_zone};
use hickory_resolver::proto::rr::RecordType;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::google::{Project, items, optional, write_error};
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Replay, Scope, Submission, Supplier};

use super::{Visibility, Zone, ZoneProvider, named};
use crate::changes::{Capabilities, Record, RecordChange, Row, observations};
use crate::errors::DnsError;
use crate::records::native::{NativeSet, native_sets, parse_native};
use crate::records::{RecordKey, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::From)]
pub struct Zones(pub Project);

#[async_trait]
impl Scope for Zones {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { self.0.location() }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.0.account().await }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let (zone, id) = operation.receipt::<(String, String)>(PROVIDER)?;
        let answer = self.changes().await?.get().set_project(&self.0.id).set_managed_zone(zone).set_change_id(&id).send().await;
        match optional(answer, "read the Cloud DNS change")?.map(|change| change.status) {
            None => Ok(Progress::Expired),
            Some(Some(Status::Done)) => Ok(Progress::Finished),
            Some(Some(Status::Pending)) => Ok(Progress::Pending { after: None }),
            Some(status) => Err(ProviderError::sdk(PROVIDER, "read the Cloud DNS change")(format!("{id} reported {status:?}"))),
        }
    }
}

#[async_trait]
impl Supplier<Zone> for Zones {
    fn list(&self) -> Discovery<'_, Zone> {
        let listed = async {
            let zones = items(self.managed_zones().await?.list().set_project(&self.0.id).by_item());
            Ok(zones.map(|zone| self.observed(&zone.map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS zones"))?)))
        };
        stream::once(listed).try_flatten().boxed()
    }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        if let Lookup::Owner(_) = lookup {
            return lookup.select(PROVIDER, self.list()).await;
        }
        let answer = self.managed_zones().await?.get().set_project(&self.0.id).set_managed_zone(lookup.name("zone")).send().await;
        optional(answer, "read the Cloud DNS managed zone")?.map(|held| self.observed(&held)).transpose()
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        let name = absolute(domain).map_err(|error| ProviderError::sdk(PROVIDER, "read the domain")(error.to_string()))?.to_ascii();
        let body = ManagedZone::new().set_name(Lookup::Owner(owner).name("zone")).set_dns_name(name).set_description(format!("Records of {domain}"));
        let body = body.set_labels([(Owner::KEY, owner.to_string())]).set_visibility(managed_zone::Visibility::Public);
        let made = self.managed_zones().await?.create().set_project(&self.0.id).set_body(body).set_client_operation_id(owner).send().await;
        named(domain, PROVIDER, self.observed(&made.map_err(write_error("create a public Cloud DNS zone"))?).map_err(ProviderError::unconfirmed)?)
    }

    async fn mark(&self, found: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let zones = self.managed_zones().await?;
        let held = zones.get().set_project(&self.0.id).set_managed_zone(&found.identity.id).send().await.map_err(ProviderError::sdk(PROVIDER, "read the Cloud DNS managed zone"))?;
        let labels = held.labels.into_iter().chain([(Owner::KEY.to_owned(), owner.to_string())]);
        let change = zones.patch().set_project(&self.0.id).set_managed_zone(&found.identity.id).set_body(ManagedZone::new().set_labels(labels));
        change.send().await.map(|_| None).map_err(write_error("mark the owner of the Cloud DNS zone"))
    }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        let request = self.managed_zones().await?.delete().set_project(&self.0.id).set_managed_zone(&found.identity.id);
        request.send().await.map(|()| None).map_err(write_error("delete the Cloud DNS zone"))
    }
}

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: true, ..Capabilities::default() } }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let client = self.0.client.open(ResourceRecordSets::builder()).await?;
        let sets = || client.list().set_project(&self.0.id).set_managed_zone(&zone.identity.id);
        let names = keys.map(|keys| keys.iter().map(|key| key.name.to_ascii()).collect::<BTreeSet<_>>());
        let lists = match names {
            Some(names) => names.into_iter().map(|name| sets().set_name(name)).collect(),
            None => vec![sets()],
        };
        let rows = join_all(lists.into_iter().map(|list| items(list.by_item()).try_collect::<Vec<_>>())).await;
        let rows = rows.into_iter().collect::<Result<Vec<_>, _>>().map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS record sets"))?;
        observations(
            rows.into_iter().flatten(),
            keys,
            |row| {
                let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &zone.observed.domain))?;
                Ok(RecordKey { name: absolute(name)?, kind: kind.parse().unwrap_or(RecordType::Unknown(0)) })
            },
            |row, key| {
                let ttl = row.ttl.and_then(|ttl| ttl.try_into().ok()).ok_or_else(|| ProviderError::incomplete(PROVIDER, key));
                let value = row.routing_policy.is_none().then(|| parse_native(key, ttl?, row.rrdatas.iter().map(String::as_str))).transpose()?.flatten();
                Ok(Row { id: None, revision: None, owner: None, value, native: json!(row.rrdatas) })
            },
        )
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let native = |NativeSet { key, ttl, data }: NativeSet| {
            let ttl = i32::try_from(ttl).map_err(ProviderError::sdk(PROVIDER, "encode the Cloud DNS TTL"))?;
            Ok::<_, DnsError>(ResourceRecordSet::new().set_name(key.name.to_ascii()).set_type(key.kind.to_string()).set_ttl(ttl).set_rrdatas(data))
        };
        let (deleted, created) = native_sets(changes, held)?;
        let deletions = deleted.into_iter().map(native).collect::<Result<Vec<_>, _>>()?;
        let additions = created.into_iter().map(native).collect::<Result<Vec<_>, _>>()?;
        let id = &zone.identity.id;
        let request = self.changes().await?.create().set_project(&self.0.id).set_managed_zone(id).set_body(Change::new().set_deletions(deletions).set_additions(additions));
        let change = request.send().await.map_err(write_error("change Cloud DNS record sets"))?;
        let change = change.id.filter(|change| !change.is_empty()).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed())?;
        Ok(vec![Operation::new(PROVIDER, json!((id, change)))])
    }
}

impl Zones {
    async fn managed_zones(&self) -> Result<ManagedZones, ProviderError> { self.0.client.open(ManagedZones::builder()).await }

    async fn changes(&self) -> Result<Changes, ProviderError> { self.0.client.open(Changes::builder()).await }

    fn observed(&self, held: &ManagedZone) -> Result<Observation<Zone>, ProviderError> {
        let missing = || ProviderError::incomplete(PROVIDER, held.name.as_deref().unwrap_or("a managed zone"));
        let ((name, domain), id) = held.name.as_deref().zip(held.dns_name.as_deref()).zip(held.id).ok_or_else(missing)?;
        let visibility = match &held.visibility {
            Some(managed_zone::Visibility::Public) => Some(Visibility::Public),
            Some(managed_zone::Visibility::Private) => Some(Visibility::Private),
            _ => None,
        };
        let owner = Owner::among(held.labels.iter().map(|(key, value)| (key.as_str(), value.as_str())));
        let zone = Zone { account: Some(self.0.id.clone()), visibility, ..Zone::new(domain, Some(PROVIDER), &held.name_servers) };
        Ok(Observation::new(name, id.to_string(), owner, true, zone))
    }
}
