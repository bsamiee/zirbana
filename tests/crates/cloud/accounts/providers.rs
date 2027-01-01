use core::iter;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use derive_more::Debug;
use http::{HeaderMap, Method, Request, StatusCode, header::AUTHORIZATION, header::CONTENT_TYPE};
use hyper::body::Bytes;
use itertools::Itertools;
use serde_json::{Map, Value, json};
use url::{Url, form_urlencoded};
use zirbana_accounts::http::parse;

use crate::proxy::{Cloud, Outcome, Reply, reply};

// --- [MODULES] -------------------------------------------------------------------------

mod aws;
mod azure;
mod backblaze;
mod cloudflare;
mod digitalocean;
mod github;
mod google;
mod harbor;
mod hostinger;
mod incus;
mod neon;
mod netbird;
mod tailscale;

// --- [TYPES] ---------------------------------------------------------------------------

type Answered<T = Reply> = Result<T, StatusCode>;

struct Call {
    method: Method,
    path: Vec<String>,
    query: Vec<(String, String)>,
    headers: HeaderMap,
    body: Value,
    content: Bytes,
}

impl Call {
    fn route(&self) -> (&str, Vec<&str>) { (self.method.as_str(), self.path.iter().map(String::as_str).collect()) }
    fn parameter(&self, field: &str) -> Option<&str> { self.parameters(field).next() }
    fn parameters(&self, field: &str) -> impl Iterator<Item = &str> { self.query.iter().filter(move |(name, _)| name == field).map(|(_, value)| value.as_str()) }
    fn token(&self) -> &str { self.headers.get(AUTHORIZATION).and_then(|login| login.to_str().ok()?.strip_prefix("Bearer ")).unwrap_or_default() }

    fn pagination(&self, default_size: usize) -> [usize; 2] {
        [("page", 1), ("per_page", default_size)].map(|(key, default)| self.parameter(key).and_then(|value| value.parse().ok()).unwrap_or(default))
    }
}

#[derive(Debug, Clone, Copy)]
enum Identity {
    Path,
    Fields(&'static [&'static str]),
}

impl Default for Identity {
    fn default() -> Self { Self::Fields(&[]) }
}

#[derive(Debug, Default)]
pub struct Objects {
    templates: Map<String, Value>,
    identity: Identity,
    resources: BTreeMap<String, Value>,
    hidden: BTreeMap<String, StatusCode>,
    sequence: u64,
}

impl Objects {
    pub fn publish(&mut self, kind: &str, stated: &Value) { self.templates.insert(kind.to_owned(), merged(self.template(kind).cloned().unwrap_or_default(), stated)); }

    fn template(&self, kind: &str) -> Option<&Value> { self.templates.iter().find_map(|(name, object)| name.eq_ignore_ascii_case(kind).then_some(object)) }
    fn page_size(&self, default: usize) -> usize { self.template("pageSize").and_then(Value::as_u64).and_then(|size| size.try_into().ok()).unwrap_or(default) }

    // --- [RESOURCES]

    pub fn get(&self, place: &str) -> Option<&Value> { self.resources.get(&self.key(place)) }

    pub fn rows(&self, collection: &str) -> impl Iterator<Item = (&String, &Value)> {
        let collection = self.key(collection);
        self.resources.iter().filter(move |(place, _)| place.rsplit_once('/').is_some_and(|(parent, _)| parent == collection))
    }

    pub fn counts(&self) -> HashMap<String, usize> {
        let kinds = self.resources.keys().filter_map(|place| place.rsplit('/').nth(1)).filter(|kind| !["actions", "operations"].contains(kind));
        kinds.map(str::to_owned).counts()
    }

    pub fn stock(&mut self, place: &str, stated: &Value) { drop(self.create(place, stated)); }

    pub fn edit(&mut self, place: &str, stated: &Value) -> Option<&Value> {
        let held = self.resources.get_mut(&self.key(place))?;
        *held = merged(held.take(), stated);
        Some(held)
    }

