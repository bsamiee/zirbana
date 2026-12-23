use std::collections::BTreeSet;

use futures::future::join_all;
use hickory_resolver::proto::rr::rdata::{MX, SRV};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Provider, ProviderError};

use super::{CreatedZone, FoundZone, Visibility, Zone, ZoneIdentity, ZoneProvider, named};
use crate::changes::{Capabilities, ChangeId, Concurrency, ProviderRecord, RecordChange, RecordProvider, exact_rows, record_changes, sequence};
use crate::errors::DnsError;
use crate::records::presentation::{caa, caa_text, parse_value, presentation};
use crate::records::{RecordKey, RecordSet, Ttl, absolute, relative, supported};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    client: Client,
}

impl Zones {
    #[must_use]
    pub const fn new(client: Client) -> Self { Self { client } }
}

impl ZoneProvider for Zones {
    type Records = Records;

    async fn read(&self, domain: &str) -> Result<Option<FoundZone>, DnsError> {
        match self.client.find::<DomainResponse>(["domains", domain]).await? {
            None => Ok(None),
            Some(found) => {
                named(domain, PROVIDER, &found.domain.name)?;
                self.open(domain).await.map(|(zone, _)| Some(FoundZone { zone, request: None }))
            }
        }
    }

    async fn create(&self, domain: &str, _: Uuid) -> Result<CreatedZone, DnsError> {
        let answer = self.client.write::<DomainResponse>(Method::POST, ["domains"], &serde_json::json!({ "name": domain })).await?;
        let unconfirmed = |source: DnsError| ProviderError::sdk(PROVIDER, "identify the new DigitalOcean domain")(source).unconfirmed();
        named(domain, PROVIDER, &answer.domain.name).map_err(unconfirmed)?;
        self.open(domain).await.map(|(zone, _)| CreatedZone { zone, change: None }).map_err(|source| unconfirmed(source).into())
    }

    async fn open(&self, domain: &str) -> Result<(Zone, Records), DnsError> {
        let apex = absolute(domain).map(|name| name.to_lowercase()).map_err(DnsError::protocol("read a DigitalOcean domain"))?;
        let records = Records { client: self.client.clone(), apex, domain: domain.to_owned() };
        let names = records
            .named(domain, Some("NS"))
            .await?
            .into_iter()
            .filter(|record| record.name == "@" || record.name.strip_suffix('.').is_some_and(|name| name.eq_ignore_ascii_case(domain)))
            .filter_map(|record| record.fields.data);
        Ok((Zone::new(domain, ZoneIdentity::Digitalocean, Some(Visibility::Public), names), records))
    }
}

pub(crate) struct Records {
    client: Client,
    apex: Name,
    domain: String,
}

impl Records {
    async fn named(&self, name: &str, kind: Option<&str>) -> Result<Vec<Row>, ProviderError> {
        self.client.list(["domains", &self.domain, "records"], core::iter::once(("name", name)).chain(kind.map(|kind| ("type", kind))), |page: Page| page.domain_records).await
    }

    async fn send(&self, request: Request) -> Result<ChangeId, ProviderError> {
        let records = ["domains", self.domain.as_str(), "records"];
        match request {
            Request::Put { id, record } => {
                let native = id.map(|id| id.to_string());
                let method = native.as_ref().map_or(Method::POST, |_| Method::PUT);
                let response = self.client.write::<RecordResponse>(method, records.into_iter().chain(native.as_deref()), &record).await?;
                let row = response.domain_record;
                (id.is_none_or(|id| id == row.id) && row.kind == record.kind)
                    .then_some(ChangeId::Digitalocean(row.id))
                    .ok_or_else(|| ProviderError::sdk(PROVIDER, "identify the DigitalOcean DNS change")(format!("the response identified record {}", row.id)).unconfirmed())
            }
            Request::Delete(id) => self.client.delete(records.into_iter().chain([id.to_string().as_str()])).await.map(|()| ChangeId::Digitalocean(id)),
        }
    }
}

