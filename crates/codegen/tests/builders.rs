//! The TypeScript builder generator, read through what a writer meets: each module type-checks under the package's own compiler options with what a writer
//! calls, refuses what the shapes refuse, and prints in Node the document each call states; and each refusal of a description names its builder and field, its
//! kind, or its path, through either generator.

use core::assert_matches;
use core::error::Error;
use std::path::PathBuf;
use std::process::Command;

use proptest::prelude::*;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_codegen::typescript::builders::modules;
use zirbana_codegen::{CodegenError, Fault, Unbuilt, python};

/// A generator of the declaring packages, each of which reads one description.
type Generator = fn(&Value) -> Result<Vec<(PathBuf, String)>, CodegenError>;

/// A description whose root builds `backend` from these fields, those it takes by position required, beside these named shapes.
fn rooted(properties: &Value, positional: &Value, shapes: &Value) -> Value {
    json!({
        "title": "Document",
        "description": "One backend.",
        "type": "object",
        "properties": properties,
        "required": positional,
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": positional } },
        "$defs": shapes,
    })
}

/// Type-checks `calls` beside the modules this description makes and a copy of the package's manifest and kernel, under the package's compiler options,
/// then runs it in Node, in a folder Node removes after: the JSON it prints, or the line of `calls` of each refusal of `tsc`.
fn ran(description: &Value, calls: &str) -> Result<Result<Value, Vec<u32>>, Box<dyn Error>> {
    const PACKAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/javascript/zirbana");
    const TSC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../node_modules/.bin/tsc");
    const LOADER: &str = r#"
import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { pathToFileURL } from "node:url";
const [modules, calls, root, tsc] = process.argv.slice(1);
const folder = mkdtempSync(join(tmpdir(), "zirbana-"));
const compilerOptions = { noEmit: true, module: "nodenext", resolveJsonModule: true, rewriteRelativeImportExtensions: true, erasableSyntaxOnly: true, verbatimModuleSyntax: true };
try {
    for (const [name, source] of [...JSON.parse(modules), ["src/calls.ts", calls], ["tsconfig.json", JSON.stringify({ compilerOptions, include: ["src"] })]]) {
        mkdirSync(dirname(join(folder, name)), { recursive: true });
        writeFileSync(join(folder, name), source);
    }
    for (const name of ["package.json", "src/kernel.ts"]) cpSync(join(root, name), join(folder, name));
    let refused;
    try { execFileSync(tsc, ["--project", folder], { encoding: "utf8" }); } catch (error) { refused = error.stdout; }
    if (refused === undefined) await import(pathToFileURL(join(folder, "src/calls.ts")).href);
    else { process.stdout.write(refused); process.exitCode = 2; }
} finally {
    rmSync(folder, { recursive: true, force: true });
}
"#;
    let generated = serde_json::to_string(&modules(description)?)?;
    let output = Command::new("node").args(["--input-type=module", "--eval", LOADER, &generated, calls, PACKAGE, TSC]).output()?;
    let stdout = String::from_utf8(output.stdout)?;
    match output.status.code() {
        Some(0) => Ok(Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&stdout))?)),
        Some(2) => stdout
            .lines()
            .filter(|line| line.contains("): error "))
            .map(|line| line.split_once("src/calls.ts(").and_then(|(_, rest)| rest.split_once(',')?.0.parse().ok()).ok_or_else(|| format!("tsc refuses a generated module: {stdout}")))
            .collect::<Result<Vec<u32>, _>>()
            .map(Err)
            .map_err(Into::into),
        Some(_) | None => Err(format!("Node runs the module: {stdout}{}", String::from_utf8_lossy(&output.stderr)).into()),
    }
}

/// The release the kernel states, which every manifest holds.
const RELEASE: &str = env!("CARGO_PKG_VERSION");

#[test]
fn each_module_holds_its_builders_and_takes_arguments_in_call_order() -> Result<(), Box<dyn Error>> {
    let description = json!({
        "title": "Document",
        "type": "object",
        "properties": {
            "backend": { "type": "string" },
            "machines": { "type": "array", "items": { "$ref": "#/$defs/Server" } },
            "schema": { "type": "string", "x-zirbana": { "fill": "version" } },
        },
        "required": ["backend", "schema"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["backend"] } },
        "$defs": {
            "Id_zone": { "type": "string", "x-zirbana": { "kind": "zone" } },
            "Server": {
                "type": "object",
                "properties": {
                    "labels": { "type": "object", "additionalProperties": { "type": "string" }, "default": {} },
                    "region": { "type": "string" },
                    "release": { "type": "string", "x-zirbana": { "fill": "version" } },
                    "size": { "type": "string" },
                    "zone": { "$ref": "#/$defs/Id_zone" },
                },
                "required": ["region", "release", "size"],
                "x-zirbana": { "builder": { "name": "server", "module": "zirbana/hetzner", "positional": ["size", "region"] } },
            },
            "Zone": {
                "type": "object",
                "properties": { "domain": { "$ref": "#/$defs/Id_zone", "x-zirbana": "identity" } },
                "required": ["domain"],
                "x-zirbana": { "builder": { "name": "zone", "module": "zirbana", "positional": ["domain"] } },
            },
        },
    });
    let paths = modules(&description)?.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    assert_eq!(paths, [PathBuf::from("src/generated/zirbana.ts"), PathBuf::from("src/generated/zirbana/hetzner.ts")], "a file per module, a vendor's one folder below");
    let calls = r#"
import { backend, zone } from "./generated/zirbana.ts";
import { hetzner } from "./generated/zirbana/hetzner.ts";
const servers = [hetzner.server("cx22", "fsn1", { zone: zone("example.com") }), hetzner.server("cx32", "hel1", { labels: { tier: "web" } })];
console.log(JSON.stringify(backend("studio", { machines: servers })));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!({
            "backend": "studio",
            "schema": RELEASE,
            "machines": [
                { "size": "cx22", "region": "fsn1", "release": RELEASE, "zone": "zone:example.com" },
                { "size": "cx32", "region": "hel1", "release": RELEASE, "labels": { "tier": "web" } },
            ],
        })),
        "each argument at its position in call order, each option a key, the kernel's release filled, a default left out, and a zone printed as its identity"
    );
    Ok(())
}

#[test]
fn builder_takes_the_name_of_its_identity_and_a_reference_takes_the_thing_it_refers_to() -> Result<(), Box<dyn Error>> {
    let kind = |word: &str| json!({ "type": "string", "x-zirbana": { "kind": word } });
    let identity = |id: &str| json!({ "$ref": format!("#/$defs/Id_{id}"), "x-zirbana": "identity" });
    let made = |id: &str, positional: &str, properties: Value, required: Value| {
        let builder = json!({ "builder": { "name": id, "module": "zirbana", "positional": [positional] } });
        json!({ "type": "object", "properties": properties, "required": required, "x-zirbana": builder })
    };
    let list = |id: &str, least: u64| json!({ "type": "array", "items": { "$ref": format!("#/$defs/Id_{id}") }, "minItems": least });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Container": made(
                "container",
                "id",
                json!({ "hosts": list("host", 0), "id": identity("container"), "image": { "type": "string" }, "on": { "$ref": "#/$defs/Id_host" } }),
                json!(["hosts", "id", "image", "on"]),
            ),
            "Daemon": made("daemon", "id", json!({
                "after": list("daemon", 0),
                "id": identity("daemon"),
                "command": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                "peers": list("container", 1),
                "spares": list("host", 1),
                "watch": { "anyOf": [{ "$ref": "#/$defs/Id_container" }, { "type": "null" }] },
            }), json!(["command", "id", "peers"])),
            "Host": made("host", "key", json!({ "key": identity("host") }), json!(["key"])),
            "Id_container": kind("container"),
            "Id_daemon": kind("daemon"),
            "Id_host": kind("host"),
        }),
    );
    let calls = r#"
import { container, daemon, host } from "./generated/zirbana.ts";
const box = host("box");
const search = container("search", { hosts: [box], image: "<image>", on: box });
const first = daemon("first", { command: ["first"], peers: [search] });
console.log(JSON.stringify([search, first, daemon("sync", { command: ["sync"], peers: [search], after: [first], spares: [box], watch: search })]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([
            { "id": "container:search", "hosts": ["host:box"], "image": "<image>", "on": "host:box" },
            { "id": "daemon:first", "command": ["first"], "peers": ["container:search"] },
            { "id": "daemon:sync", "command": ["sync"], "peers": ["container:search"], "after": ["daemon:first"], "spares": ["host:box"], "watch": "container:search" },
        ])),
        "an identity printed `<kind>:<name>`, and each thing a field refers to, alone, in a list, or in a list of at least one, printed as its identity field"
    );
    let wrong = r#"
import { container, daemon, host } from "./generated/zirbana.ts";
const search = container("search", { hosts: [], image: "<image>", on: host("box") });
daemon("text", { command: ["text"], peers: ["container:search"] });
daemon("empty", { command: [], peers: [search] });
daemon("kind", { command: ["kind"], peers: [search], watch: host("box") });
"#;
    assert_eq!(ran(&description, wrong)?, Err(vec![4, 5, 6]), "an identity as text, an empty list of at least one, and a thing of another kind, each refused");
    Ok(())
}

