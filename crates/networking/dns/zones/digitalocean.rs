use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Discovery, Kind, Lookup, Observation, Operation, Provider, ProviderError, Replay, Submission, Supplier};

use super::record_requests::{batch_by_name, individual_record_changes, record_names, submit_changes};
use super::{Zone, ZoneProvider, apex, bare_name, unused};
use crate::changes::{Capabilities, Record, RecordChange};
use crate::errors::DnsError;
use crate::records::presentation::{PresentationFormat, decode, encode};
use crate::records::{RecordKey, RecordSet, relative_name};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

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
    ttl: Option<u32>,
    #[serde(flatten)]
    fields: Value,
}

impl NativeRecord {
    fn decode(&mut self, domain: &str, key: &RecordKey) -> Result<RecordSet, DnsError> {
        if key.kind != RecordType::TXT
            && let Some(data) = self.fields.get_mut("data")
            && *data == "@"
        {
            *data = format!("{domain}.").into();
        }
        RecordSet::from_provider(key, self.ttl, [decode(key, names(key.kind), &self.fields)])
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Zone {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "domains", listings: &[("domains", &[])], tagged_as: None };
    const REPLAY: Replay = Replay::Never;
    const MARKS: bool = false;

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Domain { name } = PROVIDER.decode(native)?;
        let zone = Self::new(&name, Some(PROVIDER), ["ns1.digitalocean.com", "ns2.digitalocean.com", "ns3.digitalocean.com"]);
        Ok(Observation::new(&name, &name, None, true, Self { account: team.client.team().await?, ..zone }))
    }

    async fn recover(_: &Team, _: &&str, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { Ok(None) }

    async fn create(team: &Team, domain: &str, _: Uuid) -> Result<Submission, ProviderError> { team.post(&["domains"], json!({ "name": bare_name(&apex(PROVIDER, domain)?) })).await }

    async fn check_removal(team: &Team, found: &Observation<Self>) -> Result<(), ProviderError> { unused(team, found).await }
}

#[async_trait]
impl ZoneProvider for Team {
    fn capabilities(&self) -> Capabilities { Capabilities { minimum_ttl: 30, unsupported: &[RecordType::HTTPS, RecordType::PTR, RecordType::SVCB], ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> {
        stream::once(async move { Supplier::<Zone>::find(self, Lookup::Id(&bare_name(apex))).await }).try_filter_map(|found| ready(Ok(found))).boxed()
    }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (domain, apex) = (&zone.observed.domain, zone.observed.apex()?);
        let name = keys.map(record_names).and_then(|names| names.into_iter().exactly_one().ok()).map(bare_name);
        let filter = name.as_deref().map(|name| ("name", name));
        let observe = |mut row: NativeRecord| {
            let (id, key) = (row.id.to_string(), RecordKey::from_provider(&apex, &row.name, &row.kind, PresentationFormat::ZONE)?);
            let value = row.decode(domain, &key);
            let native = value.as_ref().err().map_or(Value::Null, |_| json!({ "type": row.kind, "ttl": row.ttl, "fields": row.fields }));
            Ok(Record::observe(key, Some(id), Some(value), native))
        };
        self.client.list(["domains", &zone.identity.id, "records"], filter).await?.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let (records, apex) = (["domains", &zone.identity.id, "records"], zone.observed.apex()?);
        let rows = individual_record_changes(changes, held).into_iter().map(|(name, change)| {
            let (row, wanted) = change.left_and_right();
            Ok((name, (row.map(|row| &row.identity.id), wanted.map(|(set, value)| body(&apex, set, value)).transpose()?)))
        });
        let send = async |(row, body): (Option<&String>, Option<Value>)| {
            let path = records.into_iter().chain(row.map(String::as_str));
            let method = row.map_or(Method::POST, |_| Method::PUT);
            if body.is_some() { self.client.submit(method, path, body.as_ref()).await } else { self.client.delete(path).await }.map(|()| None)
        };
        submit_changes(batch_by_name(rows.collect::<Result<Vec<_>, DnsError>>()?, |_, _| false).map(|requests| requests.into_iter().map(send))).await
    }
}

const fn names(kind: RecordType) -> &'static [&'static str] {
    match kind {
        RecordType::CAA => &["flags", "tag", "data"],
        RecordType::MX => &["priority", "data"],
        RecordType::SRV => &["priority", "weight", "port", "data"],
        _ => &["data"],
    }
}

fn body(apex: &Name, set: &RecordSet, value: &RData) -> Result<Value, DnsError> {
    let (key, names) = (set.key(), names(set.key().kind));
    let mut fields = encode(value, names)?;
    let data = match value {
        RData::CAA(issuer) if issuer.tag != "iodef" => fields.get("data").and_then(Value::as_str).map(|domain| format!("{domain}.").into()),
        RData::TXT(text) => {
            let is_plain = |joined: &String| !joined.starts_with('"') && text.txt_data.iter().map(AsRef::as_ref).eq(joined.as_bytes().chunks(u8::MAX.into()));
            String::from_utf8(text.txt_data.concat()).ok().filter(is_plain).map(Value::from)
        }
        _ => None,
    };
    fields.extend(data.map(|data| ("data".to_owned(), data)));
    let has_escape = matches!(value, RData::TXT(_)) && fields.get("data").and_then(Value::as_str).is_some_and(|text| text.contains('\\'));
    (!has_escape).ok_or_else(|| DnsError::refused(key, "the provider holds no TXT value that needs a backslash"))?;
    fields.extend([("name", relative_name(&key.name, apex).into()), ("type", json!(key.kind)), ("ttl", set.seconds()?.into())].map(|(field, stated)| (field.to_owned(), stated)));
    Ok(fields.into())
}
