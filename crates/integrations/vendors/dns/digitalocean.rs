use std::collections::BTreeSet;

use hickory_resolver::proto::rr::rdata::{MX, SRV};
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use zirbana_document::dns::{DigitaloceanZone, Zone};
use zirbana_document::identity::ZoneId;

use super::records::{Live, caa, caa_text, exact_rows, failed, parse_value, presentation, record_changes, supported};
use super::zones::Located;
use super::{Authority, ChangeId, Concurrency, Edit, Name, Observation, RData, RecordKey, RecordSet, RecordType, Ttl, Visibility, absolute, observed, relative};
use crate::digitalocean::Api;
use crate::error::VendorsError;

// --- [MODELS] --------------------------------------------------------------------------

pub(super) struct Driver {
    api: Api,
    apex: Name,
    domain: String,
}

#[derive(Deserialize)]
struct Domain {
    name: String,
}

#[derive(Deserialize)]
struct DomainResponse {
    domain: Domain,
}

#[derive(Deserialize)]
pub(super) struct Row {
    id: i64,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    fields: Fields,
    ttl: Option<u32>,
}

#[derive(Deserialize)]
struct Records {
    domain_records: Vec<Row>,
}

#[derive(Deserialize)]
struct RecordResponse {
    domain_record: Row,
}

#[derive(Clone, Default, Deserialize, Serialize)]
struct Fields {
    data: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    weight: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    flags: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag: Option<String>,
}

impl Fields {
    fn decode(&self, key: &RecordKey) -> Result<RData, VendorsError> {
        let missing = || VendorsError::Missing(key.clone());
        let data = self.data.as_deref().ok_or_else(missing)?;
        let target = || absolute(data).map_err(|error| failed("read a DigitalOcean record target", error));
        match key.kind {
            RecordType::MX => Ok(RData::MX(MX::new(self.priority.ok_or_else(missing)?, target()?))),
            RecordType::SRV => Ok(RData::SRV(SRV::new(self.priority.ok_or_else(missing)?, self.weight.ok_or_else(missing)?, self.port.ok_or_else(missing)?, target()?))),
            RecordType::CAA => caa(self.flags.ok_or_else(missing)?, self.tag.as_deref().ok_or_else(missing)?, data),
            _ => parse_value(key, data, true),
        }
    }

    fn encode(data: &RData) -> Result<Self, VendorsError> {
        match data {
            RData::MX(mail) => Ok(Self { data: Some(mail.exchange.to_ascii()), priority: Some(mail.preference), ..Self::default() }),
            RData::SRV(service) => Ok(Self { data: Some(service.target.to_ascii()), priority: Some(service.priority), weight: Some(service.weight), port: Some(service.port), ..Self::default() }),
            RData::CAA(record) => {
                let (flags, tag, value) = caa_text(record)?;
                Ok(Self { data: Some(value.to_owned()), flags: Some(flags), tag: Some(tag.to_owned()), ..Self::default() })
            }
            data => Ok(Self { data: Some(presentation(data)), ..Self::default() }),
        }
    }
}

#[derive(Clone, Serialize)]
struct Record {
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    fields: Fields,
    ttl: u32,
}

enum Request {
    Put { id: Option<i64>, record: Record },
    Delete(i64),
}

// --- [ZONES] ---------------------------------------------------------------------------

pub(super) async fn open(zone: &ZoneId, api: Api) -> Result<(Observation, Driver), VendorsError> {
    let apex = absolute(zone.domain.as_ref()).map(|name| name.to_lowercase()).map_err(super::failed(zone, "read a DigitalOcean domain"))?;
    let driver = Driver { api, apex, domain: zone.domain.to_string() };
    let names = driver
        .list(&driver.domain, Some("NS"))
        .await?
        .into_iter()
        .filter_map(|record| (record.name == "@" || record.name.strip_suffix('.').is_some_and(|name| name.eq_ignore_ascii_case(&driver.domain))).then_some(record.fields.data).flatten());
    Ok((observed(zone, Authority::Digitalocean, Some(Visibility::Public), names), driver))
}

pub(super) async fn locate(zone: &DigitaloceanZone, api: Api) -> Result<Option<Located>, VendorsError> {
    match api.find::<DomainResponse>(["domains", zone.id.domain.as_ref()]).await? {
        None => Ok(None),
        Some(found) => {
            super::confirmed(&zone.id, "DigitalOcean", &found.domain.name)?;
            let (observation, _) = open(&zone.id, api).await?;
            Ok(Some(Located { zone: Zone::Digitalocean(zone.clone()), observation, operation: None }))
        }
    }
}

pub(super) async fn create(zone: &DigitaloceanZone, api: Api) -> Result<Zone, VendorsError> {
    let body = serde_json::json!({ "name": zone.id.domain.as_ref() });
    let response = api.write::<DomainResponse>(Method::POST, ["domains"], &body).await?;
    super::confirmed(&zone.id, "DigitalOcean", &response.domain.name).map_err(VendorsError::unconfirmed)?;
    Ok(Zone::Digitalocean(zone.clone()))
}