#[test]
fn positional_reference_takes_the_thing_and_an_optional_positional_may_be_left_out() -> Result<(), Box<dyn Error>> {
    let zone = json!({ "$ref": "#/$defs/Id_zone" });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Id_zone": { "type": "string", "x-zirbana": { "kind": "zone" } },
            "Route": {
                "type": "object",
                "properties": { "fallback": zone, "label": { "type": "string" }, "release": { "type": "string", "x-zirbana": { "fill": "version" } }, "zone": zone },
                "required": ["release", "zone"],
                "x-zirbana": { "builder": { "name": "route", "module": "zirbana", "positional": ["zone", "fallback", "label"] } },
            },
            "Spread": {
                "type": "object",
                "properties": { "spares": { "type": "array", "items": zone, "minItems": 1 }, "zones": { "type": "array", "items": zone } },
                "required": ["zones"],
                "x-zirbana": { "builder": { "name": "spread", "module": "zirbana", "positional": ["zones", "spares"] } },
            },
            "Zone": {
                "type": "object",
                "properties": { "domain": { "$ref": "#/$defs/Id_zone", "x-zirbana": "identity" } },
                "required": ["domain"],
                "x-zirbana": { "builder": { "name": "zone", "module": "zirbana", "positional": ["domain"] } },
            },
        }),
    );
    let calls = r#"
import { route, spread, zone } from "./generated/zirbana.ts";
const [site, docs] = [zone("example.com"), zone("example.org")];
console.log(JSON.stringify([route(site), route(site, docs, "edge"), spread([]), spread([site], [docs])]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([
            { "zone": "zone:example.com", "release": RELEASE },
            { "zone": "zone:example.com", "fallback": "zone:example.org", "label": "edge", "release": RELEASE },
            { "zones": [] },
            { "zones": ["zone:example.com"], "spares": ["zone:example.org"] },
        ])),
        "a thing taken by position, alone, in a list, or in a list of at least one, printed as its identity, each optional one left out, and the release filled after"
    );
    Ok(())
}

#[test]
fn form_of_a_union_is_tagged_by_its_key_and_a_record_that_is_no_form_never_is() -> Result<(), Box<dyn Error>> {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Base": { "oneOf": [{ "type": "object", "properties": { "node": { "$ref": "#/$defs/Package" } }, "required": ["node"], "x-zirbana": built("node", json!(["folder"])) }] },
            "Binary": {
                "oneOf": [
                    { "const": "present", "type": "string" },
                    { "type": "object", "properties": { "file": { "type": "string" } }, "required": ["file"], "x-zirbana": built("file", json!(["file"])) },
                ],
            },
            "Lifetime": {
                "oneOf": [
                    { "const": "ephemeral", "type": "string", "x-zirbana": built("ephemeral", json!([])) },
                    {
                        "type": "object",
                        "properties": {
                            "expiring": {
                                "type": "object",
                                "properties": { "renew": { "anyOf": [{ "$ref": "#/$defs/Renew" }, { "type": "null" }] }, "time": { "type": "string" } },
                                "required": ["time"],
                            },
                        },
                        "required": ["expiring"],
                        "x-zirbana": built("expiring", json!(["time"])),
                    },
                ],
            },
            "Package": { "type": "object", "properties": { "folder": { "type": "string" } }, "required": ["folder"] },
            "Pair": { "type": "object", "properties": { "pair": { "type": "object", "properties": { "host": { "type": "string" } }, "required": ["host"] } }, "x-zirbana": built("pair", json!([])) },
            "Renew": { "oneOf": [{ "const": "activity", "type": "string", "x-zirbana": built("activity", json!([])) }] },
            "Wrap": { "type": "object", "properties": { "package": { "$ref": "#/$defs/Package" } }, "x-zirbana": built("wrap", json!([])) },
        }),
    );
    let calls = r#"
import { activity, ephemeral, expiring, file, node, pair, wrap } from "./generated/zirbana.ts";
console.log(JSON.stringify([
    node("./apps/docs"), pair({ pair: { host: "db" } }), wrap({ package: { folder: "./sql" } }), file("./bin/sync"),
    ephemeral(), expiring("2d"), expiring("2d", { renew: activity() }),
]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([
            { "node": { "folder": "./apps/docs" } },
            { "pair": { "host": "db" } },
            { "package": { "folder": "./sql" } },
            { "file": "./bin/sync" },
            "ephemeral",
            { "expiring": { "time": "2d" } },
            { "expiring": { "time": "2d", "renew": "activity" } },
        ])),
        "a form whose one key holds a record, named or in place, tagged by it, a record of one record field and a form of one plain field left as they are, \
         and a form with no field its word"
    );
    Ok(())
}

#[test]
fn closed_words_counts_and_records_with_no_builder_are_checked_where_a_writer_states_them() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "keep": { "anyOf": [{ "$ref": "#/$defs/Keep" }, { "type": "null" }] } }),
        &json!([]),
        &json!({
            "Attempts": { "anyOf": [{ "const": "unlimited", "type": "string" }, { "minimum": 1, "type": "integer" }] },
            "Keep": {
                "additionalProperties": false,
                "type": "object",
                "properties": {
                    "attempts": { "anyOf": [{ "$ref": "#/$defs/Attempts" }, { "type": "null" }] },
                    "cpus": { "type": ["integer", "null"] },
                    "pids": { "type": ["null", "integer"] },
                    "signal": { "anyOf": [{ "type": "null" }, { "$ref": "#/$defs/Signal" }] },
                },
            },
            "Signal": { "enum": ["HUP", "TERM"], "type": "string" },
        }),
    );
    let calls = r#"
import { backend } from "./generated/zirbana.ts";
console.log(JSON.stringify([backend({ keep: { attempts: "unlimited", cpus: 2, pids: 64, signal: "TERM" } }), backend({ keep: { attempts: 3 } }), backend()]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([{ "keep": { "attempts": "unlimited", "cpus": 2, "pids": 64, "signal": "TERM" } }, { "keep": { "attempts": 3 } }, {}])),
        "a record with no builder stated in place, each word and count it holds, and `null` leaving each field optional wherever it is listed"
    );
    let wrong = r#"
import { backend } from "./generated/zirbana.ts";
backend({ keep: { signal: "KILL" } });
backend({ keep: { cpus: "2" } });
backend({ keep: { attempts: "always" } });
backend({ keep: { restart: "never" } });
"#;
    assert_eq!(ran(&description, wrong)?, Err(vec![3, 4, 5, 6]), "a word outside its set, text for a count, and a key no field holds, each refused");
    Ok(())
}

#[test]
fn vendor_modules_read_each_other_and_tag_each_value_by_module_and_builder() -> Result<(), Box<dyn Error>> {
    let vendor = |name: &str, module: &str, positional: Value| json!({ "builder": { "name": name, "module": module, "positional": positional } });
    let description = rooted(
        &json!({ "capacity": { "$ref": "#/$defs/Capacity" }, "network": { "$ref": "#/$defs/Network" }, "volume": { "$ref": "#/$defs/Volume" } }),
        &json!([]),
        &json!({
            "Capacity": {
                "oneOf": [{
                    "type": "object",
                    "properties": { "hetzner.server": { "$ref": "#/$defs/HetznerServer" } },
                    "required": ["hetzner.server"],
                    "x-zirbana": vendor("server", "zirbana/hetzner", json!(["size"])),
                }],
            },
            "HetznerServer": { "type": "object", "properties": { "region": { "type": "string" }, "size": { "type": "string" } }, "required": ["size"] },
            "Network": { "oneOf": [{ "const": "tailscale.tailnet", "type": "string", "x-zirbana": vendor("tailnet", "zirbana/tailscale", json!([])) }] },
            "Volume": {
                "type": "object",
                "properties": { "size": { "type": "integer" }, "zone": { "$ref": "#/$defs/Zone" } },
                "required": ["size", "zone"],
                "x-zirbana": vendor("volume", "zirbana/hetzner", json!(["size", "zone"])),
            },
            "Zone": { "type": "object", "properties": { "domain": { "type": "string" } }, "required": ["domain"], "x-zirbana": vendor("zone", "zirbana/cloudflare", json!(["domain"])) },
        }),
    );
    let paths = modules(&description)?.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    assert_eq!(paths, ["zirbana", "zirbana/cloudflare", "zirbana/hetzner", "zirbana/tailscale"].map(|module| PathBuf::from(format!("src/generated/{module}.ts"))), "a module per vendor");
    let calls = r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
import { hetzner } from "./generated/zirbana/hetzner.ts";
import { tailscale } from "./generated/zirbana/tailscale.ts";
console.log(JSON.stringify(backend({ capacity: hetzner.server("cx22", { region: "fsn1" }), network: tailscale.tailnet(), volume: hetzner.volume(10, cloudflare.zone("example.com")) })));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!({ "capacity": { "hetzner.server": { "size": "cx22", "region": "fsn1" } }, "network": "tailscale.tailnet", "volume": { "size": 10, "zone": { "domain": "example.com" } } })),
        "each vendor's builders under its name, a value tagged by module and builder as one key or as that text, and a vendor's type read by another vendor and the root"
    );
    Ok(())
}

