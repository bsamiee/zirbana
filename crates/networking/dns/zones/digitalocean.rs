use core::cmp::Ordering;
use core::future::ready;
use std::collections::BTreeSet;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use hickory_resolver::proto::rr::{Name, RData, RecordType};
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
use crate::records::presentation::{TextForm, presentation};
use crate::records::{RecordKey, RecordSet, Ttl, absolute, relative};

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

impl NativeRecord {
    fn decode(self, domain: &str, key: &RecordKey) -> Result<RecordSet, DnsError> {
        let ttl = self.ttl.ok_or_else(|| ProviderError::incomplete(PROVIDER, key))?;
        let data = self.fields.data.map(|data| match data.as_str() {
            "@" if key.kind != RecordType::TXT => domain.to_owned(),
            _ => data,
        });
        RecordSet::new(key.name.clone(), Ttl::Seconds(ttl), [Fields { data, ..self.fields }.decode(PROVIDER, key)?])
    }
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

impl Post {
    fn new(apex: &Name, set: &RecordSet, value: &RData) -> Result<Self, DnsError> {
        let key = set.key();
        let ttl = set.ttl().seconds(key)?;
        let fields = Fields::encode(value)?;
        let data = match value {
            RData::CAA(record) if record.tag != "iodef" => fields.data.map(|issuer| format!("{issuer}.")),
            RData::TXT(_) => {
                let text = presentation(value, TextForm::BARE);
                (!text.contains('\\')).ok_or_else(|| DnsError::refused(key, "the provider holds no TXT value that needs a backslash"))?;
                Some(text)
            }
            _ => fields.data,
        };
        Ok(Self { name: relative(&key.name, apex)?, kind: key.kind.into(), fields: Fields { data, ..fields }, ttl })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[async_trait]
impl Kind<Team> for Zone {
    const ENDPOINT: Endpoint = Endpoint { collection: |_| "domains", listings: &[("domains", &[])], tagged_as: None };
    const REPLAY: Replay = Replay::Never;
    const MARKS: bool = false;

    async fn observe(_: &Team, native: Value) -> Result<Observation<Self>, ProviderError> {
        let Domain { name } = PROVIDER.decode(native)?;
        let zone = Self::new(&name, Some(PROVIDER), ["ns1.digitalocean.com", "ns2.digitalocean.com", "ns3.digitalocean.com"]);
        Ok(Observation::new(&name, &name, None, true, zone))
    }

    async fn recover(_: &Team, _: &&str, _: Uuid) -> Result<Option<Observation<Self>>, ProviderError> { Ok(None) }

    async fn create(team: &Team, domain: &str, _: Uuid) -> Result<Submission, ProviderError> {
        let name = TextForm::BARE.name(&absolute(domain).map_err(|error| error.at(PROVIDER))?);
        team.post::<Self>(&["domains"], json!({ "name": name.trim_end_matches('.') })).await
    }

    async fn delete(team: &Team, found: &Observation<Self>, request: Uuid) -> Result<Option<Operation>, ProviderError> {
        unused(team, found).await?;
        team.erase(<Self as Kind<Team>>::ENDPOINT, &found.identity.id, None, request).await
    }
}

#[async_trait]
impl ZoneProvider for Team {
    fn capabilities(&self) -> Capabilities { Capabilities { minimum_ttl: 30, unsupported: &UNSUPPORTED, ..Capabilities::default() } }

    fn serving<'zones>(&'zones self, domain: &'zones str) -> Discovery<'zones, Zone> { stream::once(self.find(Lookup::Id(domain))).try_filter_map(|found| ready(Ok(found))).boxed() }

    async fn records(&self, zone: &Observation<Zone>, keys: Option<&BTreeSet<RecordKey>>) -> Result<Vec<Observation<Record>>, DnsError> {
        let (id, domain, apex) = (&zone.identity.id, &zone.observed.domain, zone.observed.apex()?);
        let name = keys.filter(|keys| keys.iter().map(|key| &key.name).all_equal()).and_then(BTreeSet::first).map(|key| TextForm::BARE.name(&key.name));
        let filter = name.as_deref().map(|name| ("name", name.trim_end_matches('.')));
        let rows = self.client.list::<NativeRecord>(["domains", id, "records"], filter).await?;
        let observe = |row: NativeRecord| {
            let (row_id, key) = (row.id.to_string(), RecordKey::within(&apex, &row.name, &row.kind, TextForm::BARE)?);
            let value = row.decode(domain, &key);
            Ok(Record::observe(key, Some(row_id), Some(value), Value::Null))
        };
        rows.into_iter().map(observe).collect()
    }

    async fn change(&self, zone: &Observation<Zone>, changes: &[RecordChange], held: &[Observation<Record>], _: Uuid) -> Result<Vec<Operation>, DnsError> {
        let (client, id, apex) = (&self.client, &zone.identity.id, zone.observed.apex()?);
        let desired = changes.iter().filter_map(RecordChange::desired).map(RecordSet::key).collect::<Vec<_>>();
        let gives_way = |key: &RecordKey| desired.iter().any(|new| new.name == key.name && new.kind != key.kind && [new.kind, key.kind].contains(&RecordType::CNAME));
        let turn = |(key, row): &(&RecordKey, EitherOrBoth<_, _>)| match row {
            EitherOrBoth::Left(_) if gives_way(key) => Ordering::Less,
            EitherOrBoth::Left(_) => Ordering::Greater,
            EitherOrBoth::Right(_) | EitherOrBoth::Both(..) => Ordering::Equal,
        };
        let requests = row_changes(changes, held).into_iter().sorted_by_key(turn).map(|(_, row)| match row {
            EitherOrBoth::Left(old) => Ok(EitherOrBoth::Left(&old.identity.id)),
            EitherOrBoth::Right((set, value)) => Post::new(&apex, set, value).map(EitherOrBoth::Right),
            EitherOrBoth::Both(old, (set, value)) => Post::new(&apex, set, value).map(|record| EitherOrBoth::Both(&old.identity.id, record)),
        });
        let sent = requests.collect::<Result<Vec<_>, DnsError>>()?.into_iter().map(async |request| {
            let records = ["domains", id.as_str(), "records"];
            match request {
                EitherOrBoth::Left(row) => client.delete(records.into_iter().chain([row.as_str()])).await,
                EitherOrBoth::Right(record) => client.submit(Method::POST, records, Some(&record)).await,
                EitherOrBoth::Both(row, record) => client.submit(Method::PUT, records.into_iter().chain([row.as_str()]), Some(&record)).await,
            }?;
            Ok(None)
        });
        sequence(sent.collect()).await
    }
}
