use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::{EitherOrBoth, Itertools};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Discovery, Kind, Lookup, Observation, Operation, Provider, ProviderError, Replay, Submission, Supplier};

use super::{Zone, ZoneProvider, bare_name, unused};
use crate::changes::{Capabilities, Record, RecordChange, concluded, row_changes};
use crate::errors::DnsError;
use crate::records::fields::{decode, encode};
use crate::records::presentation::TextForm;
use crate::records::{RecordKey, RecordSet, Ttl, relative};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const CONCURRENT_NAMES: usize = 8;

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
    ttl: Option<u32>,
    #[serde(flatten)]
    fields: Map<String, Value>,
}

impl NativeRecord {
    fn decode(mut self, domain: &str, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let ttl = self.ttl.ok_or_else(|| ProviderError::incomplete(PROVIDER, key))?;
        if key.kind != RecordType::TXT && self.fields.get("data").is_some_and(|data| data == "@") {
            self.fields.insert("data".to_owned(), format!("{domain}.").into());
        }
        RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), [decode(PROVIDER, key, names(key.kind), &self.fields)?])
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Zone {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "domains", listings: &[("domains", &[])], tagged_as: None };
    const REPLAY: Replay = Replay::Never;
    const MARKS: bool = false;

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Domain { name } = PROVIDER.decode(native)?;
        let zone = Self::new(&name, Some(PROVIDER), ["ns1.digitalocean.com", "ns2.digitalocean.com", "ns3.digitalocean.com"]);
        Ok(Observation::new(&name, &name, None, true, zone))
    }

    async fn recover(_: &Team, _: &&str, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { Ok(None) }

    async fn create(team: &Team, domain: &str, _: Uuid) -> Result<Submission, ProviderError> { team.post::<Self>(&["domains"], json!({ "name": bare_name(PROVIDER, domain)? })).await }

    async fn check_removal(team: &Team, found: &Observation<Self>) -> Result<(), ProviderError> { unused(team, found).await }
}

#[async_trait]
impl ZoneProvider for Team {
    fn capabilities(&self) -> Capabilities { Capabilities { minimum_ttl: 30, unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> { stream::once(self.find(Lookup::Id(domain))).try_filter_map(|found| ready(Ok(found))).boxed() }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (domain, apex) = (&zone.observed.domain, zone.observed.apex()?);
        let name = keys.filter(|keys| keys.iter().map(|key| &key.name).all_equal()).and_then(BTreeSet::first).map(|key| TextForm::ZONE.name(&key.name));
        let filter = name.as_deref().map(|name| ("name", name.trim_end_matches('.')));
        let observe = |row: NativeRecord| {
            let (id, key) = (row.id.to_string(), RecordKey::within(&apex, &row.name, &row.kind, TextForm::ZONE)?);
            let value = row.decode(domain, &key);
            Ok(Record::observe(key, Some(id), Some(value), Value::Null))
        };
        self.client.list(["domains", &zone.identity.id, "records"], filter).await?.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let (records, apex) = (["domains", &zone.identity.id, "records"], zone.observed.apex()?);
        let rows = row_changes(changes, held).into_iter().map(|change| match change {
            EitherOrBoth::Left(row) => Ok((&row.observed.key.name, (Some(&row.identity.id), None))),
            EitherOrBoth::Right((set, value)) => Ok((&set.key().name, (None, Some(body(&apex, set, value)?)))),
            EitherOrBoth::Both(row, (set, value)) => Ok((&set.key().name, (Some(&row.identity.id), Some(body(&apex, set, value)?)))),
        });
        let send = async |(row, body): (Option<&String>, Option<Value>)| {
            let path = records.into_iter().chain(row.map(String::as_str));
            let method = row.map_or(Method::POST, |_| Method::PUT);
            if body.is_some() { self.client.submit(method, path, body.as_ref()).await } else { self.client.delete(path).await }.map(|()| None).map_err(DnsError::from)
        };
        let names = rows.collect::<Result<Vec<_>, DnsError>>()?.into_iter().into_group_map().into_iter().sorted_unstable_by_key(|(name, _)| *name);
        let requests = names.map(async |(_, requests)| stream::iter(requests).then(send).collect::<Vec<_>>().await).collect_vec();
        concluded(stream::iter(requests).buffered(CONCURRENT_NAMES).concat().await)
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
    fields.extend([("name", relative(&key.name, apex).into()), ("type", json!(key.kind)), ("ttl", set.ttl().seconds(key)?.into())].map(|(field, stated)| (field.to_owned(), stated)));
    Ok(fields.into())
}