#[test]
fn builder_of_a_word_and_a_record_of_one_tag_returns_the_word_where_its_one_argument_is_absent() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "store": { "$ref": "#/$defs/Store" } }),
        &json!([]),
        &json!({
            "Store": {
                "oneOf": [
                    { "const": "cloudflare.r2", "type": "string" },
                    {
                        "type": "object",
                        "properties": { "cloudflare.r2": { "$ref": "#/$defs/R2" } },
                        "required": ["cloudflare.r2"],
                        "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket"] } },
                    },
                    { "const": "cloudflare.d1", "type": "string" },
                ],
            },
            "R2": { "type": "object", "properties": { "bucket": { "type": "string" } }, "required": ["bucket"] },
        }),
    );
    let calls = r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
console.log(JSON.stringify([backend({ store: cloudflare.r2() }), backend({ store: cloudflare.r2("state") }), backend({ store: "cloudflare.d1" })]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([{ "store": "cloudflare.r2" }, { "store": { "cloudflare.r2": { "bucket": "state" } } }, { "store": "cloudflare.d1" }])),
        "one builder `r2` returning its word with no bucket and its tag holding the bucket with one, and `cloudflare.d1`, another word of the union, stated as text"
    );
    Ok(())
}

/// Requests of a backend: a database by its fields, a bucket and a cache by their words, and a queue by its word, by its name, by its retention, or by both,
/// beside an app whose builder makes its identity.
fn requests(shapes: &Value) -> Value {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let mut shapes = shapes.as_object().cloned().unwrap_or_default();
    shapes.extend([
        ("App".to_owned(), json!({ "type": "object", "properties": { "id": { "$ref": "#/$defs/Id_app", "x-zirbana": "identity" } }, "required": ["id"], "x-zirbana": built("app", json!(["id"])) })),
        ("Id_app".to_owned(), json!({ "type": "string", "x-zirbana": { "kind": "app" } })),
        ("Queue".to_owned(), json!({ "type": "object", "properties": { "name": { "type": ["string", "null"] }, "retention": { "type": "string" } } })),
        (
            "Request".to_owned(),
            json!({
                "oneOf": [
                    { "type": "object", "properties": { "postgres": { "type": "object", "properties": {} } }, "required": ["postgres"], "x-zirbana": built("postgres", json!([])) },
                    { "const": "bucket", "type": "string", "x-zirbana": built("bucket", json!([])) },
                    { "const": "cache", "type": "string", "x-zirbana": built("cache", json!([])) },
                    { "type": "object", "properties": { "queue": { "$ref": "#/$defs/Queue" } }, "required": ["queue"], "x-zirbana": built("queue", json!(["name"])) },
                    { "const": "queue", "type": "string" },
                ],
            }),
        ),
    ]);
    rooted(&json!({ "needs": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Request" } } }), &json!([]), &Value::Object(shapes))
}

#[test]
fn builder_of_a_word_and_a_record_of_one_tag_takes_options_after_its_one_argument_or_alone() -> Result<(), Box<dyn Error>> {
    let calls = r#"
import { backend, queue } from "./generated/zirbana.ts";
const uploads = queue("uploads", { retention: "7d" });
console.log(JSON.stringify(backend({ needs: { jobs: queue(), mail: queue({ retention: "1d" }), thumbs: queue("thumbs"), uploads, empty: queue({}) } })));
"#;
    assert_eq!(
        ran(&requests(&json!({})), calls)?,
        Ok(json!({
            "needs": {
                "jobs": "queue",
                "mail": { "queue": { "retention": "1d" } },
                "thumbs": { "queue": { "name": "thumbs" } },
                "uploads": { "queue": { "name": "uploads", "retention": "7d" } },
                "empty": "queue",
            },
        })),
        "decisions [182] and [340]: the word with no argument and no option, the record holding the name, the options, or both"
    );
    let wrong = r#"
import { queue } from "./generated/zirbana.ts";
queue({ name: "uploads" });
queue("uploads", "7d");
queue({ retention: 7 });
"#;
    assert_eq!(ran(&requests(&json!({})), wrong)?, Err(vec![3, 4, 5]), "the argument as an option, an option by position, and an option of another type, each refused");
    Ok(())
}

#[test]
fn builder_passed_uncalled_where_a_field_takes_the_word_it_tags_prints_that_word() -> Result<(), Box<dyn Error>> {
    let description = requests(&json!({
        "Instance": {
            "type": "object",
            "properties": {
                "id": { "$ref": "#/$defs/Id_instance", "x-zirbana": "identity" },
                "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } },
                "spare": { "anyOf": [{ "$ref": "#/$defs/Part" }, { "type": "null" }], "x-zirbana": { "uncalled": "Request" } },
            },
            "required": ["id", "part"],
            "x-zirbana": { "builder": { "name": "instance", "module": "zirbana", "positional": ["part", "id"] } },
        },
        "Rack": {
            "type": "object",
            "properties": { "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } } },
            "required": ["part"],
            "x-zirbana": { "builder": { "name": "rack", "module": "zirbana/hetzner", "positional": ["part"] } },
        },
        "Id_instance": { "type": "string", "x-zirbana": { "kind": "instance" } },
        "Part": { "enum": ["postgres", "bucket", "cache"], "type": "string" },
    }));
    let calls = r#"
import { bucket, cache, instance, postgres } from "./generated/zirbana.ts";
import { hetzner } from "./generated/zirbana/hetzner.ts";
console.log(JSON.stringify([instance(postgres, "main"), instance(cache, "sessions", { spare: postgres }), instance(bucket, "files"), hetzner.rack(cache)]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([
            { "part": "postgres", "id": "instance:main" },
            { "part": "cache", "id": "instance:sessions", "spare": "postgres" },
            { "part": "bucket", "id": "instance:files" },
            { "part": "cache" },
        ])),
        "decision [173]: each request builder passed uncalled, printed as the word its form is tagged by, an optional one left out where absent, and a vendor's \
         builder taking the root's builders"
    );
    let wrong = r#"
import { instance, postgres, queue } from "./generated/zirbana.ts";
instance(queue, "jobs");
instance("postgres", "main");
instance(postgres(), "main");
"#;
    assert_eq!(ran(&description, wrong)?, Err(vec![3, 4, 5]), "a builder of a word the field does not hold, the word as text, and the builder called, each refused");
    Ok(())
}

#[test]
fn list_takes_an_app_and_a_named_request_by_value_and_prints_each_as_its_own_field_prints_it() -> Result<(), Box<dyn Error>> {
    let description = requests(&json!({
        "Instance": {
            "type": "object",
            "properties": {
                "serves": {
                    "type": "array",
                    "items": { "anyOf": [{ "type": "object", "properties": { "queue": { "$ref": "#/$defs/Queue" } }, "required": ["queue"] }, { "$ref": "#/$defs/Id_app" }] },
                    "minItems": 1,
                },
            },
            "x-zirbana": { "builder": { "name": "instance", "module": "zirbana", "positional": [] } },
        },
    }));
    let calls = r#"
import { app, instance, queue } from "./generated/zirbana.ts";
const [resize, uploads] = [app("resize"), queue("uploads", { retention: "7d" })];
console.log(JSON.stringify([instance({ serves: [resize, uploads] }), instance({ serves: [queue("thumbs")] }), instance()]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([{ "serves": ["app:resize", { "queue": { "name": "uploads", "retention": "7d" } }] }, { "serves": [{ "queue": { "name": "thumbs" } }] }, {}])),
        "decision [153]: an app printed as its identity and a named queue as `needs` prints it, each passed by value"
    );
    let wrong = r#"
import { instance, postgres } from "./generated/zirbana.ts";
instance({ serves: [postgres()] });
instance({ serves: ["app:resize"] });
"#;
    assert_eq!(ran(&description, wrong)?, Err(vec![3, 4]), "a request of another form and an app's identity as text, each refused");
    Ok(())
}

#[test]
fn union_built_in_two_vendor_modules_sits_in_the_root_module_and_one_vendor_holds_its_own() -> Result<(), Box<dyn Error>> {
    let form = |word: &str, name: &str, module: &str| json!({ "const": word, "type": "string", "x-zirbana": { "builder": { "name": name, "module": module, "positional": [] } } });
    let description = rooted(
        &json!({ "forms": { "type": "array", "items": { "$ref": "#/$defs/Form" } }, "zone": { "$ref": "#/$defs/Zone" } }),
        &json!([]),
        &json!({
            "Form": { "oneOf": [form("backblaze.b2", "b2", "zirbana/backblaze"), form("cloudflare.r2", "r2", "zirbana/cloudflare")] },
            "Zone": { "oneOf": [form("cloudflare.zone", "zone", "zirbana/cloudflare")] },
        }),
    );
    let calls = r#"
import { backend, type Form } from "./generated/zirbana.ts";
import { backblaze } from "./generated/zirbana/backblaze.ts";
import { cloudflare, type Zone } from "./generated/zirbana/cloudflare.ts";
const forms: ReadonlyArray<Form> = [backblaze.b2(), cloudflare.r2()];
const zone: Zone = cloudflare.zone();
console.log(JSON.stringify(backend({ forms, zone })));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!({ "forms": ["backblaze.b2", "cloudflare.r2"], "zone": "cloudflare.zone" })),
        "row [139]: a union two vendors build exported by the root, and one vendor alone builds exported by that vendor"
    );
    let wrong = "import { type Form } from \"./generated/zirbana/backblaze.ts\";\nconst form: Form = \"backblaze.b2\";\n";
    assert_eq!(ran(&description, wrong)?, Err(vec![1]), "the union two vendors build, read off one vendor's module, refused");
    Ok(())
}

#[test]
fn map_a_builder_prints_as_keys_is_typed_in_a_document_as_a_key_or_the_value_its_writer_passed() -> Result<(), Box<dyn Error>> {
    let calls = r#"
import { app, node, setting, type App } from "./generated/zirbana.ts";
const apiUrl = setting("https://api.example.com");
const portfolio: App = app("portfolio", node("./apps/portfolio", { env: { API_URL: apiUrl } }), { settings: { apiUrl } });
console.log(JSON.stringify([portfolio.source, app("docs", { python: { folder: "./apps/docs", env: { API_URL: "apiUrl" } } }).source]));
"#;
    assert_eq!(
        ran(&keyed_settings(), calls)?,
        Ok(json!([{ "node": { "folder": "./apps/portfolio", "env": { "API_URL": "apiUrl" } } }, { "python": { "folder": "./apps/docs", "env": { "API_URL": "apiUrl" } } }])),
        "row [139]: an app's `env` typed as the key it holds after keying, so a source a writer states whole may hold that key"
    );
    Ok(())
}

#[test]
fn builder_name_in_two_modules_is_two_builders() -> Result<(), Box<dyn Error>> {
    let instance = |module: &str| json!({ "type": "object", "properties": { "plan": { "type": "string" } }, "x-zirbana": { "builder": { "name": "instance", "module": module, "positional": [] } } });
    let description = rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({ "Linode": instance("zirbana/linode"), "Vultr": instance("zirbana/vultr") }));
    let calls = r#"
import { linode } from "./generated/zirbana/linode.ts";
import { vultr } from "./generated/zirbana/vultr.ts";
console.log(JSON.stringify([linode.instance({ plan: "g6" }), vultr.instance({ plan: "vc2" })]));
"#;
    assert_eq!(ran(&description, calls)?, Ok(json!([{ "plan": "g6" }, { "plan": "vc2" }])), "`instance` of Linode and of Vultr, each under its own vendor's name");
    Ok(())
}

#[test]
fn known_names_beside_any_text_keep_their_completion() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({
            "attempts": { "anyOf": [{ "$ref": "#/$defs/Attempts" }, { "type": "string" }] },
            "location": { "anyOf": [{ "$ref": "#/$defs/Location" }, { "type": "string" }] },
            "region": { "anyOf": [{ "enum": ["fsn1", "nbg1"], "type": "string" }, { "type": "string" }] },
            "size": { "anyOf": [{ "const": "cx22", "type": "string" }, { "const": "cx32", "type": "string" }, { "type": "string" }] },
            "structure": { "anyOf": [{ "type": "string" }, { "$ref": "#/$defs/Folder" }] },
        }),
        &json!([]),
        &json!({
            "Attempts": { "anyOf": [{ "const": "unlimited", "type": "string" }, { "type": "integer" }] },
            "Folder": { "type": "object", "properties": { "folder": { "type": "string" } }, "required": ["folder"] },
            "Location": { "enum": ["weur", "wnam"], "type": "string" },
        }),
    );
    let built = modules(&description)?;
    let text = built.first().map_or_default(|(_, text)| text.as_str());
    let typed = ["attempts", "location", "region", "size", "structure"].map(|field| text.lines().find(|line| line.trim_start().starts_with(&format!("readonly {field}?:"))).map(str::trim));
    assert_eq!(
        typed,
        [
            "readonly attempts?: Attempts | string;",
            "readonly location?: Location | (string & {});",
            "readonly region?: \"fsn1\" | \"nbg1\" | (string & {});",
            "readonly size?: \"cx22\" | \"cx32\" | (string & {});",
            "readonly structure?: string | Folder;",
        ]
        .map(Some),
        "text beside words alone, named or in place, as `string & {{}}`, which keeps each word's completion, and text beside a count or a record as `string`"
    );
    let calls = r#"
