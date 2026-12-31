use core::{future::ready, iter};
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Endpoint, Team};
use zirbana_accounts::{Condition, Discovery, Guarantees, Idempotency, Kind, Lookup, Mutations, Observation, Operation, Ownership, Provider, ProviderError, Submission, Supplier};

use super::{Content, Record, Zone, ZoneProvider, apex, bare_name, check_unused, single_name};
use crate::capabilities::{Capabilities, Capacity, TtlLimits, Unsupported};
use crate::changes::Write;
use crate::errors::DnsError;
use crate::records::presentation::{PresentationFormat, decode, encode};
use crate::records::{RecordKey, RecordSet, relative_name};

// --- [VALUES] --------------------------------------------------------------------------

const PROVIDER: Provider = Provider::Digitalocean;

const CAPABILITIES: Capabilities = Capabilities {
    types: Some(&[RecordType::A, RecordType::AAAA, RecordType::CAA, RecordType::CNAME, RecordType::MX, RecordType::NS, RecordType::SRV, RecordType::TXT]),
    ttl: TtlLimits { minimum: 30, lowest: 30, .. },
    separate_records: true,
    ..
};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct Domain {
    name: String,
}

#[derive(Serialize, Deserialize)]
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
    fn decode(&self, domain: &str, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let is_apex = key.kind != RecordType::TXT && self.fields.get("data").is_some_and(|data| data == "@");
        let fields = if is_apex { self.fields.as_object().cloned().into_iter().flatten().chain([("data".to_owned(), format!("{domain}.").into())]).collect() } else { self.fields.clone() };
        RecordSet::from_provider(key, self.ttl, [decode(key, names(key.kind), &fields)])
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [ZONES]

#[async_trait]
impl Kind<Team> for Zone {
    type Native = Domain;

    const ENDPOINT: Endpoint = Endpoint { collection: |_| "domains", listings: &[("domains", &[])], tagged_as: None };
    const GUARANTEES: Guarantees = Guarantees { ownership: Ownership::Unrecorded, idempotency: Idempotency::None };

    fn capabilities() -> Capabilities { CAPABILITIES }

    fn observe(_: &Team, Domain { name }: Domain, (): &()) -> Result<Observation<Self>, ProviderError> {
        let zone = Self::new(&name, Some(PROVIDER), ["ns1.digitalocean.com", "ns2.digitalocean.com", "ns3.digitalocean.com"]);
        Ok(Observation::new(&name, &name, None, Condition::Ready, zone))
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

    async fn capacity(&self, _: &Observation<Zone>) -> Result<Capacity, DnsError> { Ok(Capacity { capabilities: CAPABILITIES, .. }) }

    fn check_values(&self, set: &RecordSet) -> Result<(), DnsError> { bodies(set).map(drop) }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (domain, apex, name) = (&zone.observed.domain, zone.observed.apex()?, single_name(keys));
        let observe = |row: NativeRecord| {
            let key = RecordKey::from_provider(&apex, &row.name, &row.kind, PresentationFormat::ZONE)?;
            let content = Content::from(row.decode(domain, &key));
            Ok(Record::observe(Some(row.id.to_string()), &row.kind, Record { key, ttl: row.ttl, content, native: json!(row) }))
        };
        self.client.list(["domains", &zone.identity.id, "records"], name.as_deref().map(|name| ("name", name))).await?.into_iter().map(observe).collect()
    }

    async fn send(&self, zone: &Observation<Zone>, writes: &[Write<'_>], _: Option<Uuid>) -> Result<Operation, DnsError> {
        let apex = zone.observed.apex()?;
        let requests = writes.iter().map(|Write { key, current, desired }| {
            let name = ("name".to_owned(), Value::from(relative_name(&key.name, &apex)));
            let fields = desired.as_ref().map(bodies).transpose()?.into_iter().flatten().next();
            Ok((current.map(|row| row.identity.id.as_str()), fields.map(|fields| fields.into_iter().chain([name]).collect::<Value>())))
        });
        let send = async |(row, body): (Option<&str>, Option<Value>)| {
            let path = ["domains", &zone.identity.id, "records"].into_iter().chain(row);
            let method = row.map_or(Method::POST, |_| Method::PUT);
            if body.is_some() { self.client.submit(method, path, body.as_ref()).await } else { self.client.delete(path).await }
        };
        Ok(Mutations::new().then_each(requests.collect::<Result<Vec<_>, DnsError>>()?.into_iter().map(send)).await?)
    }

    async fn set_ttl(&self, zone: &Observation<Zone>, row: &Observation<Record>, ttl: u32) -> Result<Operation, ProviderError> {
        let path = ["domains", &zone.identity.id, "records", &row.identity.id];
        self.client.submit(Method::PATCH, path, Some(&json!({ "type": row.observed.key.kind, "ttl": ttl }))).await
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

fn bodies(set: &RecordSet) -> Result<Vec<Map<String, Value>>, DnsError> {
    let (key, ttl) = (set.key(), set.seconds()?);
    let refused = |reason| DnsError::unsupported(key)(Unsupported::Value(reason));
    let encoded = iter::zip(encode(set, names(key.kind))?, set.values()).map(|(mut fields, value)| {
        let data = match value {
            RData::CAA(issuer) if issuer.tag != "iodef" => {
                let authority = str::from_utf8(&issuer.value).ok().filter(|authority| !authority.is_empty() && !authority.contains(';'));
                let reason = "the provider takes the name of an authority in a CAA record, without parameters and never a ban on all of them";
                Some(authority.map(|authority| format!("{authority}.")).ok_or_else(|| refused(reason))?)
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
        fields.extend([("type", json!(key.kind)), ("ttl", ttl.into())].map(|(field, stated)| (field.to_owned(), stated)));
        Ok(fields)
    });
    encoded.collect()
}