impl RecordProvider for Records {
    type Native = Row;
    const CAPABILITIES: Capabilities =
        Capabilities { concurrency: Concurrency::ReadBeforeRecord, proxies: false, marks_records: false, unsupported: &[RecordType::HTTPS, RecordType::PTR, RecordType::SVCB] };

    async fn list(&self, keys: &BTreeSet<RecordKey>) -> Result<Vec<ProviderRecord<Row>>, DnsError> {
        let names: BTreeSet<_> = keys.iter().map(|key| key.name.to_ascii().to_ascii_lowercase()).collect();
        let pages = join_all(names.iter().map(|name| self.named(name.trim_end_matches('.'), None))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        exact_rows(
            pages.into_iter().flatten(),
            keys,
            |row| {
                let name = match row.name.as_str() {
                    "@" => Ok(self.apex.clone()),
                    name => Name::from_ascii(name).and_then(|label| if label.is_fqdn() { Ok(label) } else { label.append_domain(&self.apex) }).map(|name| name.to_lowercase()),
                }
                .map_err(ProviderError::sdk(PROVIDER, "decode a DigitalOcean record name"))?;
                Ok(RecordKey { name, kind: row.kind.parse::<RecordType>().unwrap_or(RecordType::Unknown(0)) })
            },
            |row, key| {
                let value = (supported(key.kind) && !Self::CAPABILITIES.unsupported.contains(&key.kind))
                    .then(|| {
                        let ttl = row.ttl.ok_or_else(|| DnsError::Incomplete(key.clone()))?;
                        RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), [row.fields.decode(key)?])
                    })
                    .transpose()?;
                Ok((value, None, Some(row.id.to_string())))
            },
        )
    }

    async fn change(&self, changes: &[RecordChange], held: Vec<ProviderRecord<Row>>, _: &str) -> Result<Vec<ChangeId>, DnsError> {
        let (retire, add) = record_changes(changes, held);
        let retired = retire.into_iter().into_group_map_by(|row| row.observed.key.clone());
        let added = add
            .into_iter()
            .map(|(set, value)| {
                let key = set.key();
                let ttl = set.ttl().seconds(key)?;
                let name = relative(&key.name, &self.apex)?;
                Ok((key.clone(), Record { name, kind: key.kind.into(), fields: Fields::encode(value)?, ttl }))
            })
            .collect::<Result<Vec<_>, DnsError>>()?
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
                    && changes.iter().any(|change| {
                        let replacement = change.key();
                        change.desired().is_some() && key.name == replacement.name && key.kind != replacement.kind && (key.kind == RecordType::CNAME || replacement.kind == RecordType::CNAME)
                    })
            });
        let requests = cleared.into_iter().chain(rest).map(|(_, pair)| match pair {
            EitherOrBoth::Left(id) => Request::Delete(id),
            EitherOrBoth::Right(record) => Request::Put { id: None, record: record.clone() },
            EitherOrBoth::Both(id, record) => Request::Put { id: Some(id), record: record.clone() },
        });
        sequence(requests, async |request| Ok([self.send(request).await?])).await
    }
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
pub(crate) struct Row {
    id: i64,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    fields: Fields,
    ttl: Option<u32>,
}

#[derive(Deserialize)]
struct Page {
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
    fn decode(&self, key: &RecordKey) -> Result<RData, DnsError> {
        let missing = || DnsError::Incomplete(key.clone());
        let data = self.data.as_deref().ok_or_else(missing)?;
        let target = || absolute(data).map_err(ProviderError::sdk(PROVIDER, "read a DigitalOcean record target"));
        match key.kind {
            RecordType::MX => Ok(RData::MX(MX::new(self.priority.ok_or_else(missing)?, target()?))),
            RecordType::SRV => Ok(RData::SRV(SRV::new(self.priority.ok_or_else(missing)?, self.weight.ok_or_else(missing)?, self.port.ok_or_else(missing)?, target()?))),
            RecordType::CAA => caa(self.flags.ok_or_else(missing)?, self.tag.as_deref().ok_or_else(missing)?, data),
            _ => parse_value(key, data, true),
        }
    }

    fn encode(data: &RData) -> Result<Self, DnsError> {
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