import { backend } from "./generated/zirbana.ts";
console.log(JSON.stringify(backend({ attempts: 3, location: "hel1", region: "fsn1", size: "cx43", structure: { folder: "./sql" } })));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!({ "attempts": 3, "location": "hel1", "region": "fsn1", "size": "cx43", "structure": { "folder": "./sql" } })),
        "a known word and any text each accepted and printed as written"
    );
    Ok(())
}

#[test]
fn reference_in_a_union_takes_the_thing_and_prints_its_identity_beside_other_values_printed_whole() -> Result<(), Box<dyn Error>> {
    let either = |first: &str, second: &str| json!({ "anyOf": [{ "$ref": format!("#/$defs/{first}") }, { "$ref": format!("#/$defs/{second}") }] });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "App": {
                "type": "object",
                "properties": { "key": { "$ref": "#/$defs/Id_app", "x-zirbana": "identity" } },
                "required": ["key"],
                "x-zirbana": { "builder": { "name": "app", "module": "zirbana", "positional": ["key"] } },
            },
            "Id_app": { "type": "string", "x-zirbana": { "kind": "app" } },
            "Instance": {
                "type": "object",
                "properties": {
                    "maybe": { "type": "array", "items": either("Request", "Id_app") },
                    "queues": { "type": "array", "items": either("Id_app", "Request") },
                    "reserve": { "type": "array", "items": either("Request", "Id_app"), "minItems": 1 },
                    "serves": { "type": "array", "items": either("Id_app", "Request"), "minItems": 1 },
                    "spare": { "anyOf": [{ "$ref": "#/$defs/Id_app" }, { "$ref": "#/$defs/Request" }, { "type": "null" }] },
                    "target": either("Request", "Id_app"),
                },
                "required": ["queues", "serves", "target"],
                "x-zirbana": { "builder": { "name": "instance", "module": "zirbana", "positional": ["serves", "target"] } },
            },
            "Request": { "oneOf": [{ "const": "bucket", "type": "string" }, { "type": "object", "properties": { "queue": { "type": "string" } }, "required": ["queue"] }] },
        }),
    );
    let calls = r#"
import { app, instance } from "./generated/zirbana.ts";
console.log(JSON.stringify([
    instance([app("front"), "bucket", { queue: "send" }], { queue: "jobs" }, {
        maybe: ["bucket", app("maybe")], queues: [{ queue: "mail" }, app("mailer")], reserve: [{ queue: "spill" }, app("reserve")], spare: app("spare"),
    }),
    instance([{ queue: "only" }], app("target"), { queues: [], spare: "bucket" }),
]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([
            {
                "serves": ["app:front", "bucket", { "queue": "send" }],
                "target": { "queue": "jobs" },
                "maybe": ["bucket", "app:maybe"],
                "queues": [{ "queue": "mail" }, "app:mailer"],
                "reserve": [{ "queue": "spill" }, "app:reserve"],
                "spare": "app:spare",
            },
            { "serves": [{ "queue": "only" }], "target": "app:target", "queues": [], "spare": "bucket" },
        ])),
        "each app printed as its identity field, whatever it is named, and each request as given, in every placement, and each option left out absent"
    );
    Ok(())
}

#[test]
fn doc_text_stays_inside_its_comment_on_every_line() -> Result<(), Box<dyn Error>> {
    let description = json!({
        "title": "Document",
        "description": "One backend, unlike `dist/**/*.js`.",
        "type": "object",
        "properties": { "backend": { "description": "Name, unlike `src/**/*.ts`.\n\nOnly supported by forms that read `vendor/**/*.ts`.", "type": "string" } },
        "required": ["backend"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["backend"] } },
    });
    let zirbana = [
        "// Generated by `cargo xtask write` from `zirbana.schema.json`: change the Rust types, never this file.\n",
        "\n",
        "/** One backend, unlike `dist/**\\/*.js`. */\n",
        "export type Document = {\n",
        "    /**\n",
        "     * Name, unlike `src/**\\/*.ts`.\n",
        "     *\n",
        "     * Only supported by forms that read `vendor/**\\/*.ts`.\n",
        "     */\n",
        "    readonly backend: string;\n",
        "};\n",
        "\n",
        "/**\n",
        " * One backend, unlike `dist/**\\/*.js`.\n",
        " *\n",
        " * @param backend Name, unlike `src/**\\/*.ts`.\n",
        " *\n",
        " * Only supported by forms that read `vendor/**\\/*.ts`.\n",
        " */\n",
        "export function backend(backend: string): Document {\n",
        "    return { backend: backend };\n",
        "}\n",
    ]
    .concat();
    assert_eq!(
        modules(&description)?,
        vec![(PathBuf::from("src/generated/zirbana.ts"), zirbana)],
        "`*/` of a doc escaped on every line so it ends no comment of one line or of many, and each line of a field's doc, its blank line and its note of support \
         included, a line of its comment and of the function's"
    );
    let calls = r#"
