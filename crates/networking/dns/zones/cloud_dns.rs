use core::convert::identity;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use google_cloud_dns_v1::client::{Changes, ManagedZones, ResourceRecordSets};
use google_cloud_dns_v1::model::change::Status;
use google_cloud_dns_v1::model::{Change, ManagedZone, ResourceRecordSet, managed_zone};
use google_cloud_gax::options::RequestOptionsBuilder;
use hickory_resolver::proto::rr::Name;
use itertools::{Either, Itertools};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::google::{Project, items, optional, write_error};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Owner, Progress, Provider, ProviderError, Submission, Supplier};

use super::{Visibility, Zone, ZoneProvider, apex, made, sought_rows, unused};
use crate::changes::{Capabilities, Record, RecordChange, batched, sequence};
use crate::errors::DnsError;
use crate::records::RecordKey;
use crate::records::native::{NativeSet, native_sets, parse_native};
use crate::records::presentation::TextForm;

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Google;

const BATCH_SETS: usize = 1_000;
const BATCH_BYTES: usize = 100_000;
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

    async fn recover(&self, domain: &&str, owner: Uuid) -> Result<Option<Observation<Zone>>, ProviderError> { Lookup::Owner(owner).select(PROVIDER, self.serving(domain)).await }

    async fn create(&self, domain: &str, owner: Uuid) -> Result<Submission, ProviderError> {
        if let Some(made) = made(self, domain, owner).await? {
            return Ok(made);
        }
        let name = Owner::name("zone", owner);
        let body = ManagedZone::new().set_name(&name).set_dns_name(dns_name(domain)?).set_description(format!("Records of {domain}"));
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
    fn capabilities(&self) -> Capabilities { Capabilities::default() }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> { zones(self, Some(domain)) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let client = self.client.open(ResourceRecordSets::builder()).await?;
        let rows = |name: Option<&Name>| {
            let request = client.list().set_project(&self.id).set_managed_zone(&zone.identity.immutable).set_or_clear_name(name.map(|name| TextForm::ZONE.name(name)));
            items(request.by_item()).map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS record sets"))
        };
        let names = keys.map(|keys| keys.iter().map(|key| &key.name).collect::<BTreeSet<_>>());
        let rows = sought_rows(names, |rounds| rounds * PAGE_SETS, rows(None), async |name| rows(Some(name)).try_collect::<Vec<_>>().await).await?;
        let apex = zone.observed.apex()?;
        let observe = |row: ResourceRecordSet| {
            let (name, kind) = row.name.as_deref().zip(row.r#type.as_deref()).ok_or_else(|| ProviderError::incomplete(PROVIDER, &zone.observed.domain))?;
            let key = RecordKey::within(&apex, name, kind, TextForm::ZONE)?;
            let value = row.routing_policy.is_none().then(|| parse_native(PROVIDER, &key, row.ttl, row.rrdatas.iter().map(String::as_str), TextForm::ZONE));
            Ok(Record::observe(key, None, value, json!(row.rrdatas)))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let native = |role: fn(ResourceRecordSet) -> Either<ResourceRecordSet, ResourceRecordSet>, NativeSet { key, ttl, data }: NativeSet| {
            let set = ResourceRecordSet::new().set_name(TextForm::ZONE.name(&key.name)).set_type(key.kind.to_string()).set_ttl(ttl.cast_signed()).set_rrdatas(data);
            (key.name, role(set))
        };
        let (deleted, created) = native_sets(changes, held, TextForm::ZONE)?;
        let rows = deleted.into_iter().map(|set| native(Either::Left, set)).chain(created.into_iter().map(|set| native(Either::Right, set)));
        let fits = |batch: &[Either<ResourceRecordSet, ResourceRecordSet>], group: &[Either<ResourceRecordSet, ResourceRecordSet>]| {
            let sets = || batch.iter().chain(group);
            let (deletions, additions) = sets().partition::<Vec<_>, _>(|set| set.is_left());
            let bytes = sets().flat_map(|set| &set.as_ref().into_inner().rrdatas).map(String::len).sum::<usize>();
            deletions.len().max(additions.len()) <= BATCH_SETS && bytes <= BATCH_BYTES
        };
        let (client, id) = (self.client.open(Changes::builder()).await?, &zone.identity.immutable);
        sequence(
            batched(rows, fits)?
                .map(async |batch| {
                    let (deletions, additions): (Vec<_>, Vec<_>) = batch.into_iter().partition_map(identity);
                    let request = client.create().set_project(&self.id).set_managed_zone(id).set_body(Change::new().set_deletions(deletions).set_additions(additions));
                    let change = request.send().await.map_err(write_error("change Cloud DNS record sets"))?;
                    let change = change.id.ok_or_else(|| ProviderError::incomplete(PROVIDER, "the DNS change").unconfirmed())?;
                    Ok(Some(Operation::new(PROVIDER, json!((id, change)))))
                })
                .collect(),
        )
        .await
    }
}

fn zones<'zones>(account: &'zones Project, domain: Option<&'zones str>) -> Discovery<'zones, Zone> {
    let listed = async move {
        let request = account.client.open(ManagedZones::builder()).await?.list().set_project(&account.id).set_or_clear_dns_name(domain.map(dns_name).transpose()?);
        Ok(items(request.by_item()).map(|zone| observed(account, &zone.map_err(ProviderError::sdk(PROVIDER, "list Cloud DNS zones"))?)))
    };
    stream::once(listed).try_flatten().boxed()
}

fn dns_name(domain: &str) -> Result<String, ProviderError> { apex(PROVIDER, domain).map(|name| TextForm::ZONE.name(&name)) }

fn observed(project: &Project, held: &ManagedZone) -> Result<Observation<Zone>, ProviderError> {
    let missing = || ProviderError::incomplete(PROVIDER, held.name.as_deref().unwrap_or("a managed zone"));
    let ((name, domain), id) = held.name.as_deref().zip(held.dns_name.as_deref()).zip(held.id).ok_or_else(missing)?;
    let visibility = match &held.visibility {
        Some(managed_zone::Visibility::Public) => Some(Visibility::Public),
        Some(managed_zone::Visibility::Private) => Some(Visibility::Private),
        _ => None,
    };
    let owner = Owner::among(held.labels.iter());
    let zone = Zone { account: Some(project.id.clone()), visibility, ..Zone::new(domain, Some(PROVIDER), &held.name_servers) };
    Ok(Observation::new(name, id.to_string(), owner, true, zone))
}
