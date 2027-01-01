use core::cell::RefCell;
use std::collections::BTreeSet;

use itertools::Itertools;
use regex::Regex;
use serde_json::{Map, Value, json};
use zirbana::project::{Document, Version};

// --- [VALUES] --------------------------------------------------------------------------

const ENTRY: &str = "sample";

// --- [TYPES] ---------------------------------------------------------------------------

struct Sampler<'schema, 'path> {
    schema: &'schema Value,
    expanded: &'path RefCell<BTreeSet<&'schema str>>,
    within: Option<&'path [&'schema str]>,
}

impl<'schema> Sampler<'schema, '_> {
    fn samples(&self, node: &'schema Value, name: &str) -> Vec<Value> {
        let examples = |item| self.samples(item, name);
        let word = node.get("type").and_then(|word| word.as_str().or_else(|| word.as_array()?.last()?.as_str()));
        match word {
            _ if let Some((reference, target)) = definition(self.schema, node) => match self.within {
                Some(names) if names.contains(&reference) => Vec::new(),
                None if !self.expanded.borrow_mut().insert(reference) => Sampler { within: Some(&[]), ..*self }.samples(node, name),
                _ if reference == "Property" => vec![json!("host")],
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
                    let keys = [("", ""), ("/", ""), ("", ":5000"), ("public.", "")].map(|(start, end)| format!("{start}{ENTRY}{index}{end}"));
                    Some((keys.into_iter().find_or_last(is_admitted)?, value))
                });
                Some(entries.collect::<Map<_, _>>()).filter(|entries| !entries.is_empty()).map(Value::Object).into_iter().collect()
            }
            Some("array") => node.get("items").into_iter().flat_map(examples).map(|item| Value::Array(vec![item])).collect(),
            Some("integer") => vec![json!(7)],
            Some("number") => vec![json!(0.5)],
            Some("boolean") => vec![json!(true)],
            Some("null") => vec![Value::Null],
            _ => texts(node, name).into_iter().take(self.limit()).collect(),
        }
    }

    fn records(&self, node: &'schema Value, fields: &'schema Map<String, Value>) -> Vec<Value> {
        let required = node.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect_vec();
        let is_required = |key: &str| required.contains(&key);
        let optional = fields.keys().filter(|key| !is_required(key)).collect_vec();
        let first = |key: &str| optional.iter().position(|other| *other == key).unwrap_or_default();
        let columns = fields.iter().filter(|(key, _)| self.within.is_none() || is_required(key)).map(|(key, field)| {
            let beside = match key.as_str() {
                "mark" => "adopt",
                key => key,
            };
            (first(beside), key, self.samples(field, key))
        });
        let columns = columns.collect_vec();
        let mandatory = columns.iter().filter(|(_, key, _)| is_required(key));
        let Some(base) = mandatory.map(|(_, key, samples)| Some(((*key).clone(), samples.first()?.clone()))).collect::<Option<Map<_, _>>>() else { return Vec::new() };
        let last = columns.iter().map(|(first, _, samples)| first + samples.len()).max().unwrap_or_default();
        let rows = (0..=last).map(|row| {
            let stated = columns.iter().filter_map(|(first, key, samples)| Some(((*key).clone(), samples.get(row.checked_sub(*first)?)?.clone())));
            Value::Object(base.clone().into_iter().chain(stated).collect())
        });
        rows.take(self.limit()).collect()
    }

    fn limit(&self) -> usize { self.within.map_or(usize::MAX, |_| 1) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn documents() -> Vec<Value> {
    let schema = Document::schema();
    Sampler { schema: schema.as_value(), expanded: &RefCell::default(), within: None }.samples(schema.as_value(), "document")
}

pub(crate) fn is_entry(key: &str) -> bool { key.contains(ENTRY) }

fn definition<'schema>(schema: &'schema Value, node: &'schema Value) -> Option<(&'schema str, &'schema Value)> {
    let name = node.get("$ref")?.as_str()?.strip_prefix("#/$defs/")?;
    Some((name, schema.get("$defs")?.get(name)?))
}

fn forms(node: &Value) -> Option<&Vec<Value>> { ["anyOf", "oneOf"].into_iter().find_map(|keyword| node.get(keyword)?.as_array()) }

fn texts(node: &Value, name: &str) -> Vec<Value> {
    const PROCESS: &str = "app:app/process:web";
    let stated = match name {
        _ if let Some(kind) = name.strip_prefix("Id_") => return vec![json!(format!("{kind}:{kind}"))],
        "Address" | "Producer" | "target" | "workload" => PROCESS,
        _ if let Some(Value::Array(examples)) = node.get("examples") => return examples.clone(),
        "schema" | "version" => Version::VERSION,
        "ZoneId" => "zone:example.com",
        "authority" => "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----",
        "builder" | "image" | "reference" | "runtime" => "ghcr.io/acme/shop@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        "github.Repository" => "acme/shop",
        "SocketAddr" => "192.0.2.7:4318",
        _ => match node.get("format").and_then(Value::as_str) {
            Some("uri") => return vec![json!(format!("https://{}.example.com/v1", name.to_ascii_lowercase()))],
            Some("ip" | "ipv4") => "192.0.2.7",
            Some("uuid") => "0198c0de-0000-7000-8000-000000000001",
            _ => return vec![json!(name.to_ascii_lowercase())],
        },
    };
    vec![json!(stated)]
}