import { backend } from "./generated/zirbana.ts";
console.log(JSON.stringify(backend("tools")));
"#;
    assert_eq!(ran(&description, calls)?, Ok(json!({ "backend": "tools" })), "the module parses with every comment closed where it should be");
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig { failure_persistence: Some(Box::new(proptest::test_runner::FileFailurePersistence::WithSource("proptest-regressions"))), ..ProptestConfig::default() })]

    /// Each comment ends where the generator ends it: a field's doc of any text, `*/` and line breaks included, closes the field's comment and the builder's alone.
    #[test]
    fn doc_of_any_text_closes_only_the_comments_the_generator_writes(text in "[a-z */\\\\\n\r]{1,40}") {
        let description = rooted(&json!({ "backend": { "description": text, "type": "string" } }), &json!(["backend"]), &json!({}));
        let built = modules(&description).map_err(|error| TestCaseError::fail(error.to_string()))?;
        let source = built.first().map_or_default(|(_, module)| module.as_str());
        prop_assert_eq!(source.matches("*/").count(), 3, "the root's comment, the field's, and the builder's:\n{}", source);
    }
}

#[test]
fn list_of_no_least_count_takes_no_item_and_an_optional_option_may_follow_an_optional_positional() -> Result<(), Box<dyn Error>> {
    let description = json!({
        "title": "Document",
        "type": "object",
        "properties": { "label": { "type": "string" }, "note": { "type": "string" }, "tags": { "type": "array", "items": { "type": "string" }, "minItems": 0 } },
        "required": ["tags"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["tags", "label"] } },
    });
    let calls = r#"
import { backend } from "./generated/zirbana.ts";
console.log(JSON.stringify([backend([]), backend(["web"], "edge"), backend([], undefined, { note: "n" })]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([{ "tags": [] }, { "tags": ["web"], "label": "edge" }, { "tags": [], "note": "n" }])),
        "a list of at least none empty, an optional positional left out or given, and an optional option after it"
    );
    Ok(())
}

#[test]
fn form_whose_one_key_holds_no_record_stays_untagged() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "action": { "$ref": "#/$defs/Action" } }),
        &json!([]),
        &json!({
            "Action": {
                "oneOf": [{
                    "type": "object",
                    "properties": { "stop": { "$ref": "#/$defs/Signal" } },
                    "required": ["stop"],
                    "x-zirbana": { "builder": { "name": "stop", "module": "zirbana", "positional": ["stop"] } },
                }],
            },
            "Signal": { "enum": ["HUP", "TERM"], "type": "string" },
        }),
    );
    let calls = r#"
import { stop } from "./generated/zirbana.ts";
console.log(JSON.stringify(stop("TERM")));
"#;
    assert_eq!(ran(&description, calls)?, Ok(json!({ "stop": "TERM" })), "a form whose one key names a closed set of words takes that word by position");
    Ok(())
}

#[test]
fn union_built_in_two_vendor_modules_two_levels_down_reads_the_kernel_and_each_other() -> Result<(), Box<dyn Error>> {
    let form = |field: &str, name: &str, module: &str| {
        json!({
            "type": "object",
            "properties": { field: { "type": "string" }, "release": { "type": "string", "x-zirbana": { "fill": "version" } } },
            "required": [field, "release"],
            "x-zirbana": { "builder": { "name": name, "module": module, "positional": [field] } },
        })
    };
    let description = rooted(
        &json!({ "machine": { "$ref": "#/$defs/Machine" } }),
        &json!([]),
        &json!({ "Machine": { "oneOf": [form("size", "server", "zirbana/cloud/hetzner"), form("plan", "droplet", "zirbana/cloud/digitalocean")] } }),
    );
    let calls = r#"
import { backend } from "./generated/zirbana.ts";
import { digitalocean } from "./generated/zirbana/cloud/digitalocean.ts";
import { hetzner } from "./generated/zirbana/cloud/hetzner.ts";
console.log(JSON.stringify([backend({ machine: hetzner.server("cx22") }), backend({ machine: digitalocean.droplet("s-1vcpu") })]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([{ "machine": { "size": "cx22", "release": RELEASE } }, { "machine": { "plan": "s-1vcpu", "release": RELEASE } }])),
        "two vendor modules two folders below the root, one exporting the union the other's builder returns, each reading the kernel"
    );
    assert_eq!(modules(&json!({ "title": "Document", "type": "object", "properties": {} }))?, Vec::new(), "a description of no builder makes no module");
    Ok(())
}

#[test]
fn key_of_any_spelling_is_typed_and_printed_as_written() -> Result<(), Box<dyn Error>> {
    let keys = ["", "1st", "$ok", "_ok", "a-b", "hetzner.server", "class", "default"];
    let properties = keys.iter().map(|key| ((*key).to_owned(), json!({ "type": "string" }))).collect::<serde_json::Map<_, _>>();
    let description = rooted(&json!({ "record": { "$ref": "#/$defs/Record" } }), &json!([]), &json!({ "Record": { "type": "object", "properties": properties, "required": keys } }));
    let record = serde_json::to_string(&keys.iter().map(|key| ((*key).to_owned(), json!(key))).collect::<serde_json::Map<_, _>>())?;
    let calls = format!("import {{ backend }} from \"./generated/zirbana.ts\";\nconsole.log(JSON.stringify(backend({{ record: {record} }})));\n");
    assert_eq!(ran(&description, &calls)?, Ok(json!({ "record": record.parse::<Value>()? })), "every key, an identifier or not, a key of its record's type");
    Ok(())
}

/// Apps whose `settings` a source's `env` names by key: a node source by its builder and a python source stated whole.
fn keyed_settings() -> Value {
    let package = json!({ "$ref": "#/$defs/Package" });
    rooted(
        &json!({ "apps": { "type": "array", "items": { "$ref": "#/$defs/App" } } }),
        &json!([]),
        &json!({
            "App": {
                "type": "object",
                "properties": {
                    "id": { "$ref": "#/$defs/Id_app", "x-zirbana": "identity" },
                    "settings": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Setting" } },
                    "source": { "$ref": "#/$defs/Source" },
                },
                "required": ["id", "source"],
                "x-zirbana": { "builder": { "name": "app", "module": "zirbana", "positional": ["id", "source"] } },
            },
            "Id_app": { "type": "string", "x-zirbana": { "kind": "app" } },
            "Package": {
                "type": "object",
                "properties": { "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } }, "folder": { "type": "string" } },
                "required": ["folder"],
            },
            "Setting": {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": { "setting": { "type": "string" } },
                        "required": ["setting"],
                        "x-zirbana": { "builder": { "name": "setting", "module": "zirbana", "positional": ["setting"] } },
                    },
                    { "const": "secret", "type": "string", "x-zirbana": { "builder": { "name": "secret", "module": "zirbana", "positional": [] } } },
                ],
            },
            "Source": {
                "oneOf": [
                    { "type": "object", "properties": { "node": package }, "required": ["node"], "x-zirbana": { "builder": { "name": "node", "module": "zirbana", "positional": ["folder"] } } },
                    { "type": "object", "properties": { "python": package }, "required": ["python"] },
                ],
            },
        }),
    )
}

#[test]
fn builder_prints_the_key_of_the_one_setting_holding_each_value_of_a_map_below_its_record() -> Result<(), Box<dyn Error>> {
    let description = keyed_settings();
    let calls = r#"
import { app, node, setting } from "./generated/zirbana.ts";
const [apiUrl, twice] = [setting("https://api.example.com"), setting("info")];
const shared = node("./apps/portfolio", { env: { API_URL: apiUrl, LEVEL: twice, LOOSE: setting("loose") } });
console.log(JSON.stringify([
    app("portfolio", shared, { settings: { apiUrl, debug: twice, info: twice } }),
    app("mirror", shared, { settings: { url: apiUrl } }),
    app("ingest", { python: { folder: "./apps/ingest", env: { API_URL: apiUrl } } }),
]));
"#;
    let env = |key: &str| json!({ "API_URL": key, "LEVEL": { "setting": "info" }, "LOOSE": { "setting": "loose" } });
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([
            {
                "id": "app:portfolio",
                "settings": { "apiUrl": { "setting": "https://api.example.com" }, "debug": { "setting": "info" }, "info": { "setting": "info" } },
                "source": { "node": { "folder": "./apps/portfolio", "env": env("apiUrl") } },
            },
            { "id": "app:mirror", "settings": { "url": { "setting": "https://api.example.com" } }, "source": { "node": { "folder": "./apps/portfolio", "env": env("url") } } },
            { "id": "app:ingest", "source": { "python": { "folder": "./apps/ingest", "env": { "API_URL": { "setting": "https://api.example.com" } } } } },
        ])),
        "the key of the one setting holding the same object, the value as passed where two keys or none hold it, each app keying its own copy of one source"
    );
    let wrong = "import { node } from \"./generated/zirbana.ts\";\nnode(\"./apps/docs\", { env: { API_URL: \"apiUrl\" } });\n";
    assert_eq!(ran(&description, wrong)?, Err(vec![2]), "a setting's key as text, where its value is wanted, refused");
    Ok(())
}

