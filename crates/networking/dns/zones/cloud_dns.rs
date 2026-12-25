use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_dns_v1::client::{Changes, ManagedZones, ResourceRecordSets};
use google_cloud_dns_v1::model::{Change, ManagedZone, ResourceRecordSet, managed_zone};
use google_cloud_gax::options::RequestOptionsBuilder;
use hickory_resolver::proto::rr::Name;
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::cloud_dns::submitted;
use zirbana_accounts::google::{Project, items, optional, write_error};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Provider, ProviderError, Submission, Supplier};

use super::{Visibility, Zone, ZoneProvider, apex, made, owned, sought_rows, unused};
use crate::changes::{Capabilities, Record, RecordChange, sequence};
use crate::errors::DnsError;
use crate::records::RecordKey;
use crate::records::native::{NativeSet, native_batches, parse_native};
use crate::records::presentation::TextForm;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

const PAGE_SETS: usize = 100;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Supplier<Zone> for Project {
    fn list(&self) -> Discovery<'_, Zone> { zones(self, None) }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(name) = lookup else { return lookup.select(PROVIDER, self.list()).await };
        let answer = self.client.open(ManagedZones::builder()).await?.get().set_project(&self.id).set_managed_zone(name).send().await;
        optional(answer, "read the Cloud DNS managed zone")?.map(|held| observed(self, &held)).transpose()
    }

    async fn recover(&self, domain: &&str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> { owned(self, domain, owner).await }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        if let Some(made) = made(self, domain, owner).await? {
            return Ok(made);
        }
        let name = Owner::name("zone", owner);
        let body = ManagedZone::new().set_name(&name).set_dns_name(TextForm::ZONE.name(&apex(PROVIDER, domain)?)).set_description(format!("Records of {domain}"));
        let body = body.set_labels([(Owner::KEY, owner.to_string())]).set_visibility(managed_zone::Visibility::Public);
        let request = self.client.open(ManagedZones::builder()).await?.create().set_project(&self.id).set_body(body).set_client_operation_id(owner);
        request.send().await.map(|_| Submission::new(name, None)).map_err(write_error("create a public Cloud DNS zone"))
    }

    async fn mark(&self, found: &Observation<Zone>, owner: Uuid) -> Result<Option<Operation>, ProviderError> {
        let mark = ManagedZone::new().set_labels([(Owner::KEY, owner.to_string())]);
        let request = self.client.open(ManagedZones::builder()).await?.patch().set_project(&self.id).set_managed_zone(&found.identity.immutable).set_body(mark);
        request.send().await.map(|_| None).map_err(write_error("mark the owner of the Cloud DNS zone"))
    }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(self, found).await?;
        let request = self.client.open(ManagedZones::builder()).await?.delete().set_project(&self.id).set_managed_zone(&found.identity.immutable).with_idempotency(false);
        optional(request.send().await, "delete the Cloud DNS zone").map(|_| None).map_err(ProviderError::mutation)
    }
}

#[async_trait]
impl ZoneProvider for Project {
    fn capabilities(&self) -> Capabilities { Capabilities::default() }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> { zones(self, Some(domain)) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (client, apex) = (self.client.open(ResourceRecordSets::builder()).await?, zone.observed.apex()?);
        let rows = |name: Option<&Name>| {
            let request = client.list().set_project(&self.id).set_managed_zone(&zone.identity.immutable).set_or_clear_name(name.map(|name| TextForm::ZONE.name(name)));
            items(request.by_item()).map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS record sets"))
        };
        let names = keys.map(|keys| keys.iter().map(|key| &key.name).collect::<BTreeSet<_>>());
        let rows = sought_rows(names, PAGE_SETS, rows(None), async |name| rows(Some(name)).try_collect::<Vec<_>>().await).await?;
        let observe = |row: ResourceRecordSet| {
            let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &zone.observed.domain))?;
            let key = RecordKey::within(&apex, name, kind, TextForm::ZONE)?;
            let value = row.routing_policy.is_none().then(|| parse_native(PROVIDER, &key, row.ttl, &row.rrdatas, TextForm::ZONE));
            Ok(Record::observe(key, None, value, json!(row.rrdatas)))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let native = |NativeSet { key, ttl, data }| ResourceRecordSet::new().set_name(TextForm::ZONE.name(&key.name)).set_type(key.kind.to_string()).set_ttl(ttl.cast_signed()).set_rrdatas(data);
        let (client, id) = (self.client.open(Changes::builder()).await?, &zone.identity.immutable);
        let requests = native_batches(changes, held, TextForm::ZONE)?.map(async |(deleted, created)| {
            let body = Change::new().set_deletions(deleted.into_iter().map(native)).set_additions(created.into_iter().map(native));
            let change = client.create().set_project(&self.id).set_managed_zone(id).set_body(body).send().await.map_err(write_error("change Cloud DNS record sets"))?;
            Ok(Some(submitted(self, id, change)?))
        });
        sequence(vec![requests.collect()]).await
    }
}

fn zones<'zones>(account: &'zones Project, domain: Option<&'zones str>) -> Discovery<'zones, Zone> {
    let listed = async move {
        let request = account
            .client
            .open(ManagedZones::builder())
            .await?
            .list()
            .set_project(&account.id)
            .set_or_clear_dns_name(domain.map(|domain| apex(PROVIDER, domain).map(|name| TextForm::ZONE.name(&name))).transpose()?);
        Ok(items(request.by_item()).map(|zone| observed(account, &zone.map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS zones"))?)))
    };
    stream::once(listed).try_flatten().boxed()
}

fn observed(project: &Project, held: &ManagedZone) -> Result<Observation<Zone>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, held.name.as_deref().unwrap_or("a managed zone"));
    let ((name, domain), id) = held.name.as_deref().zip(held.dns_name.as_deref()).zip(held.id).ok_or_else(missing)?;
    let visibility = match &held.visibility {
        Some(managed_zone::Visibility::Public) => Some(Visibility::Public),
        Some(managed_zone::Visibility::Private) => Some(Visibility::Private),
        _ => None,
    };
    let zone = Zone { account: Some(project.id.clone()), visibility, ..Zone::new(domain, Some(PROVIDER), &held.name_servers) };
    Ok(Observation::new(name, id.to_string(), Owner::among(held.labels.iter()), true, zone))
}
