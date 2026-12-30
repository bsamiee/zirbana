use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use itertools::Itertools;
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Discovery, Guarantees, Idempotency, Kind, Lookup, Observation, Operation, Ownership, Provider, ProviderError, Scope, Submission, Supplier};

use super::changes::{check_unused, submit_changes};
use super::fields::{decode, encode, unsupported};
use super::separate_records::{row_changes, single_name};
use super::{ApexTtls, Content, Record, Zone, ZoneProvider, apex, bare_name};
use crate::capabilities::{Capabilities, Capacity, Quota, RequestLimits, SetLimits, TtlLimits, Unsupported};
use crate::errors::DnsError;
use crate::records::{RecordChange, RecordKey, RecordSet, presentation::PresentationFormat, relative_name};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const CAPABILITIES: Capabilities = Capabilities {
    types: &[RecordType::A, RecordType::AAAA, RecordType::CAA, RecordType::CNAME, RecordType::MX, RecordType::NS, RecordType::SRV, RecordType::TXT],
    marked_types: &[],
    ttl: TtlLimits { minimum: 30, lowest: 30, maximum: None, automatic: false },
    set: SetLimits { values: None, texts: None, name_servers: None, characters: None, value_characters: None },
    proxies: false,
    flattens_cnames: false,
    separate_records: true,
};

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

// --- [ZONES]

#[async_trait]
impl Kind<Team> for Zone {
    type Native = Value;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "domains", listings: &[("domains", &[])], tagged_as: None };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Unrecorded, idempotency: Idempotency::None };

    fn capabilities() -> Capabilities { CAPABILITIES }

    async fn observe(team: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Domain { name } = PROVIDER.decode(native)?;
        let zone = Self::new(&name, Some(PROVIDER), ["ns1.digitalocean.com", "ns2.digitalocean.com", "ns3.digitalocean.com"]);
        Ok(Observation::new(&name, &name, None, true, Self { account: team.client.team().await?, ..zone }))
    }

    async fn create(team: &Team, domain: &str, _: Uuid) -> Result<Submission, ProviderError> { team.post(&["domains"], json!({ "name": bare_name(&apex(PROVIDER, domain)?) })).await }

    async fn check_removal(team: &Team, found: &Observation<Self>) -> Result<(), ProviderError> { check_unused(team, found).await }
}

// --- [RECORDS]

#[async_trait]
impl ZoneProvider for Team {
    fn serving<'zones>(&'zones self, apex: &'zones Name) -> Discovery<'zones, Zone> {
        stream::once(async move { Supplier::<Zone>::find(self, Lookup::Id(&bare_name(apex))).await }).try_filter_map(|found| ready(Ok(found))).boxed()
    }

    async fn capacity(&self, _: &Observation<Zone>) -> Result<Capacity, DnsError> {
        Ok(Capacity { capabilities: CAPABILITIES, quota: Quota::default(), request: RequestLimits::default(), protected: BTreeSet::new(), is_signed: false })
    }