// --- [RECORDS] -------------------------------------------------------------------------

impl Driver {
    async fn list(&self, name: &str, kind: Option<&str>) -> Result<Vec<Row>, VendorsError> {
        self.api.list(["domains", &self.domain, "records"], core::iter::once(("name", name)).chain(kind.map(|kind| ("type", kind))), |page: Records| page.domain_records).await
    }

    async fn send(&self, request: Request) -> Result<ChangeId, VendorsError> {
        let records = ["domains", self.domain.as_str(), "records"];
        match request {
            Request::Put { id, record } => {
                let native = id.map(|id| id.to_string());
                let method = native.as_ref().map_or(Method::POST, |_| Method::PUT);
                let response = self.api.write::<RecordResponse>(method, records.into_iter().chain(native.as_deref()), &record).await?;
                let row = response.domain_record;
                (id.is_none_or(|id| id == row.id) && row.kind == record.kind)
                    .then_some(ChangeId::Digitalocean(row.id))
                    .ok_or_else(|| failed("identify the DigitalOcean DNS change", format!("the response identified record {}", row.id)).unconfirmed())
            }
            Request::Delete(id) => self.api.remove(records.into_iter().chain([id.to_string().as_str()])).await.map(|()| ChangeId::Digitalocean(id)),
        }
    }
}

impl super::Driver for Driver {
    type Native = Row;
    const CONCURRENCY: Concurrency = Concurrency::ReadBeforeRecord;

    async fn records(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<Live<Row>>, VendorsError> {
        let names: BTreeSet<_> = keys.iter().map(|key| key.name.to_ascii().to_ascii_lowercase()).collect();
        let pages = futures::future::join_all(names.iter().map(|name| self.list(name.trim_end_matches('.'), None))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        exact_rows(
            pages.into_iter().flatten(),
            keys,
            |row| {
                let name = match row.name.as_str() {
                    "@" => Ok(self.apex.clone()),
                    name => Name::from_ascii(name).and_then(|label| if label.is_fqdn() { Ok(label) } else { label.append_domain(&self.apex) }).map(|name| name.to_lowercase()),
                }
                .map_err(|source| failed("decode a DigitalOcean record name", source))?;
                Ok(RecordKey { name, kind: row.kind.parse::<RecordType>().unwrap_or(RecordType::Unknown(0)) })
            },
            |row, key| {
                let value = (supported(key.kind) && !matches!(key.kind, RecordType::PTR | RecordType::SVCB | RecordType::HTTPS))
                    .then(|| {
                        let ttl = row.ttl.ok_or_else(|| VendorsError::Missing(key.clone()))?;
                        RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), [row.fields.decode(key)?])
                    })
                    .transpose()?;
                Ok((value, None, Some(row.id.to_string())))
            },
        )
    }

    async fn change(&self, edits: &[Edit], live: Vec<Live<Row>>, _: &str) -> Result<Vec<ChangeId>, VendorsError> {
        let (retire, add) = record_changes(edits, live);
        let retired = retire.into_iter().into_group_map_by(|row| row.entry.key.clone());
        let added = add
            .into_iter()
            .map(|(set, value)| {
                let key = set.key();
                let ttl = set.ttl().seconds(key)?;
                let name = relative(&key.name, &self.apex).map_err(|source| failed("form a DigitalOcean record name", source))?;
                Ok((key.clone(), Record { name, kind: key.kind.into(), fields: Fields::encode(value)?, ttl }))
            })
            .collect::<Result<Vec<_>, VendorsError>>()?
            .into_iter()
            .into_group_map();
        let keys: BTreeSet<_> = retired.keys().chain(added.keys()).collect();
        let (cleared, rest): (Vec<_>, Vec<_>) = keys
            .into_iter()
            .flat_map(|key| {
                let previous = retired.get(key).into_iter().flatten().map(|row| row.native.id);
                let desired = added.get(key).into_iter().flatten();
                previous.zip_longest(desired).map(move |pair| (key, pair))
            })
            .partition(|(key, pair)| {
                matches!(pair, EitherOrBoth::Left(_))
                    && edits.iter().any(|edit| {
                        let replacement = edit.key();
                        edit.desired().is_some() && key.name == replacement.name && key.kind != replacement.kind && (key.kind == RecordType::CNAME || replacement.kind == RecordType::CNAME)
                    })
            });
        let requests = cleared.into_iter().chain(rest).map(|(_, pair)| match pair {
            EitherOrBoth::Left(id) => Request::Delete(id),
            EitherOrBoth::Right(record) => Request::Put { id: None, record: record.clone() },
            EitherOrBoth::Both(id, record) => Request::Put { id: Some(id), record: record.clone() },
        });
        super::records::sequence(requests, async |request| self.send(request).await.map(|change| [change])).await
    }
}
