use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::future::join_all;
use futures::{StreamExt, TryStreamExt};
use hickory_resolver::proto::rr::RecordType;
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Discovery, Location, Lookup, Observation, Operation, Progress, Provider, ProviderError, Replay, Scope, Submission, Supplier};

use super::{Zone, ZoneProvider, named};
use crate::changes::{Capabilities, Record, RecordChange, Row, observations, row_changes, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::{RecordKey, RecordSet, Ttl, absolute, is_supported, relative};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const UNSUPPORTED: [RecordType; 3] = [RecordType::HTTPS, RecordType::PTR, RecordType::SVCB];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, derive_more::From)]
pub struct Zones(pub Team);

#[async_trait]
impl Scope for Zones {
    fn provider(&self) -> Provider { PROVIDER }

    fn location(&self) -> &Location { self.0.location() }

    async fn account(&self) -> Result<Option<String>, ProviderError> { self.0.account().await }

    async fn status(&self, _: &Operation) -> Result<Progress, ProviderError> { Ok(Progress::Finished) }
}

#[async_trait]
impl Supplier<Zone> for Zones {
    fn list(&self) -> Discovery<'_, Zone> { self.0.client.rows::<Domain>(["domains"], []).and_then(async |found| self.zone(&found.name).await).boxed() }

    async fn find(&self, lookup: Lookup<'_>) -> Result<Option<Observation<Zone>>, ProviderError> {
        let Lookup::Id(domain) = lookup else { return Ok(None) };
        match self.0.client.find::<Answer>(["domains", domain]).await? {
            Some(found) => self.zone(&found.domain.name).await.map(Some),
            None => Ok(None),
        }
    }

    fn replay(&self) -> Replay { Replay::Name }

    async fn create(&self, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        let made = self.0.client.write::<Answer>(Method::POST, ["domains"], &json!({ "name": domain })).await?;
        named(domain, PROVIDER, Observation::new(domain, domain, None, true, Zone::new(&made.domain.name, Some(PROVIDER), [""])))
    }

    fn marks(&self) -> bool { false }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.0.client.delete(["domains", &found.identity.id]).await.map(|()| None) }
}

#[async_trait]
impl ZoneProvider for Zones {
    fn capabilities(&self) -> Capabilities { Capabilities { unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    async fn serving(&self, domain: &str) -> Result<Option<Observation<Zone>>, ProviderError> { self.find(Lookup::Id(domain)).await }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (domain, apex) = (&zone.observed.domain, zone.observed.apex()?);
        let names = keys.map(|keys| keys.iter().map(|key| key.name.to_ascii()).collect::<BTreeSet<_>>());
        let rows = match names {
            Some(names) => join_all(names.iter().map(|name| self.rows(domain, Some(name.trim_end_matches('.')), None))).await.into_iter().collect::<Result<Vec<_>, _>>()?,
            None => vec![self.rows(domain, None, None).await?],
        };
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
                Ok(Row { id: Some(row.id.to_string()), revision: None, owner: None, value, native: Value::Null })
            },
        )
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let (client, apex) = (&self.0.client, zone.observed.apex()?);
        let (removed, added) = row_changes(changes, held);
        let retired = removed.into_iter().map(|row| (&row.observed.key, &row.identity.id)).into_group_map();
        let wanted = added
            .into_iter()
            .map(|(set, value)| {
                let key = set.key();
                Ok((key, Post { name: relative(&key.name, &apex)?, kind: key.kind.into(), fields: Fields::encode(value)?, ttl: set.ttl().seconds(key)? }))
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
                    let records = ["domains", zone.observed.domain.as_str(), "records"];
                    let written = match pair {
                        EitherOrBoth::Left(id) => return client.delete(records.into_iter().chain([id.as_str()])).await.map(|()| None).map_err(DnsError::from),
                        EitherOrBoth::Right(record) => client.submit(Method::POST, records, Some(record)).await,
                        EitherOrBoth::Both(id, record) => client.submit(Method::PUT, records.into_iter().chain([id.as_str()]), Some(record)).await,
                    };
                    written.map(|()| None).map_err(DnsError::from)
                })
                .collect(),
        )
        .await
    }
}

impl Zones {
    async fn zone(&self, domain: &str) -> Result<Observation<Zone>, ProviderError> {
        let served = self.rows(domain, Some(domain), Some("NS")).await?.into_iter().filter(|row| row.name == "@" || row.name.trim_end_matches('.').eq_ignore_ascii_case(domain));
        Ok(Observation::new(domain, domain, None, true, Zone::new(domain, Some(PROVIDER), served.filter_map(|row| row.fields.data))))
    }

    async fn rows(&self, domain: &str, name: Option<&str>, kind: Option<&str>) -> Result<Vec<NativeRecord>, ProviderError> {
        let query = [("name", name), ("type", kind)].into_iter().filter_map(|(field, value)| Some((field, value?)));
        self.0.client.list(["domains", domain, "records"], query).await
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
struct NativeRecord {
    id: u64,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    fields: Fields,
    ttl: Option<u32>,
}

#[derive(Serialize)]
struct Post {
    name: String,
    #[serde(rename = "type")]
    kind: &'static str,
    #[serde(flatten)]
    fields: Fields,
    ttl: u32,
}
