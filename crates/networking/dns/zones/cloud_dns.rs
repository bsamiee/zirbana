use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_dns_v1::client::{Changes, ManagedZones, ResourceRecordSets};
use google_cloud_dns_v1::model::change::Status;
use google_cloud_dns_v1::model::{Change, ManagedZone, ResourceRecordSet, managed_zone};
use hickory_resolver::proto::rr::Name;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::google::{Project, items, optional, write_error};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Submission, Supplier};

use super::{Visibility, Zone, ZoneProvider, made, unused};
use crate::changes::{Capabilities, Record, RecordChange, at_names};
use crate::errors::DnsError;
use crate::records::native::{NativeSet, native_sets, parse_native};
use crate::records::{RecordKey, absolute};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Zone> for Project {
    fn list(&self) -> Discovery<'_, Zone> { zones(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(name) = lookup else { return lookup.select(PROVIDER, self.list()).await };
        let answer = self.client.open(ManagedZones::builder()).await?.get().set_project(&self.id).set_managed_zone(name).send().await;
        optional(answer, "read the Cloud DNS managed zone")?.map(|held| observed(self, &held)).transpose()
    }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        if let Some(made) = made(self, domain, owner).await? {
            return Ok(made);
        }
        let body = ManagedZone::new().set_name(Owner::name("zone", owner)).set_dns_name(dns_name(domain)?).set_description(format!("Records of {domain}"));
        let body = body.set_labels([(Owner::KEY, owner.to_string())]).set_visibility(managed_zone::Visibility::Public);
        let made = self.client.open(ManagedZones::builder()).await?.create().set_project(&self.id).set_body(body).set_client_operation_id(owner).send().await;
        let id = made.map_err(write_error("create a public Cloud DNS zone"))?.name.ok_or_else(|| ProviderError::incomplete(PROVIDER, domain).unconfirmed())?;
        Ok(Submission::new(id, None))
    }

    async fn mark(&self, found: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let zones = self.client.open(ManagedZones::builder()).await?;
        let held = zones.get().set_project(&self.id).set_managed_zone(&found.identity.id).send().await.map_err(ProviderError::sdk(PROVIDER, "read the Cloud DNS managed zone"))?;
        let labels = held.labels.into_iter().chain([(Owner::KEY.to_owned(), owner.to_string())]);
        let change = zones.patch().set_project(&self.id).set_managed_zone(&found.identity.id).set_body(ManagedZone::new().set_labels(labels));
        change.send().await.map(|_| None).map_err(write_error("mark the owner of the Cloud DNS zone"))
    }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(self, found).await?;
        let request = self.client.open(ManagedZones::builder()).await?.delete().set_project(&self.id).set_managed_zone(&found.identity.id);
        optional(request.send().await, "delete the Cloud DNS zone").map(|_| None).map_err(ProviderError::mutation)
    }

    async fn status(&self, operation: &Operation) -> Result<Progress, ProviderError> {
        let (zone, id) = operation.receipt::<(String, String)>(PROVIDER)?;
        let answer = self.client.open(Changes::builder()).await?.get().set_project(&self.id).set_managed_zone(zone).set_change_id(&id).send().await;
        match optional(answer, "read the Cloud DNS change")?.map(|change| change.status) {
            None => Ok(Progress::Expired),
            Some(Some(Status::Done)) => Ok(Progress::Finished),
            Some(Some(Status::Pending)) => Ok(Progress::Pending { after: None }),
            Some(status) => Err(ProviderError::sdk(PROVIDER, "read the Cloud DNS change")(format!("{id} reported {status:?}"))),
        }
    }
}

#[async_trait]
impl ZoneProvider for Project {
    fn capabilities(&self) -> Capabilities { Capabilities { conditional: true, ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> { zones(self, Some(domain)) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let client = self.client.open(ResourceRecordSets::builder()).await?;
        let rows = at_names(keys, async |name| {
            let request = client.list().set_project(&self.id).set_managed_zone(&zone.identity.id).set_or_clear_name(name.map(Name::to_ascii));
            items(request.by_item()).try_collect::<Vec<_>>().await.map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS record sets"))
        });
        let apex = zone.observed.apex()?;
        let observe = |row: ResourceRecordSet| {
            let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &zone.observed.domain))?;
            let key = RecordKey::within(&apex, name, kind)?;
            let value = row.routing_policy.is_none().then(|| parse_native(PROVIDER, &key, row.ttl, row.rrdatas.iter().map(String::as_str)));
            Ok(Record::observe(key, None, value, json!(row.rrdatas)))
        };
        rows.await?.into_iter().map(observe).collect()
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
        let request = self.client.open(Changes::builder()).await?.create().set_project(&self.id).set_managed_zone(id).set_body(Change::new().set_deletions(deletions).set_additions(additions));
        let change = request.send().await.map_err(write_error("change Cloud DNS record sets"))?;
        let change = change.id.filter(|change| !change.is_empty()).ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed())?;
        Ok(vec![Operation::new(PROVIDER, json!((id, change)))])
    }
}

fn zones<'zones>(account: &'zones Project, domain: Option<&'zones str>) -> Discovery<'zones, Zone> {
    let listed = async move {
        let request = account.client.open(ManagedZones::builder()).await?.list().set_project(&account.id).set_or_clear_dns_name(domain.map(dns_name).transpose()?);
        Ok(items(request.by_item()).map(|zone| observed(account, &zone.map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS zones"))?)))
    };
    stream::once(listed).try_flatten().boxed()
}

fn dns_name(domain: &str) -> Result<String, ProviderError> { absolute(domain).map(|name| name.to_ascii()).map_err(ProviderError::sdk(PROVIDER, "read the domain")) }

fn observed(project: &Project, held: &ManagedZone) -> Result<Observation<Zone>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, held.name.as_deref().unwrap_or("a managed zone"));
    let ((name, domain), id) = held.name.as_deref().zip(held.dns_name.as_deref()).zip(held.id).ok_or_else(missing)?;
    let visibility = match &held.visibility {
        Some(managed_zone::Visibility::Public) => Some(Visibility::Public),
        Some(managed_zone::Visibility::Private) => Some(Visibility::Private),
        _ => None,
    };
    let owner = Owner::among(held.labels.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    let zone = Zone { account: Some(project.id.clone()), visibility, ..Zone::new(domain, Some(PROVIDER), &held.name_servers) };
    Ok(Observation::new(name, id.to_string(), owner, true, zone))
}
