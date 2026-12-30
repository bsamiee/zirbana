use core::{cell::RefCell, iter};
use std::collections::BTreeSet;

use itertools::{Either, Itertools};
use regex::Regex;
use serde_json::{Map, Value, json};
use zirbana::project::{Document, Version};
use zirbana::resource::connection::Interface;
use zirbana::schema::Annotation;

// --- [VALUES] --------------------------------------------------------------------------

const KEYS: &[(&str, &str)] = &[("", ""), ("/", ""), ("", ":5000"), ("public.", "")];

const PROCESS: &str = "app:app/process:web";

const GRANTED: &str = "studio/production/app:app/database:db@0198c0de-0000-7000-8000-000000000001";

// --- [TYPES] ---------------------------------------------------------------------------

struct Sampler<'schema, 'path> {
    schema: &'schema Value,
    together: bool,
    expanded: &'path RefCell<BTreeSet<&'schema str>>,
    within: Option<&'path [&'schema str]>,
}

impl<'schema> Sampler<'schema, '_> {
    fn limit(&self) -> usize { self.within.map_or(usize::MAX, |_| 1) }

    fn samples(&self, node: &'schema Value, name: &str) -> Vec<Value> {
        let examples = |item| self.samples(item, name);
        match node.get("type").and_then(Value::as_str) {
            _ if let Some((reference, target)) = definition(self.schema, node) => match self.within {
                Some(names) if names.contains(&reference) => Vec::new(),
                None if !self.expanded.borrow_mut().insert(reference) => Sampler { within: Some(&[]), ..*self }.samples(node, name),
                _ if reference == "Message" => messages().into_iter().take(self.limit()).collect(),
                within => Sampler { within: within.map(|names| [names, &[reference]].concat()).as_deref(), ..*self }.samples(target, reference),
            },
            _ if let Some(variants) = forms(node) => variants.iter().map(examples).filter(|samples| !samples.is_empty()).take(self.limit()).flatten().collect(),
            _ if let Some(constant) = node.get("const") => vec![constant.clone()],
            _ if let Some(Value::Array(choices)) = node.get("enum") => choices.iter().take(self.limit()).cloned().collect(),
            Some("object") if let Some(Value::Object(fields)) = node.get("properties") => self.records(node, fields),
            Some("object") => {
                let matched = node.get("patternProperties").and_then(|patterns| patterns.as_object()?.iter().next()).map(|(pattern, item)| (Some(pattern.as_str()), item));
                let named = || node.get("additionalProperties").filter(|item| item.is_object()).map(|item| (node.pointer("/propertyNames/pattern").and_then(Value::as_str), item));
                let Some((pattern, item)) = matched.or_else(named) else { return vec![json!({})] };
                let pattern = pattern.and_then(|pattern| Regex::new(pattern).ok());
                let is_admitted = |key: &String| pattern.as_ref().is_none_or(|pattern| pattern.is_match(key));
                let entries = examples(item).into_iter().enumerate().filter_map(|(index, value)| {
                    let keys = KEYS.iter().map(|(start, end)| format!("{start}k{index}{end}"));
                    Some((keys.find_or_last(is_admitted)?, value))
                });
                let entries = entries.collect_vec();
                if self.together && !entries.is_empty() { vec![Value::from_iter(entries)] } else { entries.into_iter().map(|entry| Value::from_iter([entry])).collect() }
            }
            Some("array") => node.get("items").into_iter().flat_map(examples).map(|item| Value::Array(vec![item])).collect(),
            Some("integer") => vec![json!(7)],
            Some("number") => vec![json!(0.5)],
            Some("boolean") => vec![json!(true)],
            Some("null") => vec![Value::Null],
            _ => vec![Value::String(text(node, name))],
        }
    }

    fn records(&self, node: &'schema Value, fields: &'schema Map<String, Value>) -> Vec<Value> {
        let is_required = |key: &str| node.get("required").and_then(Value::as_array).is_some_and(|names| names.iter().any(|field| field == key));
        let columns = fields.iter().filter(|(key, _)| self.within.is_none() || is_required(key)).map(|(key, field)| (key.as_str(), self.samples(field, key))).collect_vec();
        let mandatory = columns.iter().filter(|(key, _)| is_required(key));
        let base = mandatory.map(|(key, samples)| Some(((*key).to_owned(), samples.first()?.clone()))).collect::<Option<Map<_, _>>>();
        base.map_or_else(Vec::new, |base| {
            let variants = if self.together {
                let rows = columns.iter().map(|(_, samples)| samples.len()).max().unwrap_or_default().max(2);
                Either::Left((0..rows).map(|index| {
                    let excluded: &[&str] = if index.is_multiple_of(2) { &["existing"] } else { &["adopt", "mark"] };
                    let selected = columns.iter().filter(|(key, _)| is_required(key) || !excluded.contains(key));
                    selected.filter_map(|(key, samples)| Some(((*key).to_owned(), samples.iter().cycle().nth(index)?.clone()))).collect::<Value>()
                }))
            } else {
                let record = |key: &str, sample: &Value| {
                    let adoption = (key == "mark").then(|| ("adopt".to_owned(), json!("adopt")));
                    Value::from_iter(base.clone().into_iter().chain(adoption).chain([(key.to_owned(), sample.clone())]))
                };
                Either::Right(columns.iter().flat_map(move |(key, samples)| samples.iter().map(move |sample| record(key, sample))))
            };
            iter::once(Value::Object(base.clone())).chain(variants).map(supplied).take(self.limit()).collect()
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn documents(together: bool) -> Vec<Value> {
    let schema = Document::schema();
    Sampler { schema: schema.as_value(), together, expanded: &RefCell::default(), within: None }.samples(schema.as_value(), "document")
}

#[must_use]
pub fn definition<'schema>(schema: &'schema Value, node: &'schema Value) -> Option<(&'schema str, &'schema Value)> {
    let name = node.get("$ref")?.as_str()?.strip_prefix("#/$defs/")?;
    Some((name, schema.get("$defs")?.get(name)?))
}

#[must_use]
pub fn forms(node: &Value) -> Option<&Vec<Value>> { ["anyOf", "oneOf"].into_iter().find_map(|keyword| node.get(keyword)?.as_array()) }

#[must_use]
pub fn is_entry(key: &str) -> bool {
    let index = |&(start, end): &(&str, &str)| key.strip_prefix(start)?.strip_suffix(end)?.strip_prefix('k');
    KEYS.iter().filter_map(index).any(|index| index.parse::<usize>().is_ok())
}

fn messages() -> Vec<Value> {
    let line = json!({ "type": "object", "description": "One article", "properties": { "k0": { "type": "string" }, "k1": { "type": "number" } }, "required": ["k0"] });
    let state = json!({ "enum": ["open", 7, true] });
    let whole =
        json!({ "type": "object", "properties": { "k0": { "type": "integer" }, "k1": { "type": "array", "items": line }, "k2": state, "k3": { "type": "boolean" } }, "required": ["k0", "k1"] });
    let node = json!({ "type": "object", "properties": { "k0": { "type": "string" }, "k1": { "type": "array", "items": { "$ref": "#/$defs/k0" } } }, "additionalProperties": false });
    let counts = json!({ "type": "object", "additionalProperties": { "anyOf": [{ "type": "integer" }, { "$ref": "#" }] } });
    let tree = json!({ "$defs": { "k0": node, "k1": counts }, "anyOf": [{ "$ref": "#/$defs/k0" }, { "$ref": "#/$defs/k1" }] });
    vec![whole, tree, json!({ "oneOf": [{ "type": "string" }, { "type": "null" }] })]
}

fn supplied(mut record: Value) -> Value {
    let Annotation::Outputs(kinds) = Interface::outputs() else { return record };
    let field = record.get("field").and_then(Value::as_str).map(str::to_owned);
    let gives = |field: &str, kind: &str| kinds.get(kind).is_some_and(|outputs| outputs.fields.contains_key(field));
    if let (Some(field), Some(from)) = (field.filter(|field| !gives(field, "process")), record.get_mut("from").filter(|from| **from == PROCESS)) {
        let segment = kinds.values().find(|outputs| outputs.fields.contains_key(&field)).map_or("setting", |outputs| outputs.segment.as_str());
        *from = Value::String(format!("app:app/{segment}:{segment}"));
    }
    record
}

fn text(node: &Value, name: &str) -> String {
    let describes = |subject: &str| node.get("description").and_then(Value::as_str).is_some_and(|description| description.contains(subject));
    let example = match name {
        _ if let Some(kind) = name.strip_prefix("Id_") => return format!("{kind}:{kind}"),
        "schema" | "version" if node.get("examples").is_none() => Version::VERSION,
        "ZoneId" => "zone:example.com",
        "Address" | "Producer" | "target" | "workload" | "ProcessReference" => PROCESS,
        "RecordedAddress" => GRANTED,
        "EnvironmentAddress" => "studio/production",
        "ExportLocation" => "nas.example.com:/archive",
        "Duration" => "1h 30m",
        "Days" => "30d",
        "Interval" => "6h",
        "Size" => "50 MB",
        "HttpProbe" => ":9100/metrics?full=1",
        "callback" => "/orders",
        "path" if describes("URL path") => "/orders",
        "document" => "openapi.json",
        "GrpcProbe" => ":9090/orders.v1.Orders",
        "image" if node.get("description").is_none() || describes("pinned by digest") => return text(&Value::Null, "reference"),
        "reference" | "builder" | "runtime" => "ghcr.io/acme/shop@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        "ImageRepository" => "ghcr.io/acme/shop",
        "authority" => "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----",
        "Cron" | "cron" | "github.Cron" | "opens" => "0 3 * * 1",
        "github.Repository" => "acme/shop",
        "email" | "from" | "to" if node.get("pattern").is_none() => "ops@example.com",
        "listen" | "SocketAddr" => "192.0.2.7:4318",
        "DatabaseUrl" => "postgresql://zirbana@state.internal/deployments",
        "native" => "com.example.shop:/callback",
        "cwd" => "/srv/shop",
        "endpoint" if describes("tcp://") => "tcp://builder.internal:1234",
        "endpoint" => "https://endpoint.example.com/v1",
        "billingExports" => "shop.billing.gcp_billing_export_v1_0A1B2C",
        "unix" => "/run/incus.socket",
        "key" | "hostKey" | "hostAuthority" if node.get("pattern").and_then(Value::as_str).is_some_and(|pattern| pattern.contains("AAAA")) =>
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti ops@example.com",
        "hostKey" => "ssh-ed25519",
        "certificate" => "ssh-ed25519-cert-v01@openssh.com AAAAIHNz ops",
        "keyExchange" => "curve25519-sha256",
        "cipher" => "aes256-ctr",
        "mac" => "hmac-sha2-256",
        "compression" => "zlib",
        _ => match node.get("format").and_then(Value::as_str) {
            Some("uri") => return format!("https://{}.example.com/v1", name.to_ascii_lowercase()),
            Some("ip" | "ipv4") => "192.0.2.7",
            Some("uuid") => "0198c0de-0000-7000-8000-000000000001",
            _ => return node.get("examples").and_then(|examples| examples.as_array()?.last()?.as_str()).map_or_else(|| name.to_ascii_lowercase(), str::to_owned),
        },
    };
    example.to_owned()
}