/// A setting by its builder, which `env` and `mounts` of a package name by key.
fn setting() -> Value {
    let builder = json!({ "builder": { "name": "setting", "module": "zirbana", "positional": ["setting"] } });
    json!({ "oneOf": [{ "type": "object", "properties": { "setting": { "type": "string" } }, "required": ["setting"], "x-zirbana": builder }] })
}

#[test]
fn builder_whose_own_record_holds_the_keyed_field_prints_its_keys_and_a_builder_above_it_prints_none() -> Result<(), Box<dyn Error>> {
    let settings = json!({ "type": "object", "additionalProperties": { "$ref": "#/$defs/Setting" } });
    let description = rooted(
        &json!({ "apps": { "type": "array", "items": { "$ref": "#/$defs/App" } } }),
        &json!([]),
        &json!({
            "App": {
                "type": "object",
                "properties": { "id": { "$ref": "#/$defs/Id_app", "x-zirbana": "identity" }, "settings": settings, "source": { "$ref": "#/$defs/Source" } },
                "required": ["id", "source"],
                "x-zirbana": { "builder": { "name": "app", "module": "zirbana", "positional": ["id", "source"] } },
            },
            "Id_app": { "type": "string", "x-zirbana": { "kind": "app" } },
            "Package": {
                "type": "object",
                "properties": {
                    "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } },
                    "folder": { "type": "string" },
                    "settings": settings,
                },
                "required": ["folder"],
            },
            "Setting": setting(),
            "Source": {
                "oneOf": [{
                    "type": "object",
                    "properties": { "node": { "$ref": "#/$defs/Package" } },
                    "required": ["node"],
                    "x-zirbana": { "builder": { "name": "node", "module": "zirbana", "positional": ["folder"] } },
                }],
            },
        }),
    );
    let calls = r#"
import { app, node, setting } from "./generated/zirbana.ts";
const [shared, other] = [setting("a"), setting("b")];
console.log(JSON.stringify([
    app("one", node("./one", { env: { A: shared }, settings: { mine: shared } }), { settings: { theirs: shared } }).source,
    app("two", node("./two", { env: { B: shared }, settings: { elsewhere: other } }), { settings: { theirs: shared } }).source,
]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([
            { "node": { "folder": "./one", "env": { "A": "mine" }, "settings": { "mine": { "setting": "a" } } } },
            { "node": { "folder": "./two", "env": { "B": { "setting": "a" } }, "settings": { "elsewhere": { "setting": "b" } } } },
        ])),
        "decision [195]: the nearest builder whose record holds `settings` prints the key, and the value as passed where none of its own holds it, whatever the app above holds"
    );
    Ok(())
}

#[test]
fn keyed_maps_under_two_fields_and_by_two_fields_each_print_the_keys_of_their_own() -> Result<(), Box<dyn Error>> {
    let keyed = |by: &str| json!({ "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": by } });
    let settings = json!({ "type": "object", "additionalProperties": { "$ref": "#/$defs/Setting" } });
    let description = rooted(
        &json!({ "apps": { "type": "array", "items": { "$ref": "#/$defs/App" } } }),
        &json!([]),
        &json!({
            "App": {
                "type": "object",
                "properties": {
                    "check": { "type": "object", "properties": { "env": keyed("settings") } },
                    "id": { "$ref": "#/$defs/Id_app", "x-zirbana": "identity" },
                    "secrets": settings,
                    "settings": settings,
                    "source": { "type": "object", "properties": { "env": keyed("settings"), "mounts": keyed("secrets") } },
                },
                "required": ["id", "source"],
                "x-zirbana": { "builder": { "name": "app", "module": "zirbana", "positional": ["id", "source"] } },
            },
            "Id_app": { "type": "string", "x-zirbana": { "kind": "app" } },
            "Setting": setting(),
        }),
    );
    let calls = r#"
import { app, setting } from "./generated/zirbana.ts";
const [level, token] = [setting("info"), setting("t")];
const { source, check } = app("portfolio", { env: { LEVEL: level }, mounts: { TOKEN: token } }, { check: { env: { LEVEL: level } }, settings: { level }, secrets: { token } });
console.log(JSON.stringify({ source, check }));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!({ "source": { "env": { "LEVEL": "level" }, "mounts": { "TOKEN": "token" } }, "check": { "env": { "LEVEL": "level" } } })),
        "row [145]: two fields above maps keyed by one field, and two maps under one field keyed by two fields, each printed with the keys of its own"
    );
    Ok(())
}

#[test]
fn builder_attaches_a_reference_to_each_row_of_a_map_and_a_field_taking_one_prints_it() -> Result<(), Box<dyn Error>> {
    let identity = |id: &str| json!({ "$ref": format!("#/$defs/Id_{id}"), "x-zirbana": "identity" });
    let made =
        |id: &str, properties: Value| json!({ "type": "object", "properties": properties, "required": ["id"], "x-zirbana": { "builder": { "name": id, "module": "zirbana", "positional": ["id"] } } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "App": made("app", json!({
                "id": identity("app"),
                "processes": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Process" }, "x-zirbana": { "attach": "ProcessReference" } },
            })),
            "Container": made("container", json!({ "id": identity("container") })),
            "Id_app": { "type": "string", "x-zirbana": { "kind": "app" } },
            "Id_container": { "type": "string", "x-zirbana": { "kind": "container" } },
            "Place": {
                "type": "object",
                "properties": { "machine": { "type": "string" }, "process": { "$ref": "#/$defs/ProcessReference" } },
                "required": ["machine", "process"],
                "x-zirbana": { "builder": { "name": "place", "module": "zirbana", "positional": ["process", "machine"] } },
            },
            "Process": { "type": "object", "properties": { "entry": { "type": "string" }, "port": { "type": "integer" } } },
            "ProcessReference": { "type": "object", "properties": { "app": { "$ref": "#/$defs/Id_app" }, "process": { "type": "string" } }, "required": ["app", "process"] },
            "Route": {
                "type": "object",
                "properties": { "target": { "anyOf": [{ "$ref": "#/$defs/ProcessReference" }, { "$ref": "#/$defs/Id_container" }] } },
                "required": ["target"],
                "x-zirbana": { "builder": { "name": "route", "module": "zirbana", "positional": ["target"] } },
            },
        }),
    );
    let calls = r#"
import { app, container, place, route } from "./generated/zirbana.ts";
const portfolio = app("portfolio", { processes: { web: { port: 3000 }, work: { entry: "w.js" } } });
const row = { port: 1 };
const [first, second] = [app("first", { processes: { web: row } }), app("second", { processes: { web: row } })];
console.log(JSON.stringify([
    portfolio, place(portfolio.processes.work, "box"), place(first.processes.web, "one"), place(second.processes.web, "two"),
    route(portfolio.processes.web), route(container("search")),
]));
"#;
    let reference = |app: &str, process: &str| json!({ "app": format!("app:{app}"), "process": process });
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([
            { "id": "app:portfolio", "processes": { "web": { "port": 3000 }, "work": { "entry": "w.js" } } },
            { "process": reference("portfolio", "work"), "machine": "box" },
            { "process": reference("first", "web"), "machine": "one" },
            { "process": reference("second", "web"), "machine": "two" },
            { "target": reference("portfolio", "web") },
            { "target": "container:search" },
        ])),
        "the app printed with no reference, each place and route printing the reference of its row, one row passed to two apps carrying each app's, \
         and a container beside it printed as its identity"
    );
    let wrong = r#"
import { app, place } from "./generated/zirbana.ts";
const [portfolio, bare] = [app("portfolio", { processes: { web: { port: 3000 } } }), app("bare")];
place(portfolio.processes.cron, "box");
place({ entry: "x.js" }, "box");
place(bare.processes.web, "box");
"#;
    assert_eq!(ran(&description, wrong)?, Err(vec![4, 5, 6]), "a process its app does not declare, a row no app returned, and a process of an app stating none, each refused");
    Ok(())
}

#[test]
fn builder_of_a_word_of_one_shape_and_a_record_of_another_takes_an_overload_for_each() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "forms": { "type": "array", "items": { "$ref": "#/$defs/Form" } }, "store": { "$ref": "#/$defs/Bucket" } }),
        &json!([]),
        &json!({
            "Bucket": {
                "oneOf": [{
                    "type": "object",
                    "properties": { "cloudflare.r2": { "$ref": "#/$defs/R2" } },
                    "required": ["cloudflare.r2"],
                    "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket"] } },
                }],
            },
            "Form": {
                "oneOf": [
                    { "const": "cloudflare.r2", "type": "string", "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": [] } } },
                    { "const": "backblaze.b2", "type": "string" },
                ],
            },
            "R2": { "type": "object", "properties": { "bucket": { "type": "string" } }, "required": ["bucket"] },
        }),
    );
    let calls = r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
console.log(JSON.stringify(backend({ forms: [cloudflare.r2(), "backblaze.b2"], store: cloudflare.r2("state") })));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!({ "forms": ["cloudflare.r2", "backblaze.b2"], "store": { "cloudflare.r2": { "bucket": "state" } } })),
        "one builder `r2` returning the word of `Form` with no bucket and the record of `Bucket` with one"
    );
    let wrong = r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
