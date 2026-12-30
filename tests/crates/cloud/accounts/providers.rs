use std::{collections::BTreeMap, sync::nonpoison::Mutex};

use async_trait::async_trait;
use derive_more::Debug;
use http::{HeaderMap, Method, Request, StatusCode};
use hyper::body::Bytes;
use serde_json::{Map, Value};
use url::Url;
use zirbana_accounts::http::parse;

use crate::proxy::{Cloud, Outcome, Reply, reply};

// --- [MODULES] -------------------------------------------------------------------------

mod azure;
mod cloudflare;
mod digitalocean;
mod google;
mod harbor;
mod hostinger;
mod incus;
mod neon;

// --- [TYPES] ---------------------------------------------------------------------------

struct Call {
    method: Method,
    path: Vec<String>,
    query: Vec<(String, String)>,
    headers: HeaderMap,
    body: Value,
}

impl Call {
    fn route(&self) -> (&str, Vec<&str>) { (self.method.as_str(), self.path.iter().map(String::as_str).collect()) }

    fn parameter(&self, field: &str) -> Option<&str> { self.parameters(field).next() }

    fn parameters(&self, field: &str) -> impl Iterator<Item = &str> { self.query.iter().filter(move |(name, _)| name == field).map(|(_, value)| value.as_str()) }

    fn pagination(&self, default_size: usize) -> [usize; 2] {
        [("page", 1), ("per_page", default_size)].map(|(key, default)| self.parameter(key).and_then(|value| value.parse().ok()).unwrap_or(default))
    }

    fn token_page<T>(&self, token: &str, size: usize, rows: impl IntoIterator<Item = T>) -> (Vec<T>, Option<usize>) {
        let first = self.parameter(token).and_then(|token| token.parse().ok()).unwrap_or(0_usize);
        let mut rest = rows.into_iter().skip(first);
        (rest.by_ref().take(size).collect(), rest.next().map(|_| first + size))
    }
}

#[derive(Debug, Default)]
pub struct Objects {
    templates: Map<String, Value>,
    resources: BTreeMap<String, Value>,
    sequence: u64,
}

impl Objects {
    pub fn stock(&mut self, kind: &str, path: &str, stated: &Value) { self.insert(path, self.instantiate(kind, stated)); }

    fn template(&self, kind: &str) -> Option<&Value> { self.templates.iter().find_map(|(name, object)| name.eq_ignore_ascii_case(kind).then_some(object)) }

    pub fn publish(&mut self, kind: &str, stated: &Value) { self.templates.insert(kind.to_owned(), self.instantiate(kind, stated)); }

    fn instantiate(&self, kind: &str, stated: &Value) -> Value { merged(self.template(kind).cloned().unwrap_or_default(), stated) }

    fn insert(&mut self, path: impl Into<String>, object: Value) { self.resources.insert(path.into(), object); }

    fn next_id(&mut self) -> u64 {
        self.sequence += 1;
        self.sequence
    }

    fn rows(&self, collection: &str) -> impl Iterator<Item = (&String, &Value)> { self.resources.iter().filter(move |(path, _)| path.rsplit_once('/').is_some_and(|(parent, _)| parent == collection)) }

    fn values(&self, collection: &str) -> impl Iterator<Item = &Value> { self.rows(collection).map(|(_, object)| object) }

    fn remove(&mut self, path: &str) -> Option<Value> {
        let held = self.resources.remove(path)?;
        self.resources.retain(|other, _| other.strip_prefix(path).is_none_or(|rest| !rest.starts_with('/')));
        Some(held)
    }

    fn edit(&mut self, path: &str, stated: &Value) -> Option<&Value> {
        let held = self.resources.get_mut(path)?;
        *held = merged(held.take(), stated);
        Some(held)
    }
}

#[derive(Debug)]
pub struct Shelf {
    templates: &'static [u8],
    respond: fn(&mut Objects, &Call) -> Reply,
    #[debug(skip)]
    prepare: Box<dyn Fn(&mut Objects) + Send + Sync>,
    objects: Mutex<Objects>,
}

macro_rules! providers {
    ($($provider:ident)*) => {$(
        #[must_use]
        pub fn $provider(prepare: impl Fn(&mut Objects) + Send + Sync + 'static) -> Self {
            Self { templates: include_bytes!(concat!("providers/", stringify!($provider), ".json")), respond: $provider::answer, prepare: Box::new(prepare), objects: Mutex::default() }
        }
    )*};
}

impl Shelf {
    providers! { azure cloudflare digitalocean google harbor hostinger incus neon }
}

#[async_trait]
impl Cloud for Shelf {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let address = Url::parse("http://supplier").and_then(|root| root.join(&request.uri().to_string()));
        let Ok(address) = address else { return reply(StatusCode::BAD_REQUEST, "") };
        let (head, body) = request.into_parts();
        let call = Call {
            method: head.method,
            path: address.path_segments().into_iter().flatten().filter_map(decode_segment).collect(),
            query: address.query_pairs().into_owned().collect(),
            headers: head.headers,
            body: parse(&body).unwrap_or_default(),
        };
        (self.respond)(&mut self.objects.lock(), &call)
    }

    async fn reset(&self) -> Outcome {
        let mut objects = Objects { templates: parse(self.templates)?, ..Objects::default() };
        (self.prepare)(&mut objects);
        *self.objects.lock() = objects;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn decode_segment(part: &str) -> Option<String> { url::form_urlencoded::parse(format!("part={}", part.replace('+', "%2B").replace('&', "%26")).as_bytes()).next().map(|(_, text)| text.into_owned()) }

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

fn json_reply(status: StatusCode, body: &Value) -> Reply { reply(status, body.to_string()) }
