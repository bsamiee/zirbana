use std::collections::BTreeSet;

use rsdo::Client;
use rsdo::types::{DomainsCreateBody, DomainsCreateRecordBody, DomainsCreateRecordBodySubtype0, DomainsListRecordsResponseDomainRecordsItem, DomainsListRecordsType};
use zirbana_document::dns::{DigitaloceanZone, Zone};
use zirbana_document::identity::ZoneId;

use crate::digitalocean::{account, catalog};
use crate::dns::records::{Live, exact_rows, failed, presentation, read_set, record_changes, supported};
use crate::dns::zones::Located;
use crate::dns::{Authority, ChangeId, Concurrency, Edit, LookupError, Name, Observation, RecordError, RecordKey, RecordType, Ttl, Visibility, absolute, observed, relative};
use crate::account::Provider;
use crate::error::{VendorsError, sdk};

// --- [MODELS] --------------------------------------------------------------------------

pub(super) struct Driver {
    client: Client,
    apex: Name,
    domain: String,
}

enum Request {
    Create { key: RecordKey, body: Box<DomainsCreateRecordBody> },
    Delete(i64),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) async fn open(zone: &ZoneId, token: &str) -> Result<(Observation, Driver), LookupError> {
    let apex = absolute(zone.domain.as_ref()).map_err(super::failed(zone, "read a DigitalOcean domain"))?;
    let driver = Driver { client: account(token)?, apex, domain: zone.domain.to_string() };
    let names = driver.list(Some(&driver.domain), Some(DomainsListRecordsType::Ns)).await?.into_iter().filter_map(|record| {
        let name = record.name?;
        (name == "@" || name.trim_end_matches('.').eq_ignore_ascii_case(&driver.domain)).then_some(record.data?)
    });
    Ok((observed(zone, Authority::Digitalocean, Some(Visibility::Public), names), driver))
}

pub(super) async fn locate(zone: &DigitaloceanZone, token: &str) -> Result<Option<Located>, RecordError> {
    let id = &zone.id;
    match account(token)?.domains_get(id.domain.as_ref()).await {
        Ok(response) => {
            let domain = response.into_inner().domain.and_then(|domain| domain.name).ok_or_else(|| failed("identify the DigitalOcean domain", "missing domain name"))?;
            super::confirmed(id, "DigitalOcean", &domain)?;
            let (observation, _) = open(id, token).await?;
            Ok(Some(Located { zone: Zone::Digitalocean(zone.clone()), observation, operation: None }))
        }
        Err(rsdo::Error::UnexpectedResponse(response)) if response.status() == reqwest::StatusCode::NOT_FOUND => Ok(None),
        Err(source) => Err(failed("find the DigitalOcean DNS domain", source)),
    }
}

pub(super) async fn create(zone: &DigitaloceanZone, token: &str) -> Result<Zone, RecordError> {
    let request = DomainsCreateBody { name: Some(zone.id.domain.to_string()), ..Default::default() };
    let domain = account(token)?
        .domains_create(&request)
        .await
        .map_err(|source| failed("create the DigitalOcean DNS domain", source))?
        .into_inner()
        .domain
        .and_then(|domain| domain.name)
        .ok_or_else(|| failed("identify the created DigitalOcean domain", "missing domain name"))?;
    super::confirmed(&zone.id, "DigitalOcean", &domain)?;
    Ok(Zone::Digitalocean(zone.clone()))
}

impl Driver {
    async fn list(&self, name: Option<&str>, kind: Option<DomainsListRecordsType>) -> Result<Vec<DomainsListRecordsResponseDomainRecordsItem>, VendorsError> {
        catalog(async |page, limit| {
            let result = self.client.domains_list_records(&self.domain, name, Some(page), Some(limit), kind).await.map_err(sdk(Provider::Digitalocean, "list domain records"))?.into_inner();
            let next = result.links.and_then(|links| links.pages).and_then(|pages| pages.subtype_0).and_then(|pagination| pagination.next);
            Ok((result.domain_records, next))
        })
        .await
    }

    async fn send(&self, request: Request) -> Result<ChangeId, RecordError> {
        match request {
            Request::Create { key, body } => self
                .client
                .domains_create_record(&self.domain, &body)
                .await
                .map_err(|source| failed("create a DigitalOcean domain record", source))?
                .into_inner()
                .domain_record
                .and_then(|record| record.id)
                .map(ChangeId::Digitalocean)
                .ok_or(RecordError::Missing(key)),
            Request::Delete(id) =>
                self.client.domains_delete_record(&self.domain, id).await.map(|_| ChangeId::Digitalocean(id)).map_err(|source| failed("delete a DigitalOcean domain record", source)),
        }
    }
}

impl super::Driver for Driver {
    type Native = DomainsListRecordsResponseDomainRecordsItem;
    const CONCURRENCY: Concurrency = Concurrency::ReadBeforeRecord;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Self::Native>>, RecordError> {
        let names: BTreeSet<_> = keys.iter().map(|key| key.name.to_ascii()).collect();
        let pages = futures::future::try_join_all(names.iter().map(|name| self.list(Some(name.trim_end_matches('.')), None))).await?;
        exact_rows(
            pages.into_iter().flatten(),
            keys,
            |row| {
                let name = match row.name.as_deref() {
                    Some("@") => Ok(self.apex.clone()),
                    Some(name) => Name::from_ascii(name).and_then(|label| match label.is_fqdn() || self.apex.zone_of(&label) {
                        true => label.append_domain(&Name::root()),
                        false => label.append_domain(&self.apex),
                    }),
                    None => return Err(failed("decode a DigitalOcean domain record", "missing name")),
                }
                .map_err(|source| failed("decode a DigitalOcean record name", source))?;
                Ok(RecordKey { name, kind: row.type_.parse::<RecordType>().unwrap_or(RecordType::Unknown(0)) })
            },
            |row, key| {
                let value = supported(key.kind)
                    .then(|| {
                        let ttl = row.ttl.and_then(|ttl| u32::try_from(ttl).ok()).ok_or_else(|| RecordError::Missing(key.clone()))?;
                        read_set(key, Ttl::Seconds(ttl), false, [row.data.as_deref().ok_or_else(|| RecordError::Missing(key.clone()))?], true)
                    })
                    .transpose()?;
                Ok((value, None, row.id.map(|id| id.to_string())))
            },
        )
    }

    async fn change(&self, edits: &[Edit], live: Vec<Live<Self::Native>>, _: &str) -> Result<Vec<ChangeId>, RecordError> {
        let (deletes, added) = record_changes(edits, live);
        let posts = added
            .into_iter()
            .map(|(set, value)| {
                let key = set.key();
                let ttl = set.ttl().seconds(key)?;
                let name = relative(&key.name, &self.apex).map_err(|source| failed("form a DigitalOcean record name", source))?;
                let body = DomainsCreateRecordBodySubtype0 {
                    data: presentation(value),
                    flags: None,
                    id: None,
                    name,
                    port: None,
                    priority: None,
                    tag: None,
                    ttl: Some(ttl.into()),
                    type_: key.kind.to_string(),
                    weight: None,
                };
                Ok::<_, RecordError>(Request::Create { key: key.clone(), body: Box::new(DomainsCreateRecordBody { subtype_0: Some(body), ..Default::default() }) })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let deletes = deletes.into_iter().map(|row| row.native.id.map(Request::Delete).ok_or(RecordError::Missing(row.entry.key))).collect::<Result<Vec<_>, _>>()?;
        super::records::sequence(deletes.into_iter().chain(posts), async |request| self.send(request).await).await
    }
}