backend({ store: cloudflare.r2() });
backend({ forms: [cloudflare.r2("state")] });
"#;
    assert_eq!(ran(&description, wrong)?, Err(vec![4, 5]), "the word where a bucket is wanted and the record where a form is wanted, each refused");
    Ok(())
}

#[test]
fn reference_to_a_thing_whose_builder_tags_it_prints_the_identity_under_its_tag() -> Result<(), Box<dyn Error>> {
    let zone = json!({ "$ref": "#/$defs/Id_zone" });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "CloudflareZone": { "type": "object", "properties": { "id": { "$ref": "#/$defs/Id_zone", "x-zirbana": "identity" } }, "required": ["id"] },
            "Id_zone": { "type": "string", "x-zirbana": { "kind": "zone" } },
            "Route": {
                "type": "object",
                "properties": { "fallback": zone, "mirrors": { "type": "array", "items": zone }, "zone": zone },
                "required": ["zone"],
                "x-zirbana": { "builder": { "name": "route", "module": "zirbana", "positional": ["zone"] } },
            },
            "Zone": {
                "oneOf": [{
                    "type": "object",
                    "properties": { "cloudflare.zone": { "$ref": "#/$defs/CloudflareZone" } },
                    "required": ["cloudflare.zone"],
                    "x-zirbana": { "builder": { "name": "zone", "module": "zirbana/cloudflare", "positional": ["id"] } },
                }],
            },
        }),
    );
    let calls = r#"
import { route } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
const { zone } = cloudflare;
console.log(JSON.stringify([route(zone("example.com"), { mirrors: [zone("example.org")] }), route(zone("example.net"), { fallback: zone("example.io") })]));
"#;
    assert_eq!(
        ran(&description, calls)?,
        Ok(json!([{ "zone": "zone:example.com", "mirrors": ["zone:example.org"] }, { "zone": "zone:example.net", "fallback": "zone:example.io" }])),
        "a zone taken as the value its vendor's builder tags, and its identity read under whichever tag it holds, alone, left out, or in a list"
    );
    let wrong = "import { route } from \"./generated/zirbana.ts\";\nroute(\"zone:example.com\");\n";
    assert_eq!(ran(&description, wrong)?, Err(vec![2]), "a zone's identity as text, refused");
    Ok(())
}

#[rstest]
#[case::no_field(json!({}), json!([]))]
#[case::kernel_value_alone(json!({ "schema": { "type": "string", "x-zirbana": { "fill": "version" } } }), json!([]))]
#[case::two_positionals(json!({ "bucket": { "type": "string" }, "region": { "type": "string" } }), json!(["bucket", "region"]))]
#[case::no_field_by_position(json!({ "bucket": { "type": "string" } }), json!([]))]
#[case::identity_by_position(
    json!({ "bucket": { "$ref": "#/$defs/Id_bucket", "x-zirbana": "identity" } }),
    json!(["bucket"]),
    serde_json::Map::from_iter([("Id_bucket".to_owned(), json!({ "type": "string", "x-zirbana": { "kind": "bucket" } }))])
)]
fn builder_of_a_word_and_a_record_holding_other_than_one_argument_is_refused_by_its_name(
    #[case] properties: Value,
    #[case] positional: Value,
    #[case(default(serde_json::Map::new()))] shapes: serde_json::Map<String, Value>,
    #[values(modules, python::builders::modules)] generate: Generator,
) {
    let mut shapes = shapes;
    shapes.insert(
        "Store".to_owned(),
        json!({
            "oneOf": [
                { "const": "r2", "type": "string" },
                {
                    "properties": { "r2": { "type": "object", "properties": properties } },
                    "required": ["r2"],
                    "type": "object",
                    "x-zirbana": { "builder": { "name": "r2", "module": "zirbana", "positional": positional } },
                },
            ],
        }),
    );
    let description = rooted(&json!({ "store": { "$ref": "#/$defs/Store" } }), &json!([]), &Value::Object(shapes));
    assert_matches!(
        generate(&description),
        Err(CodegenError::Unbuilt { builder, fault: Unbuilt::Word }) if builder == "r2",
        "the builder whose word form leaves no one plain argument to be absent, and that fault"
    );
}

#[rstest]
#[case::one_shape(("zirbana/cloudflare", "r2"), json!({
    "Store": {
        "oneOf": [
            { "const": "cloudflare.r2", "type": "string", "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": [] } } },
            {
                "properties": { "cloudflare.r2": { "type": "object", "properties": { "bucket": { "type": "string" } }, "required": ["bucket"] } },
                "required": ["cloudflare.r2"],
                "type": "object",
                "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket"] } },
            },
        ],
    },
}))]
#[case::word_and_a_record_of_two_arguments(("zirbana/cloudflare", "r2"), json!({
    "Bucket": {
        "oneOf": [{
            "properties": { "cloudflare.r2": { "type": "object", "properties": { "bucket": { "type": "string" }, "region": { "type": "string" } } } },
            "required": ["cloudflare.r2"],
            "type": "object",
            "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket", "region"] } },
        }],
    },
    "Form": { "oneOf": [{ "const": "cloudflare.r2", "type": "string", "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": [] } } }] },
}))]
#[case::two_shapes(("zirbana", "bucket"), json!({
    "Bucket": { "type": "object", "properties": { "name": { "type": "string" } }, "x-zirbana": { "builder": { "name": "bucket", "module": "zirbana", "positional": [] } } },
    "Store": { "type": "object", "properties": { "size": { "type": "string" } }, "x-zirbana": { "builder": { "name": "bucket", "module": "zirbana", "positional": [] } } },
}))]
fn builder_name_repeated_in_one_module_is_refused_naming_module_and_builder(#[case] repeated: (&str, &str), #[case] shapes: Value, #[values(modules, python::builders::modules)] generate: Generator) {
    let description = rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &shapes);
    assert_matches!(
        generate(&description),
        Err(CodegenError::Duplicate { module, builder }) if (module.as_str(), builder.as_str()) == repeated,
        "the module that declares one builder name twice, and that name"
    );
}

