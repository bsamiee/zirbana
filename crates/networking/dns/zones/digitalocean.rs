use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RecordType};
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::Team;
use zirbana_accounts::{Discovery, Observation, Operation, Provider, ProviderError, Submission};

use super::{Zone, ZoneProvider};
use crate::changes::{Capabilities, Record, RecordChange, at_names, row_changes, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::{RecordKey, RecordSet, Ttl, relative};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const UNSUPPORTED: [RecordType; 3] = [RecordType::HTTPS, RecordType::PTR, RecordType::SVCB];

// --- [TYPES] ---------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl ZoneProvider for Team {
    fn capabilities(&self) -> Capabilities { Capabilities { unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    fn zones<'zones>(&'zones self, domain: Option<&'zones str>) -> Discovery<'zones, Zone> {
        match domain {
            Some(domain) => stream::once(self.read(domain)).try_filter_map(|found| ready(Ok(found))).boxed(),
            None => self.client.rows::<Domain>(["domains"], []).and_then(async |found| observed(self, &found.name).await).boxed(),
        }
    }

    async fn read(&self, id: &str) -> Result<Option<Observation<Zone>>, ProviderError> {
        match self.client.find::<Answer>(["domains", id]).await? {
            Some(found) => observed(self, &found.domain.name).await.map(Some),
            None => Ok(None),
        }
    }

    async fn create(&self, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        self.client.submit(Method::POST, ["domains"], Some(&json!({ "name": domain }))).await.map(|()| Submission::new(domain, None))
    }

    async fn delete(&self, found: &Observation<Zone>, _: Uuid) -> Result<Option<Operation>, ProviderError> { self.client.delete(["domains", &found.identity.id]).await.map(|()| None) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (domain, apex) = (&zone.observed.domain, zone.observed.apex()?);
        let rows = at_names(keys, async |name| rows(self, domain, name.map(Name::to_ascii).as_deref().map(|name| name.trim_end_matches('.')), None).await);
        let observe = |row: NativeRecord| {
            let key = RecordKey::within(&apex, &row.name, &row.kind)?;
            let value = row.ttl.ok_or_else(|| ProviderError::incomplete(PROVIDER, &key).into());
            let value = value.and_then(|ttl| RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), [row.fields.decode(PROVIDER, &key)?]));
            Ok(Record::observe(key, Some(row.id.to_string()), Some(value), Value::Null))
        };
        rows.await?.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let (client, apex) = (&self.client, zone.observed.apex()?);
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

async fn observed(team: &Team, domain: &str) -> Result<Observation<Zone>, ProviderError> {
    let served = rows(team, domain, Some(domain), Some("NS")).await?.into_iter().filter(|row| row.name == "@" || row.name.trim_end_matches('.').eq_ignore_ascii_case(domain));
    Ok(Observation::new(domain, domain, None, true, Zone::new(domain, Some(PROVIDER), served.filter_map(|row| row.fields.data))))
}

async fn rows(team: &Team, domain: &str, name: Option<&str>, kind: Option<&str>) -> Result<Vec<NativeRecord>, ProviderError> {
    let query = [("name", name), ("type", kind)].into_iter().filter_map(|(field, value)| Some((field, value?)));
    team.client.list(["domains", domain, "records"], query).await
}
