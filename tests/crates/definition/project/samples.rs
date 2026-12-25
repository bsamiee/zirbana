use core::iter;

use serde_json::{Map, Value, json};
use zirbana::project::{Document, Version};

// --- [TYPES] ---------------------------------------------------------------------------

struct Sampler<'schema> {
    schema: &'schema Value,
    together: bool,
}

impl<'schema> Sampler<'schema> {
    fn samples(&self, node: &'schema Value, name: &str) -> Vec<Value> {
        let each = |item| self.samples(item, name);
        match definition(self.schema, node) {
            Some(("Message", _)) => return messages(),
            Some((defined, target)) => return self.samples(target, defined),
            None => {}
        }
        if let Some(forms) = forms(node) {
            return forms.iter().flat_map(each).collect();
        }
        match (node.get("const"), node.get("enum"), node.get("type").and_then(Value::as_str), node.get("properties")) {
            (Some(word), ..) => vec![word.clone()],
            (_, Some(Value::Array(words)), ..) => words.clone(),
            (.., Some("object"), Some(Value::Object(fields))) => self.records(node, fields),
            (.., Some("object"), _) => {
                let patterned = node.get("patternProperties").and_then(|patterns| patterns.as_object()?.values().next());
                let rows = patterned.or_else(|| node.get("additionalProperties").filter(|item| item.is_object())).map_or_default(each);
                let rows = rows.into_iter().enumerate().map(|(index, row)| (format!("k{index}{}", if name == "registries" { ":5000" } else { "" }), row)).collect::<Map<_, _>>();
                if self.together || rows.is_empty() { vec![Value::Object(rows)] } else { rows.into_iter().map(|row| Value::from_iter([row])).collect() }
            }
            (.., Some("array"), _) => node.get("items").into_iter().flat_map(each).map(|item| json!([item])).collect(),
            (.., Some("integer" | "number"), _) => vec![json!(7)],
            (.., Some("boolean"), _) => vec![json!(true)],
            _ => vec![json!(text(node, name))],
        }
    }

    fn records(&self, node: &'schema Value, fields: &'schema Map<String, Value>) -> Vec<Value> {
        let required = |key: &str| node.get("required").and_then(Value::as_array).is_some_and(|required| required.iter().any(|field| field == key));
        let columns = fields.iter().map(|(key, field)| (key.as_str(), self.samples(field, key))).collect::<Vec<_>>();
        let least = columns.iter().filter(|(key, _)| required(key)).filter_map(|(key, samples)| Some(((*key).to_owned(), samples.first()?.clone()))).collect::<Map<_, _>>();
        let beside = |key: &str| (key == "mark").then(|| ("adopt".to_owned(), json!("adopt")));
        let stating = |key: &str, sample: &Value| Value::from_iter(least.clone().into_iter().chain(beside(key)).chain([(key.to_owned(), sample.clone())]));
        let alone = columns.iter().flat_map(|(key, samples)| samples.iter().map(|sample| stating(key, sample)));
        let row = |index: usize| {
            let unchosen: &[&str] = if index.is_multiple_of(2) { &["existing"] } else { &["adopt", "mark"] };
            let cells = columns.iter().filter(|(key, _)| !unchosen.contains(key)).filter_map(|(key, samples)| Some(((*key).to_owned(), samples.get(index % samples.len())?.clone())));
            Value::from_iter(cells)
        };
        let rows = columns.iter().map(|(_, samples)| samples.len()).max().unwrap_or_default().max(2);
        iter::once(Value::Object(least.clone())).chain(if self.together { (0..rows).map(row).collect::<Vec<_>>() } else { alone.collect() }).collect()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn documents(together: bool) -> Vec<Value> {
    let schema = Document::schema();
    Sampler { schema: schema.as_value(), together }.samples(schema.as_value(), "document")
}

#[must_use]
pub fn definition<'schema>(schema: &'schema Value, node: &'schema Value) -> Option<(&'schema str, &'schema Value)> {
    let name = node.get("$ref")?.as_str()?.strip_prefix("#/$defs/")?;
    Some((name, schema.get("$defs")?.get(name)?))
}

#[must_use]
pub fn forms(node: &Value) -> Option<&Vec<Value>> { ["anyOf", "oneOf"].into_iter().find_map(|keyword| node.get(keyword)?.as_array()) }

#[must_use]
pub fn is_entry(key: &str) -> bool { key.trim_end_matches(":5000").strip_prefix('k').is_some_and(|index| index.parse::<usize>().is_ok()) }

fn messages() -> Vec<Value> {
    let line = json!({ "type": "object", "description": "One article", "properties": { "k0": { "type": "string" }, "k1": { "type": "number" } }, "required": ["k0"] });
    let state = json!({ "enum": ["open", 7, true] });
    let whole =
        json!({ "type": "object", "properties": { "k0": { "type": "integer" }, "k1": { "type": "array", "items": line }, "k2": state, "k3": { "type": "boolean" } }, "required": ["k0", "k1"] });
    vec![whole, json!({ "anyOf": [{ "type": "string" }, { "type": "null" }] })]
}

fn text(node: &Value, name: &str) -> String {
    let word = name.to_ascii_lowercase();
    if let Some(kind) = name.strip_prefix("Id_") {
        return format!("{kind}:{kind}");
    }
    let stated = match name {
        "schema" => Version::VERSION,
        "ZoneId" => "zone:example.com",
        "Address" | "target" | "workload" | "ProcessReference" => "app:app/process:web",
        "Duration" => "1h 30m",
        "Days" => "30d",
        "Interval" => "6h",
        "Size" => "50 MB",
        "HttpProbe" => ":9100/metrics?full=1",
        "callback" => "/orders",
        "path" if node.get("description").and_then(Value::as_str).is_some_and(|description| description.starts_with("URL path")) => "/orders",
        "reference" => "ghcr.io/acme/shop@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08",
        "ImageRepository" => "ghcr.io/acme/shop",
        "authority" => "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----",
        "github.Cron" => "0 3 * * 1",
        "github.Repository" => "acme/shop",
        "email" => "ops@example.com",
        "DatabaseUrl" => "postgresql://zirbana@state.internal/deployments",
        "native" => "com.example.shop:/callback",
        "cwd" => "/srv/shop",
        "endpoint" => "https://endpoint.example.com/v1",
        "billingExports" => "shop.billing.gcp_billing_export_v1_0A1B2C",
        "unix" => "/run/incus.socket",
        "key" | "hostKey" | "hostAuthority" if node.get("pattern").is_some_and(|pattern| pattern.as_str().is_some_and(|pattern| pattern.contains("AAAA"))) =>
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILM+rvN+ot98qgEN796jTiQfZfG1KaT0PtFDJ/XFSqti ops@example.com",
        "hostKey" => "ssh-ed25519",
        "certificate" => "ssh-ed25519-cert-v01@openssh.com AAAAIHNz ops",
        "keyExchange" => "curve25519-sha256",
        "cipher" => "aes256-ctr",
        "mac" => "hmac-sha2-256",
        "compression" => "zlib",
        _ => match node.get("format").and_then(Value::as_str) {
            Some("uri") => return format!("https://{word}.example.com/v1"),
            Some("ip" | "ipv4") => "192.0.2.7",
            Some("uuid") => "0198c0de-0000-7000-8000-000000000001",
            _ => node.get("examples").and_then(|examples| examples.as_array()?.last()?.as_str()).unwrap_or(&word),
        },
    };
    stated.to_owned()
}
