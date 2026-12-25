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
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::rest::{Kind, Rest};
use zirbana_accounts::{Discovery, Lookup, Observation, Operation, Provider, ProviderError, Replay, Submission, Supplier};

use super::{Zone, ZoneProvider, unused};
use crate::changes::{Capabilities, Record, RecordChange, at_names, row_changes, sequence};
use crate::errors::DnsError;
use crate::records::fields::Fields;
use crate::records::{RecordKey, RecordSet, Ttl, relative};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const UNSUPPORTED: [RecordType; 3] = [RecordType::HTTPS, RecordType::PTR, RecordType::SVCB];

// --- [TYPES] ---------------------------------------------------------------------------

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
impl Kind<Team> for Zone {
    const ENDPOINT: Endpoint = Endpoint { collection: |_| "domains", listings: &[("domains", &[])], tagged_as: None };
    const REPLAY: Replay = Replay::Never;
    const MARKS: bool = false;

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Domain { name } = PROVIDER.decode(native)?;
        let served = rows(team, &name, Some(&name), Some("NS")).await?.into_iter().filter(|row| row.name == "@" || row.name.trim_end_matches('.').eq_ignore_ascii_case(&name));
        let zone = Self::new(&name, Some(PROVIDER), served.filter_map(|row| row.fields.data));
        Ok(Observation::new(&name, &name, None, true, zone))
    }

    async fn recover(_: &Team, _: &&str, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { Ok(None) }

    async fn create(team: &Team, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        team.client.submit(Method::POST, ["domains"], Some(&json!({ "name": domain }))).await.map(|()| Submission::new(domain, None))
    }

    async fn delete(team: &Team, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(team, found).await?;
        team.erase(<Self as Kind<Team>>::ENDPOINT, &found.identity.id, None, request).await
    }
}

#[async_trait]
impl ZoneProvider for Team {
    fn capabilities(&self) -> Capabilities { Capabilities { unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> { stream::once(self.find(Lookup::Id(domain))).try_filter_map(|found| ready(Ok(found))).boxed() }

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

async fn rows(team: &Team, domain: &str, name: Option<&str>, kind: Option<&str>) -> Result<Vec<NativeRecord>, ProviderError> {
    let query = [("name", name), ("type", kind)].into_iter().filter_map(|(field, value)| Some((field, value?)));
    team.client.list(["domains", domain, "records"], query).await
}
