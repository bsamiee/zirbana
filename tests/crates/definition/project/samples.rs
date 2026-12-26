use core::iter;

use itertools::{Either, Itertools};
use serde_json::{Map, Value, json};
use zirbana::project::{Document, Version};

// --- [TYPES] ---------------------------------------------------------------------------

struct Sampler<'schema, 'path> {
    schema: &'schema Value,
    references: &'path [&'schema Value],
    together: bool,
}

impl<'schema> Sampler<'schema, '_> {
    fn samples(&self, node: &'schema Value, name: &str) -> Vec<Value> {
        let examples = |item| self.samples(item, name);
        match node.get("type").and_then(Value::as_str) {
            _ if let Some((reference, target)) = definition(self.schema, node) => match reference {
                "Message" => messages(),
                _ if self.references.iter().any(|&source| core::ptr::eq(source, node)) => Vec::new(),
                _ => Sampler { schema: self.schema, references: &[self.references, &[node]].concat(), together: self.together }.samples(target, reference),
            },
            _ if let Some(variants) = forms(node) => variants.iter().flat_map(examples).collect(),
            _ if let Some(constant) = node.get("const") => vec![constant.clone()],
            _ if let Some(Value::Array(choices)) = node.get("enum") => choices.clone(),
            Some("object") if let Some(Value::Object(fields)) = node.get("properties") => self.records(node, fields),
            Some("object") => {
                let pattern = node.get("patternProperties").and_then(|patterns| patterns.as_object()?.values().next());
                let values = pattern.or_else(|| node.get("additionalProperties").filter(|item| item.is_object())).map_or_default(examples);
                let grouped = self.together || values.is_empty();
                let entries = values.into_iter().enumerate().map(|(index, value)| {
                    let key = match name {
                        "files" | "mounts" => format!("/k{index}"),
                        "registries" => format!("k{index}:5000"),
                        _ => format!("k{index}"),
                    };
                    (key, value)
                });
                if grouped { vec![Value::from_iter(entries)] } else { entries.map(|entry| Value::from_iter([entry])).collect() }
            }
            Some("array") => node.get("items").into_iter().flat_map(examples).map(|item| Value::Array(vec![item])).collect(),
            Some("integer") => vec![json!(7)],
            Some("number") => vec![json!(0.5)],
            Some("boolean") => vec![json!(true)],
            _ => vec![Value::String(text(node, name))],
        }
    }

    fn records(&self, node: &'schema Value, fields: &'schema Map<String, Value>) -> Vec<Value> {
        let required = node.get("required").and_then(Value::as_array);
        let columns = fields.iter().map(|(key, field)| (key.as_str(), self.samples(field, key))).collect_vec();
        let mandatory = columns.iter().filter(|(key, _)| required.is_some_and(|names| names.iter().any(|field| field == *key)));
        let base = mandatory.map(|(key, samples)| Some(((*key).to_owned(), samples.first()?.clone()))).collect::<Option<Map<_, _>>>();
        base.map_or_else(Vec::new, |base| {
            let variants = if self.together {
                let rows = columns.iter().map(|(_, samples)| samples.len()).max().unwrap_or_default().max(2);
                Either::Left((0..rows).map(|index| {
                    let excluded: &[&str] = if index.is_multiple_of(2) { &["existing"] } else { &["adopt", "mark"] };
                    let selected = columns.iter().filter(|(key, _)| !excluded.contains(key));
                    selected.filter_map(|(key, samples)| Some(((*key).to_owned(), samples.iter().cycle().nth(index)?.clone()))).collect::<Value>()
                }))
            } else {
                let record = |key: &str, sample: &Value| {
                    let adoption = (key == "mark").then(|| ("adopt".to_owned(), json!("adopt")));
                    Value::from_iter(base.clone().into_iter().chain(adoption).chain([(key.to_owned(), sample.clone())]))
                };
                Either::Right(columns.iter().flat_map(move |(key, samples)| samples.iter().map(move |sample| record(key, sample))))
            };
            iter::once(Value::Object(base.clone())).chain(variants).collect()
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn documents(together: bool) -> Vec<Value> {
    let schema = Document::schema();
    Sampler { schema: schema.as_value(), references: &[], together }.samples(schema.as_value(), "document")
}

#[must_use]
pub fn definition<'schema>(schema: &'schema Value, node: &'schema Value) -> Option<(&'schema str, &'schema Value)> {
    let name = node.get("$ref")?.as_str()?.strip_prefix("#/$defs/")?;
    Some((name, schema.get("$defs")?.get(name)?))
}

#[must_use]
pub fn forms(node: &Value) -> Option<&Vec<Value>> { ["anyOf", "oneOf"].into_iter().find_map(|keyword| node.get(keyword)?.as_array()) }

#[must_use]
pub fn is_entry(key: &str) -> bool { key.trim_start_matches('/').trim_end_matches(":5000").strip_prefix('k').is_some_and(|index| index.parse::<usize>().is_ok()) }

fn messages() -> Vec<Value> {
    let line = json!({ "type": "object", "description": "One article", "properties": { "k0": { "type": "string" }, "k1": { "type": "number" } }, "required": ["k0"] });
    let state = json!({ "enum": ["open", 7, true] });
    let whole =
        json!({ "type": "object", "properties": { "k0": { "type": "integer" }, "k1": { "type": "array", "items": line }, "k2": state, "k3": { "type": "boolean" } }, "required": ["k0", "k1"] });
    vec![whole, json!({ "anyOf": [{ "type": "string" }, { "type": "null" }] })]
}

fn text(node: &Value, name: &str) -> String {
    let example = match name {
        _ if let Some(kind) = name.strip_prefix("Id_") => return format!("{kind}:{kind}"),
        "schema" | "version" => Version::VERSION,
        "ZoneId" => "zone:example.com",
        "Address" | "target" | "workload" | "ProcessReference" => "app:app/process:web",
        "Duration" => "1h 30m",
        "Days" => "30d",
        "Interval" => "6h",
        "Size" => "50 MB",
        "HttpProbe" => ":9100/metrics?full=1",
        "callback" => "/orders",
        "path" if node.get("description").and_then(Value::as_str).is_some_and(|description| description.starts_with("URL path")) => "/orders",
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