    fn replace(&mut self, place: &str, stated: &Value) -> Option<&Value> {
        let held = self.resources.get_mut(&self.key(place))?;
        held.as_object_mut()?.extend(stated.as_object()?.clone());
        Some(held)
    }

    pub fn remove(&mut self, place: &str) -> Option<Value> {
        let place = self.key(place);
        let held = self.resources.remove(&place)?;
        self.resources.retain(|other, _| other.strip_prefix(&place).is_none_or(|rest| !rest.starts_with('/')));
        Some(held)
    }

    fn key(&self, place: &str) -> String {
        let place = place.trim_start_matches('/');
        if matches!(self.identity, Identity::Path) { place.to_ascii_lowercase() } else { place.to_owned() }
    }

    fn values(&self, collection: &str) -> impl Iterator<Item = &Value> { self.rows(collection).map(|(_, object)| object) }

    fn create(&mut self, place: &str, stated: &Value) -> Value {
        let (parent, name) = place.rsplit_once('/').unwrap_or(("", place));
        let published = parent.rsplit('/').next().and_then(|kind| self.template(kind)).or_else(|| self.template(name)).cloned().unwrap_or_default();
        let identity = match self.identity {
            Identity::Path => Some(json!({ "id": format!("/{}", place.trim_start_matches('/')), "name": name, "etag": "1" })),
            Identity::Fields(fields) => fields.iter().find_map(|field| {
                let id = if published.get(field)?.is_number() { json!(name.parse::<u64>().ok()?) } else { json!(name) };
                Some(json!({ (*field): id }))
            }),
        };
        self.insert(place, merged(merged(published, &identity.unwrap_or_else(|| json!({}))), stated)).clone()
    }

    fn insert(&mut self, place: &str, object: Value) -> &Value { self.resources.entry(self.key(place)).insert_entry(object).into_mut() }

    fn next_id(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    // --- [REFUSALS]

    pub fn hide(&mut self, place: &str, status: StatusCode) { self.hidden.insert(place.to_owned(), status); }
    pub fn show(&mut self, place: &str) { self.hidden.remove(place); }
}

macro_rules! providers {
    ($($provider:ident: $identity:expr,)*) => {$(
        pub fn $provider(prepare: impl Fn(&mut Objects) + Send + Sync + 'static) -> Self {
            let templates = include_bytes!(concat!("providers/", stringify!($provider), ".json"));
            Self { templates, identity: $identity, respond: $provider::answer, prepare: Box::new(prepare), objects: Mutex::default() }
        }
    )*};
}

#[derive(Debug)]
pub struct Shelf {
    templates: &'static [u8],
    identity: Identity,
    respond: fn(&mut Objects, &Call) -> Answered,
    #[debug(skip)]
    prepare: Box<dyn Fn(&mut Objects) + Send + Sync>,
    objects: Mutex<Objects>,
}

impl Shelf {
    providers! {
        aws: Identity::Fields(&[
            "capacityReservationId", "instanceId", "volumeId", "imageId", "groupId", "subnetId", "vpcId", "instanceType",
            "DBInstanceIdentifier", "DBSnapshotIdentifier", "FileSystemId", "MountTargetId",
        ]),
        azure: Identity::Path,
        backblaze: Identity::Fields(&["bucketName"]),
        cloudflare: Identity::Fields(&["id", "name"]),
        digitalocean: Identity::Fields(&["id", "ip", "name"]),
        github: Identity::Fields(&["id", "number", "sha"]),
        google: Identity::Fields(&["name"]),
        harbor: Identity::Fields(&["name"]),
        hostinger: Identity::Fields(&["id"]),
        incus: Identity::Fields(&["name", "fingerprint", "server_name"]),
        neon: Identity::Fields(&["id"]),
        netbird: Identity::Fields(&["id"]),
        tailscale: Identity::Fields(&["nodeId", "id"]),
    }

