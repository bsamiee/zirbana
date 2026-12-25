use std::collections::BTreeMap;
use std::sync::nonpoison::Mutex;

use async_trait::async_trait;
use http::{HeaderMap, Method, Request, StatusCode};
use hyper::body::Bytes;
use serde_json::{Map, Value};
use url::Url;

use crate::internet::{Cloud, Outcome, Reply, reply};

// --- [MODULES] -------------------------------------------------------------------------

mod azure;
mod cloudflare;
mod digitalocean;
mod google;
mod harbor;
mod hostinger;
mod incus;

// --- [TYPES] ---------------------------------------------------------------------------

pub(crate) struct Call {
    pub method: Method,
    pub path: Vec<String>,
    pub query: Vec<(String, String)>,
    pub headers: HeaderMap,
    pub body: Value,
}

impl Call {
    fn route(&self) -> (&str, Vec<&str>) { (self.method.as_str(), self.path.iter().map(String::as_str).collect()) }

    fn asks(&self, field: &str) -> Option<&str> { self.every(field).next() }

    fn every(&self, field: &str) -> impl Iterator<Item = &str> { self.query.iter().filter(move |(name, _)| name == field).map(|(_, value)| value.as_str()) }

    fn page<T>(&self, token: &str, size: usize, rows: impl IntoIterator<Item = T>) -> (Vec<T>, Option<usize>) {
        let first = self.asks(token).and_then(|token| token.parse().ok()).unwrap_or(0_usize);
        let mut rest = rows.into_iter().skip(first);
        (rest.by_ref().take(size).collect(), rest.next().map(|_| first + size))
    }
}

#[derive(Debug, Default)]
pub struct Objects {
    published: Map<String, Value>,
    held: BTreeMap<String, Value>,
    made: u64,
}

#[derive(Debug)]
pub struct Shelf {
    published: &'static str,
    rules: fn(&mut Objects, &Call) -> Reply,
    prepare: fn(&mut Objects),
    objects: Mutex<Objects>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

macro_rules! shelves {
    ($($provider:ident)*) => {$(
        #[must_use]
        pub fn $provider(prepare: fn(&mut Objects)) -> Self {
            Self { published: include_str!(concat!("published/", stringify!($provider), ".json")), rules: $provider::answer, prepare, objects: Mutex::default() }
        }
    )*};
}

impl Shelf {
    shelves! { azure cloudflare digitalocean google harbor hostinger incus }
}

#[async_trait]
impl Cloud for Shelf {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let address = Url::parse("http://supplier").and_then(|root| root.join(&request.uri().to_string()));
        let Ok(address) = address else { return reply(StatusCode::BAD_REQUEST, "") };
        let (head, body) = request.into_parts();
        let call = Call {
            method: head.method,
            path: address.path_segments().into_iter().flatten().filter_map(percent).collect(),
            query: address.query_pairs().into_owned().collect(),
            headers: head.headers,
            body: str::from_utf8(&body).ok().and_then(|text| text.parse().ok()).unwrap_or_default(),
        };
        (self.rules)(&mut self.objects.lock(), &call)
    }

    async fn reset(&self) -> Outcome {
        let mut objects = Objects { published: self.published.parse::<Value>()?.as_object().cloned().unwrap_or_default(), ..Objects::default() };
        (self.prepare)(&mut objects);
        *self.objects.lock() = objects;
        Ok(())
    }
}

impl Objects {
    pub fn stock(&mut self, kind: &str, path: &str, stated: &Value) { self.hold(path, self.like(kind, stated)); }

    fn published(&self, kind: &str) -> Value { self.published.iter().find(|(name, _)| name.eq_ignore_ascii_case(kind)).map_or_default(|(_, object)| object.clone()) }

    pub fn publish(&mut self, kind: &str, stated: &Value) {
        let object = self.like(kind, stated);
        self.published.insert(kind.to_owned(), object);
    }

    fn publishes(&self, kind: &str) -> bool { self.published.keys().any(|name| name.eq_ignore_ascii_case(kind)) }

    fn like(&self, kind: &str, stated: &Value) -> Value { merged(self.published(kind), stated) }

    fn hold(&mut self, path: impl Into<String>, object: Value) { self.held.insert(path.into(), object); }

    fn number(&mut self) -> u64 {
        self.made += 1;
        self.made
    }

    fn rows(&self, collection: &str) -> impl Iterator<Item = (&String, &Value)> { self.held.iter().filter(move |(path, _)| path.rsplit_once('/').is_some_and(|(parent, _)| parent == collection)) }

    fn within(&self, collection: &str) -> impl Iterator<Item = &Value> { self.rows(collection).map(|(_, object)| object) }

    fn remove(&mut self, path: &str) -> Option<Value> {
        let held = self.held.remove(path)?;
        self.held.retain(|other, _| other.strip_prefix(path).is_none_or(|rest| !rest.starts_with('/')));
        Some(held)
    }

    fn edit(&mut self, path: &str, stated: &Value) -> Option<Value> {
        let held = self.held.get_mut(path)?;
        *held = merged(held.take(), stated);
        Some(held.clone())
    }
}

fn percent(part: &str) -> Option<String> { url::form_urlencoded::parse(format!("part={}", part.replace('+', "%2B").replace('&', "%26")).as_bytes()).next().map(|(_, text)| text.into_owned()) }

pub(crate) fn merged(held: Value, stated: &Value) -> Value {
    match (held, stated) {
        (Value::Object(held), Value::Object(stated)) => {
            let mut fields = held;
            for (field, value) in stated {
                let earlier = fields.remove(field).unwrap_or_default();
                fields.insert(field.clone(), merged(earlier, value));
            }
            Value::Object(fields)
        }
        (_, stated) => stated.clone(),
    }
}

fn at<'value>(value: &'value Value, pointer: &str) -> &'value Value { value.pointer(pointer).unwrap_or(&Value::Null) }

fn text<'value>(value: &'value Value, pointer: &str) -> &'value str { at(value, pointer).as_str().unwrap_or_default() }

fn json(status: StatusCode, body: &Value) -> Reply { reply(status, body.to_string()) }