#[rstest]
#[case::positional_field_the_shape_lacks(
    rooted(&json!({ "schema": { "description": "Release.", "type": "string", "x-zirbana": { "fill": "version" } } }), &json!(["backend"]), &json!({})),
    ("backend", "backend", Fault::Absent),
)]
#[case::positional_field_the_kernel_fills(
    rooted(&json!({ "schema": { "description": "Release.", "type": "string", "x-zirbana": { "fill": "version" } } }), &json!(["schema"]), &json!({})),
    ("backend", "schema", Fault::Filled),
)]
#[case::identity_the_builder_does_not_take_by_position(
    rooted(&json!({ "id": { "$ref": "#/$defs/Id_backend", "description": "Identity.", "x-zirbana": "identity" } }), &json!([]), &json!({
        "Id_backend": { "description": "Identity.", "type": "string", "x-zirbana": { "kind": "backend" } },
    })),
    ("backend", "id", Fault::Unnamed),
)]
#[case::identity_of_text(
    rooted(&json!({ "backend": { "description": "Name.", "type": "string", "x-zirbana": "identity" } }), &json!(["backend"]), &json!({})),
    ("backend", "backend", Fault::Kindless),
)]
#[case::identity_of_a_named_shape_with_no_kind(
    rooted(&json!({ "id": { "$ref": "#/$defs/Plain", "description": "Identity.", "x-zirbana": "identity" } }), &json!(["id"]), &json!({
        "Plain": { "description": "Plain text.", "type": "string" },
    })),
    ("backend", "id", Fault::Kindless),
)]
#[case::positional_listed_twice(
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend", "backend"]), &json!({})),
    ("backend", "backend", Fault::Duplicate),
)]
#[case::required_positional_after_an_optional_one(
    json!({
        "title": "Document",
        "type": "object",
        "properties": { "label": { "type": "string" }, "zone": { "type": "string" } },
        "required": ["zone"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["label", "zone"] } },
    }),
    ("backend", "zone", Fault::Order),
)]
#[case::required_option_after_an_optional_positional(
    json!({
        "title": "Document",
        "type": "object",
        "properties": { "image": { "type": "string" }, "label": { "type": "string" } },
        "required": ["image"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["label"] } },
    }),
    ("backend", "image", Fault::Order),
)]
#[case::identity_after_an_optional_positional(
    json!({
        "title": "Document",
        "type": "object",
        "properties": { "alias": { "type": "string" }, "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" } },
        "required": ["id"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["alias", "id"] } },
        "$defs": { "Id_backend": { "type": "string", "x-zirbana": { "kind": "backend" } } },
    }),
    ("backend", "id", Fault::Order),
)]
#[case::key_naming_a_field_no_builder_holds(
    rooted(&json!({ "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } } }), &json!([]), &json!({})),
    ("backend", "env", Fault::Unkeyed),
)]
#[case::key_naming_a_field_that_is_no_map(
    rooted(&json!({
        "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } },
        "settings": { "type": "string" },
    }), &json!([]), &json!({})),
    ("backend", "env", Fault::Unkeyed),
)]
#[case::key_below_a_list(
    rooted(&json!({
        "settings": { "type": "object", "additionalProperties": { "type": "string" } },
        "sources": { "type": "array", "items": {
            "type": "object",
            "properties": { "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } } },
        } },
    }), &json!([]), &json!({})),
    ("backend", "env", Fault::Unkeyed),
)]
#[case::attach_by_a_builder_with_no_identity(
    rooted(&json!({ "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } } }), &json!([]), &json!({
        "Held": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
        "Row": { "type": "object", "properties": {} },
    })),
    ("backend", "rows", Fault::Unattached),
)]
#[case::attach_of_a_shape_holding_no_identity_of_its_builder(
    rooted(&json!({
        "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" },
        "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } },
    }), &json!(["id"]), &json!({
        "Held": { "type": "object", "properties": { "backend": { "type": "string" }, "name": { "type": "string" } }, "required": ["backend", "name"] },
        "Id_backend": { "type": "string", "x-zirbana": { "kind": "backend" } },
        "Row": { "type": "object", "properties": {} },
    })),
    ("backend", "rows", Fault::Unattached),
)]
#[case::attach_of_a_shape_the_description_lacks(
    rooted(&json!({
        "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" },
        "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } },
    }), &json!(["id"]), &json!({
        "Id_backend": { "type": "string", "x-zirbana": { "kind": "backend" } },
        "Row": { "type": "object", "properties": {} },
    })),
    ("backend", "rows", Fault::Unattached),
)]
#[case::attach_below_the_record_of_its_builder(
    rooted(&json!({
        "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" },
        "nested": { "type": "object", "properties": {
            "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } },
        } },
    }), &json!(["id"]), &json!({
        "Held": { "type": "object", "properties": { "backend": { "$ref": "#/$defs/Id_backend" }, "name": { "type": "string" } }, "required": ["backend", "name"] },
        "Id_backend": { "type": "string", "x-zirbana": { "kind": "backend" } },
        "Row": { "type": "object", "properties": {} },
    })),
    ("backend", "rows", Fault::Unattached),
)]
#[case::positional_field_a_tagged_form_lacks(
    rooted(&json!({ "store": { "$ref": "#/$defs/Store" } }), &json!([]), &json!({
        "Store": {
            "oneOf": [{
                "type": "object",
                "properties": { "r2": { "type": "object", "properties": { "bucket": { "type": "string" } } } },
                "required": ["r2"],
                "x-zirbana": { "builder": { "name": "r2", "module": "zirbana", "positional": ["missing"] } },
            }],
        },
    })),
    ("r2", "missing", Fault::Absent),
)]
#[case::uncalled_word_no_builder_makes(
    rooted(&json!({ "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } } }), &json!([]), &json!({
        "Part": { "enum": ["cache", "valkey"], "type": "string" },
        "Request": { "oneOf": [{ "const": "cache", "type": "string", "x-zirbana": { "builder": { "name": "cache", "module": "zirbana", "positional": [] } } }] },
    })),
    ("backend", "part", Fault::Uncalled),
)]
#[case::uncalled_of_text(
    rooted(&json!({ "part": { "type": "string", "x-zirbana": { "uncalled": "Request" } } }), &json!([]), &json!({
        "Request": { "oneOf": [{ "const": "cache", "type": "string", "x-zirbana": { "builder": { "name": "cache", "module": "zirbana", "positional": [] } } }] },
    })),
    ("backend", "part", Fault::Uncalled),
)]
#[case::uncalled_of_a_shape_no_builder_makes(
    rooted(&json!({ "part": { "enum": ["cache"], "type": "string", "x-zirbana": { "uncalled": "Request" } } }), &json!([]), &json!({})),
    ("backend", "part", Fault::Uncalled),
)]
fn misplaced_field_is_refused_naming_builder_and_field(#[case] description: Value, #[case] refusal: (&str, &str, Fault), #[values(modules, python::builders::modules)] generate: Generator) {
    assert_matches!(
        generate(&description),
        Err(CodegenError::Field { builder, field, fault }) if (builder.as_str(), field.as_str(), fault) == refusal,
        "the builder, the field, and what is wrong with it"
    );
}

#[rstest]
#[case::union(json!({
    "oneOf": [{ "const": "never", "type": "string" }, { "const": "always", "type": "string" }],
    "x-zirbana": { "builder": { "name": "restart", "module": "zirbana", "positional": [] } },
}))]
#[case::text(json!({ "type": "string", "x-zirbana": { "builder": { "name": "restart", "module": "zirbana", "positional": [] } } }))]
#[case::count(json!({ "type": "integer", "x-zirbana": { "builder": { "name": "restart", "module": "zirbana", "positional": [] } } }))]
#[case::null(json!({ "type": "null", "x-zirbana": { "builder": { "name": "restart", "module": "zirbana", "positional": [] } } }))]
#[case::list(json!({ "type": "array", "items": { "type": "string" }, "x-zirbana": { "builder": { "name": "restart", "module": "zirbana", "positional": [] } } }))]
#[case::map(json!({ "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "builder": { "name": "restart", "module": "zirbana", "positional": [] } } }))]
#[case::named(json!({ "$ref": "#/$defs/Document", "x-zirbana": { "builder": { "name": "restart", "module": "zirbana", "positional": [] } } }))]
fn builder_of_a_shape_that_is_neither_a_record_nor_a_word_is_refused_by_its_name(#[case] restart: Value, #[values(modules, python::builders::modules)] generate: Generator) {
    let description = rooted(&json!({ "backend": { "description": "Name.", "type": "string" } }), &json!(["backend"]), &json!({ "Restart": restart }));
    assert_matches!(
        generate(&description),
        Err(CodegenError::Unbuilt { builder, fault: Unbuilt::Shape }) if builder == "restart",
        "the builder of a shape that makes no record and no word, and that fault"
    );
}

#[rstest]
fn kind_no_builder_makes_is_refused_by_its_kind(#[values(modules, python::builders::modules)] generate: Generator) {
    let description = rooted(
        &json!({ "on": { "$ref": "#/$defs/Id_machine", "description": "Machine it lands on." } }),
        &json!([]),
        &json!({
            "Id_machine": { "description": "Identity.", "type": "string", "x-zirbana": { "kind": "machine" } },
        }),
    );
    assert_matches!(generate(&description), Err(CodegenError::Kind { kind }) if kind == "machine", "the kind the description declares, which no builder makes");
}

#[rstest]
#[case::key_of_a_builder(
    json!({
        "title": "Document",
        "description": "One backend.",
        "type": "object",
        "properties": {},
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": [], "namespace": "zirbana" } },
    }),
    "x-zirbana.builder.namespace",
)]
#[case::role_no_generator_reads(rooted(&json!({ "schema": { "description": "Release.", "type": "string", "x-zirbana": "default" } }), &json!([]), &json!({})), "properties.schema.x-zirbana")]
#[case::field_of_no_type(rooted(&json!({ "backend": { "description": "Name." } }), &json!(["backend"]), &json!({})), "properties.backend")]
#[case::named_shape_of_no_type(rooted(&json!({}), &json!([]), &json!({ "Server": { "description": "One server.", "properties": {} } })), "$defs.Server")]
#[case::type_no_generator_reads(rooted(&json!({ "backend": { "description": "Name.", "type": "boolean" } }), &json!(["backend"]), &json!({})), "properties.backend.type")]
#[case::two_types_neither_null(rooted(&json!({ "both": { "description": "Two types.", "type": ["string", "integer"] } }), &json!([]), &json!({})), "properties.both")]
#[case::reference_outside_the_description(
    rooted(&json!({ "server": { "$ref": "#/definitions/Server", "description": "One server." } }), &json!([]), &json!({ "Server": { "type": "object", "properties": {} } })),
    "properties.server",
)]
#[case::list_of_no_item(rooted(&json!({ "list": { "description": "Items.", "type": "array" } }), &json!([]), &json!({})), "properties.list")]
#[case::list_of_at_least_two(rooted(&json!({ "pair": { "description": "Two names.", "type": "array", "items": { "type": "string" }, "minItems": 2 } }), &json!([]), &json!({})), "properties.pair")]
#[case::object_of_no_field_and_no_value(rooted(&json!({ "bare": { "description": "Anything.", "type": "object" } }), &json!([]), &json!({})), "properties.bare")]
#[case::open_record(
    rooted(&json!({ "open": { "description": "Any key.", "type": "object", "properties": { "name": { "type": "string" } }, "additionalProperties": true } }), &json!([]), &json!({})),
    "properties.open",
)]
#[case::closed_object_of_no_field(rooted(&json!({ "closed": { "type": "object", "additionalProperties": false } }), &json!([]), &json!({})), "properties.closed")]
#[case::union_of_null_alone(rooted(&json!({ "empty": { "anyOf": [{ "type": "null" }] } }), &json!([]), &json!({})), "properties.empty")]
#[case::record_with_values_beside_its_fields(
    rooted(&json!({ "mixed": { "description": "Both.", "type": "object", "properties": { "name": { "type": "string" } }, "additionalProperties": { "type": "string" } } }), &json!([]), &json!({})),
    "properties.mixed",
)]
fn shape_no_generator_reads_is_refused_at_its_path(#[case] description: Value, #[case] path: &str, #[values(modules, python::builders::modules)] generate: Generator) {
    assert_matches!(generate(&description), Err(CodegenError::Shape { source }) if source.path().to_string() == path, "the path of the key or shape no generator reads");
}