    fn check_values(&self, set: &RecordSet) -> Result<(), DnsError> { set.values().iter().try_for_each(|value| fields(set, value).map(drop)) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (domain, apex) = (&zone.observed.domain, zone.observed.apex()?);
        let observe = |mut row: NativeRecord| {
            let (id, key) = (row.id.to_string(), RecordKey::from_provider(&apex, &row.name, &row.kind, PresentationFormat::ZONE)?);
            let content = Content::from(row.decode(domain, &key));
            let native = content.set().map_or_else(|| json!({ "type": row.kind, "ttl": row.ttl, "fields": row.fields }), |_| Value::Null);
            Ok(Record::observe(key, Some(id), content, native))
        };
        rows(self, zone, single_name(keys).as_deref()).await?.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], previous: &[Observation<Record>], _: Option<Uuid>) -> Result<Vec<Operation>, DnsError> {
        let (records, apex) = (["domains", &zone.identity.id, "records"], zone.observed.apex()?);
        let requests = row_changes(changes, previous).map(|(key, change)| {
            let (row, desired) = change.left_and_right();
            let name = ("name".to_owned(), relative_name(&key.name, &apex).into());
            let body = desired.map(|(set, value)| fields(set, value)).transpose()?.map(|fields| fields.into_iter().chain([name]).collect::<Value>());
            Ok((&key.name, (row.map(|row| &row.identity.id), body)))
        });
        let send = async |(row, body): (Option<&String>, Option<Value>)| {
            let path = records.into_iter().chain(row.map(String::as_str));
            let method = row.map_or(Method::POST, |_| Method::PUT);
            if body.is_some() { self.client.submit(method, path, body.as_ref()).await } else { self.client.delete(path).await }.map(|()| None)
        };
        let by_name = requests.collect::<Result<Vec<_>, DnsError>>()?.into_iter().into_group_map().into_iter().sorted_unstable_by_key(|(name, _)| *name);
        submit_changes(self.limits(), by_name.map(|(_, requests)| requests.into_iter().map(send))).await
    }

    async fn apex_ttls(&self, zone: &Observation<Zone>) -> Result<ApexTtls, DnsError> {
        let rows = apex_rows(self, zone).await?.into_iter().map(|(kind, ttl, _)| (kind, ttl));
        ApexTtls::longest(&zone.observed.domain, rows)
    }

    async fn set_apex_ttls(&self, zone: &Observation<Zone>, ttls: ApexTtls) -> Result<Vec<Operation>, DnsError> {
        let changes = apex_rows(self, zone).await?.into_iter().filter_map(|(kind, current, id)| Some((kind, ttls.change(kind, current)?, id)));
        let requests = changes.map(async |(kind, ttl, id)| {
            let path = ["domains", &zone.identity.id, "records", &id.to_string()];
            self.client.submit(Method::PATCH, path, Some(&json!({ "type": kind, "ttl": ttl }))).await.map(|()| None)
        });
        submit_changes(self.limits(), [requests]).await
    }
}

async fn rows(team: &Team, zone: &Observation<Zone>, name: Option<&str>) -> Result<Vec<NativeRecord>, ProviderError> {
    team.client.list(["domains", &zone.identity.id, "records"], name.map(|name| ("name", name))).await
}

async fn apex_rows(team: &Team, zone: &Observation<Zone>) -> Result<Vec<(RecordType, u32, u64)>, ProviderError> {
    let rows = rows(team, zone, Some(&zone.identity.id)).await?;
    Ok(rows.into_iter().filter_map(|row| Some((row.kind.parse().ok()?, row.ttl?, row.id))).collect())
}

const fn names(kind: RecordType) -> &'static [&'static str] {
    match kind {
        RecordType::CAA => &["flags", "tag", "data"],
        RecordType::MX => &["priority", "data"],
        RecordType::SRV => &["priority", "weight", "port", "data"],
        _ => &["data"],
    }
}

fn fields(set: &RecordSet, value: &RData) -> Result<Map<String, Value>, DnsError> {
    let key = set.key();
    let refused = |reason| unsupported(key, Unsupported::Value(reason));
    let mut fields = encode(key, names(key.kind), value)?;
    let data = match value {
        RData::CAA(issuer) if issuer.tag != "iodef" => {
            let authority = str::from_utf8(&issuer.value).ok().filter(|authority| !authority.is_empty() && !authority.contains(';'));
            Some(
                authority
                    .map(|authority| format!("{authority}."))
                    .ok_or_else(|| refused("the provider takes the name of an authority in a CAA record, without parameters and never a ban on all of them"))?,
            )
        }
        RData::TXT(text) => {
            let is_plain = |joined: &String| !joined.starts_with('"') && text.txt_data.iter().map(AsRef::as_ref).eq(joined.as_bytes().chunks(u8::MAX.into()));
            String::from_utf8(text.txt_data.concat()).ok().filter(is_plain)
        }
        _ => None,
    };
    fields.extend(data.map(|data| ("data".to_owned(), data.into())));
    let has_escape = matches!(value, RData::TXT(_)) && fields.get("data").and_then(Value::as_str).is_some_and(|text| text.contains('\\'));
    (!has_escape).ok_or_else(|| refused("the provider holds no TXT value that needs a backslash"))?;
    fields.extend([("type", json!(key.kind)), ("ttl", set.seconds()?.into())].map(|(field, stated)| (field.to_owned(), stated)));
    Ok(fields)
}