    pub fn change<T>(&self, change: impl FnOnce(&mut Objects) -> T) -> T { change(&mut self.objects.lock()) }
}

#[async_trait]
impl Cloud for Shelf {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let address = Url::parse("http://supplier").and_then(|root| root.join(&request.uri().to_string()));
        let Ok(address) = address else { return reply(StatusCode::BAD_REQUEST, "") };
        let (head, body) = request.into_parts();
        let is_form = head.headers.get(CONTENT_TYPE).is_some_and(|kind| kind.as_bytes().starts_with(b"application/x-www-form-urlencoded"));
        let form = form_urlencoded::parse(if is_form { &body } else { b"" });
        let call = Call {
            method: head.method,
            path: address.path_segments().into_iter().flatten().filter_map(decode_segment).collect(),
            query: iter::chain(address.query_pairs(), form).map(|(field, value)| (field.into_owned(), value.into_owned())).collect(),
            headers: head.headers,
            body: parse(&body).unwrap_or_default(),
            content: body,
        };
        let (path, mut objects) = (call.path.join("/"), self.objects.lock());
        let is_named = |held: &str| path.strip_suffix(held).is_some_and(|parent| parent.is_empty() || parent.ends_with('/'));
        let hidden = objects.hidden.iter().find(|(held, _)| call.method == Method::GET && is_named(held)).map(|(_, status)| *status);
        let answered = hidden.map_or_else(|| (self.respond)(&mut objects, &call), Err);
        answered.unwrap_or_else(|status| json_reply(status, &json!({ "error": { "code": status.as_u16(), "message": status.canonical_reason() }, "error_code": status.as_u16() })))
    }

    async fn reset(&self) -> Outcome {
        let mut objects = Objects { templates: parse(self.templates)?, identity: self.identity, ..Objects::default() };
        (self.prepare)(&mut objects);
        *self.objects.lock() = objects;
        Ok(())
    }
}

#[async_trait]
impl Cloud for Arc<Shelf> {
    async fn answer(&self, request: Request<Bytes>) -> Reply { Shelf::answer(self, request).await }
    async fn reset(&self) -> Outcome { Shelf::reset(self).await }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode_segment(part: &str) -> Option<String> { form_urlencoded::parse(format!("part={}", part.replace('+', "%2B").replace('&', "%26")).as_bytes()).next().map(|(_, text)| text.into_owned()) }

fn merged(held: Value, stated: &Value) -> Value {
    let (Value::Object(mut fields), Value::Object(changes)) = (held, stated) else { return stated.clone() };
    for (field, value) in changes {
        let current = fields.entry(field).or_insert(Value::Null);
        *current = merged(current.take(), value);
    }
    Value::Object(fields)
}

fn at<'value>(value: &'value Value, pointer: &str) -> &'value Value { value.pointer(pointer).unwrap_or(&Value::Null) }
fn array<'value>(value: &'value Value, pointer: &str) -> &'value [Value] { at(value, pointer).as_array().map_or_default(Vec::as_slice) }
fn text<'value>(value: &'value Value, pointer: &str) -> &'value str { at(value, pointer).as_str().unwrap_or_default() }

fn page<T>(token: Option<&str>, size: usize, rows: impl IntoIterator<Item = T>) -> (Vec<T>, Option<String>) {
    let first = token.and_then(|token| token.parse().ok()).unwrap_or(0_usize);
    let mut rest = rows.into_iter().skip(first);
    (rest.by_ref().take(size).collect(), rest.next().map(|_| (first + size).to_string()))
}

fn json_reply(status: StatusCode, body: &Value) -> Reply { reply(status, body.to_string()) }
fn found(body: &Value) -> Reply { json_reply(StatusCode::OK, body) }

// --- [EXPORTS] -------------------------------------------------------------------------

pub use aws::Moto;
