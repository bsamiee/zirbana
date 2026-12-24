use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use futures::future::join_all;
use hickory_resolver::proto::rr::RecordType;
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use zirbana_accounts::digitalocean::Client;
use zirbana_accounts::{Operation, Provider, ProviderError};

use super::{Zone, ZoneProvider, named};
use crate::changes::{Capabilities, ObservedRecord, RecordChange, observations, row_changes, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::{RecordKey, RecordSet, Ttl, absolute, is_supported, relative};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const UNSUPPORTED: [RecordType; 3] = [RecordType::HTTPS, RecordType::PTR, RecordType::SVCB];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Zones {
    pub client: Client,
}

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    async fn read(&self, domain: &str) -> Result<Option<(Zone, Option<Uuid>)>, DnsError> {
        match self.client.find::<Answer>(["domains", domain]).await? {
            None => Ok(None),
            Some(found) => {
                named(domain, PROVIDER, &found.domain.name)?;
                Ok(Some((self.zone(domain).await?, None)))
            }
        }
    }

    async fn create(&self, domain: &str, _: Uuid) -> Result<(Zone, Option<Operation>), DnsError> {
        let made = self.client.write::<Answer>(Method::POST, ["domains"], &json!({ "name": domain })).await?;
        named(domain, PROVIDER, &made.domain.name).map_err(ProviderError::unconfirmed)?;
        self.zone(domain).await.map(|zone| (zone, None)).map_err(|source| ProviderError::unconfirmed(source).into())
    }

    async fn records(&self, zone: &Zone, keys: &BTreeSet<RecordKey>) -> Result<Vec<ObservedRecord>, DnsError> {
        let apex = zone.apex()?;
        let names = keys.iter().map(|key| key.name.to_ascii()).collect::<BTreeSet<_>>();
        let rows = join_all(names.iter().map(|name| self.rows(&zone.domain, name.trim_end_matches('.'), None))).await.into_iter().collect::<Result<Vec<_>, _>>()?;
        observations(
            rows.into_iter().flatten(),
            keys,
            |row| {
                let name = match row.name.as_str() {
                    "@" => Ok(apex.clone()),
                    name if name.ends_with('.') => absolute(name),
                    name => absolute(&format!("{name}.{apex}")),
                }?;
                Ok(RecordKey { name, kind: row.kind.parse().unwrap_or(RecordType::Unknown(0)) })
            },
            |row, key| {
                let decode = || {
                    let ttl = row.ttl.ok_or_else(|| ProviderError::incomplete(PROVIDER, key))?;
                    RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), [row.fields.decode(PROVIDER, key)?])
                };
                let value = (is_supported(key.kind) && !UNSUPPORTED.contains(&key.kind)).then(decode).transpose()?;
                Ok((value, None, row.id.into()))
            },
        )
    }

    async fn change(&self, zone: &Zone, changes: &[RecordChange], held: &[ObservedRecord], _: &str) -> Result<Vec<Operation>, DnsError> {
        let apex = zone.apex()?;
        let (removed, added) = row_changes(changes, held);
        let retired = removed.into_iter().map(|row| (&row.key, row.native.to_string())).into_group_map();
        let wanted = added
            .into_iter()
            .map(|(set, value)| {
                let key = set.key();
                Ok((key, Record { name: relative(&key.name, &apex)?, kind: key.kind.into(), fields: Fields::encode(value)?, ttl: set.ttl().seconds(key)? }))
            })
            .collect::<Result<Vec<_>, DnsError>>()?
            .into_iter()
            .into_group_map();
        let clears_name = |key: &RecordKey| {
            let replaces = |other: &RecordKey| other.name == key.name && other.kind != key.kind && [other.kind, key.kind].contains(&RecordType::CNAME);
            wanted.keys().any(|other| replaces(other))
        };
        let requests = changes
            .iter()
            .map(RecordChange::key)
            .flat_map(|key| {
                let ids = retired.get(key).into_iter().flatten();
                ids.zip_longest(wanted.get(key).into_iter().flatten()).map(move |pair| (key, pair))
            })
            .sorted_by_key(|(key, pair)| !(pair.is_left() && clears_name(key)));
        sequence(
            requests
                .map(async |(_, pair)| {
                    let records = ["domains", zone.domain.as_str(), "records"];
                    let written = match pair {
                        EitherOrBoth::Left(id) => return self.client.delete(records.into_iter().chain([id.as_str()])).await.map(|()| None).map_err(DnsError::from),
                        EitherOrBoth::Right(record) => self.client.submit(Method::POST, records, Some(record)).await,
                        EitherOrBoth::Both(id, record) => self.client.submit(Method::PUT, records.into_iter().chain([id.as_str()]), Some(record)).await,
                    };
                    written.map(|()| None).map_err(DnsError::from)
                })
                .collect(),
        )
        .await
    }
}

impl Zones {
    async fn zone(&self, domain: &str) -> Result<Zone, ProviderError> {
        let served = self.rows(domain, domain, Some("NS")).await?.into_iter().filter(|row| row.name == "@" || row.name.trim_end_matches('.').eq_ignore_ascii_case(domain));
        Ok(Zone::new(domain, Some(PROVIDER), domain.to_owned(), served.filter_map(|row| row.fields.data)))
    }

    async fn rows(&self, domain: &str, name: &str, kind: Option<&str>) -> Result<Vec<Row>, ProviderError> {
        #[derive(Deserialize)]
        struct Page {
            domain_records: Vec<Row>,
        }
        let query = BTreeMap::from([("name", Some(name)), ("type", kind)]);
        self.client.list(["domains", domain, "records"], query.into_iter().filter_map(|(field, value)| Some((field, value?))), |page: Page| page.domain_records).await
    }
}

#[derive(Deserialize)]
struct Answer {
    domain: Domain,
}

#[derive(Deserialize)]
struct Domain {
    name: String,
}

#[derive(Deserialize)]
struct Row {
    id: u64,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    fields: Fields,
    ttl: Option<u32>,
}

#[derive(Serialize)]
struct Record {
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    fields: Fields,
    ttl: u32,
}
