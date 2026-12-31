use core::iter;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::path::Path;
use std::process::Output;
use std::{io, thread};

use itertools::Itertools;
use rstest::rstest;
use schemars::JsonSchema;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::decoding::read;
use zirbana::project::{Document, Version};
use zirbana_bindings::operations::{Operations, Sources};
use zirbana_bindings::{Builders, Language};
use zirbana_project_tests::samples::documents;

use crate::languages::{Evaluation, Failure, ROOT, SCRATCH, cargo, dotnet, filename, printed, run};
use crate::programs::{Program, Syntax};

// --- [MODULES] -------------------------------------------------------------------------

mod disks;
mod languages;
mod programs;

// --- [VALUES] --------------------------------------------------------------------------

const DEFINITIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tests/fixtures/definitions/queue-homes");

// --- [FIXTURES] ------------------------------------------------------------------------

fn ordered(value: Value) -> Value {
    match value {
        Value::Array(items) => Value::Array(items.into_iter().map(ordered).sorted_by_key(|item| item.get("id").map(ToString::to_string)).collect()),
        Value::Object(fields) => fields.into_iter().map(|(key, field)| (key, ordered(field))).collect(),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => value,
    }
}

fn refused_lines(text: &str) -> BTreeSet<usize> {
    let numbered = || text.lines().map(str::trim).zip(1_usize..);
    let listed = numbered().skip_while(|(line, _)| !line.contains("refused =")).skip_while(|(line, _)| !line.ends_with(['(', '['])).skip(1).take_while(|(line, _)| !line.starts_with([')', ']']));
    iter::chain(listed, numbered().filter(|(line, _)| line.starts_with("fn refused_"))).map(|(_, number)| number).collect()
}

fn spellings() -> (Value, Value) {
    let rule = |tag: &str| {
        let payload = json!({ "properties": { "in": { "type": "string" } }, "required": ["in"] });
        json!({ "x-builder": { "builder": ["in"] }, "properties": { tag: payload }, "required": [tag] })
    };
    let partition = |variant: &str, every: &str| json!({ "title": variant, "properties": { "every": { "type": every } }, "required": ["every"] });
    let port = json!({ "anyOf": [{ "title": "Name", "type": "string" }, { "title": "Number", "type": "integer" }] });
    let ports = json!({ "anyOf": [port, { "title": "List", "type": "array", "items": port }] });
    let schema = json!({
        "title": "Backend",
        "x-builder": { "builder": ["max-size"] },
        "properties": {
            "2fa": { "type": "boolean" }, "max-size": { "type": "integer" }, "read-only": { "type": "boolean" }, "rest": { "$ref": "#/$defs/Rest" },
            "partitions": { "items": { "$ref": "#/$defs/Partition" } },
            "delivery": { "$ref": "#/$defs/Delivery" }, "ports": ports, "labels": { "type": "object", "additionalProperties": ports },
            "rules": { "items": { "$ref": "#/$defs/Rule" } }, "window": { "$ref": "#/$defs/Window" }, "note": { "type": ["string", "null"] },
            "pair": { "type": "array", "prefixItems": [{ "type": "string" }, { "type": "integer" }], "minItems": 2, "maxItems": 2 }, "span": { "$ref": "#/$defs/Span" }
        },
        "required": ["max-size"],
        "$defs": {
            "Delivery": { "anyOf": [rule("github")] }, "Partition": { "anyOf": [partition("Time", "string"), partition("Count", "integer")] },
            "Rest": { "type": "object", "additionalProperties": false }, "Rule": { "anyOf": [rule("delete"), rule("none")] },
            "Span": { "allOf": [{ "properties": { "start": { "type": "string" } }, "required": ["start"] }, { "properties": { "end": { "type": "string" } } }] },
            "Window": { "properties": { "from": { "enum": ["a", "b"] }, "max-age": { "type": "integer" } }, "required": ["from"] }
        }
    });
    let document = json!({
        "2fa": true, "max-size": 5, "read-only": true, "window": { "from": "a", "max-age": 1 }, "rest": {}, "rules": [{ "delete": { "in": "a" } }, { "none": { "in": "b" } }],
        "partitions": [{ "every": "1d" }, { "every": 7 }], "ports": ["http", 7], "labels": { "a": ["http", 7], "b": "http" }, "delivery": { "github": { "in": "c" } },
        "note": "kept", "pair": ["a", 1], "span": { "start": "a", "end": "b" }
    });
    (schema, document)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DEFINITIONS]

#[rstest]
fn each_builder_writes_its_record_in_each_language(#[values(Syntax::TypeScript, Syntax::Python)] syntax: Syntax) -> Result<(), Failure> {
    let (schema, project) = (Document::schema(), syntax.project()?);
    let (program, folder) = (Program { syntax, schema: schema.as_value() }, project.path());
    let written = documents().into_iter().enumerate().map(|(index, document)| {
        let (stem, text) = (format!("document{index}"), program.render(&document));
        fs_err::write(folder.join(filename(syntax.into(), &stem)), &text)?;
        Ok((stem, text, document))
    });
    let written = written.collect::<io::Result<Vec<_>>>()?;
    let evaluated = |(stem, text, document): &(String, String, Value)| {
        let found = Evaluation::of(syntax.into(), folder, stem).map(|found| found.document).map_err(|error| error.to_string());
        assert_eq!(found.as_ref(), Ok(document), "{text}");
    };
    let width = thread::available_parallelism()?.get();
    thread::scope(|scope| {
        for share in written.chunks(written.len().div_ceil(width)) {
            scope.spawn(move || share.iter().for_each(evaluated));
        }
    });
    syntax.assert_typed(folder, &written.iter().map(|(stem, ..)| stem).collect_vec())
}

#[rstest]
#[case::typescript(Language::TypeScript, [("parts.ts", "export const shared"), ("backend.ts", "const live"), ("backend.ts", "export default backend"), ("parts.ts", "const audited")])]
#[case::python(Language::Python, [("parts.py", "return instance("), ("backend.py", "live = "), ("backend.py", "project = "), ("parts.py", "audited = ")])]
#[case::csharp(
    Language::CSharp,
    [("Parts.cs", "public static Instance Shared"), ("backend.cs", "var live"), ("backend.cs", "return Backend"), ("Parts.cs", "private static readonly GrantedDatabase Audited")]
)]
#[case::rust(Language::Rust, [("parts.rs", "pub fn shared"), ("backend.rs", "let live"), ("backend.rs", "backend("), ("parts.rs", "let audited")])]
fn a_definition_keeps_its_names_in_another_file_order_and_spelling(#[case] language: Language, #[case] starts: [(&str, &str); 4]) -> Result<(), Failure> {
    let folder = Path::new(DEFINITIONS).join("moved");
    let decoded = |document: Value| read::<Document>(ordered(document).to_string().as_bytes());
    let wanted = fs_err::read_to_string(folder.with_file_name("document.json"))?.replace("<version>", Version::VERSION);
    let Evaluation { document, sites } = Evaluation::of(language, &folder, "backend")?;
    assert_eq!(decoded(document)?, decoded(read(wanted.as_bytes())?)?);

    let line = |(file, start): (&str, &str)| {
        let text = fs_err::read_to_string(folder.join(file))?;
        Ok(text.lines().position(|line| line.trim_start().starts_with(start)).map(|index| (file.to_owned(), index + 1)))
    };
    let calls = ["/local/instances/0", "/environments/0", "", "/environments/0/overrides/0/resources/ledger/granted"].map(|place| sites.get(place).cloned());
    assert_eq!(calls.as_slice(), starts.into_iter().map(line).collect::<io::Result<Vec<_>>>()?, "a record stands where its builder was called, inside a function as well");
    Ok(())
}

#[test]
fn what_a_definition_prints_and_writes_is_whole_when_its_evaluation_ends() -> Result<(), Failure> {
    let project = TempDir::new_in(SCRATCH)?;
    let program = "import { writeFile } from 'node:fs';
writeFile('report', Buffer.alloc(2 ** 24), () => {});
process.stderr.write('x'.repeat(2 ** 20));
throw new Error('the last line');";
    fs_err::write(project.path().join("backend.ts"), program)?;
    let printed = Evaluation::of(Language::TypeScript, project.path(), "backend").map(|_| ()).map_err(|error| error.to_string());
    let is_whole = printed.is_err_and(|text| text.contains(&"x".repeat(1 << 20)) && text.contains("the last line"));
    assert_eq!((is_whole, fs_err::metadata(project.path().join("report"))?.len()), (true, 1 << 24));
    Ok(())
}

// --- [REFUSALS]

#[rstest]
fn a_type_checker_refuses_each_misuse_and_nothing_else(#[values(Syntax::TypeScript, Syntax::Python)] syntax: Syntax) -> Result<(), Failure> {
    syntax.assert_typed(&Path::new(DEFINITIONS).join("moved"), &["backend", "misuse"])
}

#[rstest]
#[case::csharp("misuse.cs", |folder: &Path| dotnet(folder, &["build", "misuse.cs"].map(OsStr::new)))]
#[case::rust("misuse.rs", |folder: &Path| cargo(folder, &["check", "--message-format", "short", "--manifest-path", "misuse.rs"].map(OsStr::new)))]
fn a_compiler_refuses_each_misuse_and_nothing_else(#[case] file: &str, #[case] compile: fn(&Path) -> Result<Output, Failure>) -> Result<(), Failure> {
    let folder = Path::new(DEFINITIONS).join("moved");
    let printed = printed(&compile(&folder)?);
    let line =
        |report: &str| report.split_once(": error").and_then(|(place, _)| place.rsplit_once(file)?.1.split(|letter: char| !letter.is_ascii_digit()).find_map(|digits| digits.parse::<usize>().ok()));
    assert_eq!(printed.lines().filter_map(line).collect::<BTreeSet<_>>(), refused_lines(&fs_err::read_to_string(folder.join(file))?), "{printed}");
    Ok(())
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    r"import { app, backend, environment, grant, json, local, node, postgres, queue, route } from 'zirbana';
const [db, both, alone, loop] = [postgres(), postgres(), postgres(), {}];
loop.self = loop;
const several = app('several', node('several'), { processes: { web: { port: 1 }, admin: { port: 2 } } });
const calls = [() => route(several), () => several.resource(db), () => backend('studio', [several]), () => backend('studio', null), () => backend('studio', local(), local()),
    () => app(process.env.UNSET_NAME, node('api')), () => app({}, node('api'))];
for (const call of calls) try { call(); console.error(`accepted ${call}`); } catch {}
const api = app('api', node('api'), {
    resources: { db, one: both, two: both, jobs: queue({ database: alone }), mail: queue({ database: both }) },
    settings: { loop, absent: undefined, map: new Map(), later: Promise.resolve(1), large: 2 ** 53, none: NaN, symbol: Symbol('a'), whole: 10n, half: '\ud800', call: node, set: [new Set()] },
    env: { NOWHERE: alone.url, LOOP: json(loop) },
    seed: postgres(),
});
export default backend('studio', api, app('web', node('web'), { resources: { db } }), environment('live', grant(db, { to: ['shop/production'] })));",
    &[
        (8, "apps[0].settings", "loop.self absent map later large none symbol whole half call set[0]"), (8, "apps[0]", "env.NOWHERE seed"),
        (9, "apps[0].resources", "jobs.queue.database mail.queue.database"), (11, "apps[0].env.LOOP.json.value.object", "self"), (14, "environments[0].grants[0]", "from")
    ]
)]
#[case::python(
    Language::Python,
    r#"from datetime import timedelta
from zirbana import app, backend, environment, grant, json, local, node, postgres, queue, route
db, both, alone, loop = postgres(), postgres(), postgres(), {}
loop["self"] = loop
several = app("several", node("several"), processes={"web": {"port": 1}, "admin": {"port": 2}})
for call in (lambda: route(several), lambda: several.resource(db), lambda: backend("studio", [several]), lambda: backend("studio", None), lambda: backend("studio", local(), local())):
    try:
        print("accepted", call())
    except (TypeError, ValueError):
        pass
api = app(
    "api",
    node("api"),
    resources={"db": db, "one": both, "two": both, "jobs": queue(database=alone), "mail": queue(database=both)},
    settings={"loop": loop, "span": timedelta(1), "set": {"eu"}, "bytes": b"eu", "none": float("nan"), "half": "\ud800", "call": node, "sets": [{1}], "keys": {1: "eu"}},
    env={"NOWHERE": alone.url, "LOOP": json(loop)},
)
project = backend("studio", api, app("web", node("web"), resources={"db": db}), environment("live", grant(db, to=["shop/production"])))"#,
    &[
        (14, "apps[0].resources", "jobs.queue.database mail.queue.database"), (15, "apps[0].settings", "loop.self span set bytes none half call sets[0] keys"),
        (16, "apps[0].env", "NOWHERE LOOP.json.value.object.self"), (18, "environments[0].grants[0]", "from")
    ]
)]
#[case::csharp(
    Language::CSharp,
    r#"#:package Zirbana.Definition@*

using Zirbana.Definition;
using static Zirbana.Definition.Builders;

void Refuse(Func<object> call)
{
    try { Console.Error.WriteLine($"accepted {call()}"); } catch (Exception) { }
}

var (db, both, alone) = (Postgres(), Postgres(), Postgres());
var several = App("several", Node("api"), processes: new() { ["web"] = new() { Port = 1 }, ["admin"] = new() { Port = 2 } });
Refuse(() => Route(several));
Refuse(() => $"{db.Url}");
Refuse(() => several.Resource(db));
Tree data = new();
data["loop"] = data;
var api = App("api", Node("api"),
    resources: new() { ["db"] = db, ["one"] = both, ["two"] = both, ["jobs"] = Queue(database: alone), ["mail"] = Queue(database: both) },
    settings: new() { ["half"] = "\ud800" },
    env: new() { ["NOWHERE"] = alone.Url, ["LOOP"] = Json(data) });
var web = App("web", Node("web"), resources: new() { ["db"] = db });
return Backend("studio", [api, web, Environment("live", [Container("c", image: "i", env: new() { ["URL"] = db.Url })])]).Write(args);"#,
    &[
        (18, "apps[0]", "settings.half env.NOWHERE"), (19, "apps[0].resources", "jobs.queue.database mail.queue.database"), (21, "apps[0].env.LOOP.json.value.object", "loop"),
        (23, "environments[0].containers[0].env", "URL")
    ]
)]
fn everything_no_document_can_say_is_refused_in_one_run_at_the_line_that_says_it(#[case] language: Language, #[case] program: &str, #[case] places: &[(usize, &str, &str)]) -> Result<(), Failure> {
    let project = TempDir::new_in(SCRATCH)?;
    fs_err::write(project.path().join(filename(language, "backend")), program)?;
    let printed = Evaluation::of(language, project.path(), "backend").err().ok_or("accepted all of it")?.to_string();
    let reported = printed.lines().filter_map(|line| {
        let (site, refusal) = line.split_once(": the value at `")?;
        Some((site.rsplit(':').next()?.parse::<usize>().ok()?, refusal.split('`').next()?.to_owned()))
    });
    let wanted = places.iter().flat_map(|&(line, above, below)| below.split(' ').map(move |field| (line, format!("{above}.{field}"))));
    assert_eq!(reported.collect::<BTreeSet<(usize, String)>>(), wanted.collect::<BTreeSet<_>>(), "{printed}");
    assert!(!printed.contains("accepted"), "{printed}");
    Ok(())
}

// --- [SCHEMAS]

#[test]
fn a_schema_whose_builders_would_lose_a_field_is_refused_at_each_place() -> Result<(), Failure> {
    let schema = json!({
        "title": "Backend",
        "properties": { "owner": { "type": "string", "x-builder": { "reference": ["proces"] } }, "region": { "$ref": "#/$defs/Region" } },
        "$defs": {
            "App": { "x-builder": { "builder": ["name"] }, "properties": { "name": { "type": "string" } } },
            "Cache": { "x-builder": { "builder": [] }, "properties": {} },
            "cache": { "x-builder": { "builder": [] }, "properties": {} },
            "Grid": { "x-builder": { "builder": [] }, "properties": { "cells": { "type": "array", "items": { "type": "array", "items": { "type": "integer" } } } } },
            "Group": { "x-builder": { "builder": ["declarations"] }, "properties": { "declarations": { "type": "string" }, "apps": { "items": { "$ref": "#/$defs/App" } } } },
            "Mixed": { "x-builder": { "builder": [] }, "properties": { "on": { "anyOf": [{ "type": "string" }, { "type": "array", "items": { "type": "integer" } }] } } },
            "Named": { "x-builder": { "builder": ["nmae"] }, "properties": { "name": { "type": "string" } } },
            "Server": {
                "x-builder": { "builder": ["max-size", "max_size", "options"] },
                "properties": { "max-size": { "type": "integer" }, "max_size": { "type": "integer" }, "options": { "type": "string" }, "region": { "type": "string" } },
            },
        },
    });
    let faults = Builders::compile(&schema.try_into()?).err().ok_or("built every function")?;
    let places = faults.iter().map(|fault| fault.at.as_str()).sorted().dedup_with_count().collect_vec();
    let wanted = [(1, "Backend.owner"), (1, "Backend.region"), (1, "Grid"), (2, "Group"), (1, "MixedOn"), (1, "Named"), (5, "Server"), (1, "cache")];
    assert_eq!(places, wanted, "{}", faults.iter().join("\n"));
    Ok(())
}

#[rstest]
#[case::typescript(
    Language::TypeScript, "zirbana", "sdks/typescript/zirbana", ".", &["values.ts", "package.json"],
    "import { backend, delete_, github, none } from './definition.ts';
console.log(JSON.stringify(backend(5, { '2fa': true, 'read-only': true, window: { from: 'a', 'max-age': 1 }, rest: {}, rules: [delete_('a'), none('b')],
    partitions: [{ every: '1d' }, { every: 7 }], ports: ['http', 7], labels: { a: ['http', 7], b: 'http' }, delivery: github('c'),
    note: 'kept', pair: ['a', 1], span: { start: 'a', end: 'b' } })));"
)]
#[case::python(
    Language::Python, "zirbana", "sdks/python/zirbana", ".", &["python/zirbana/_values.py", "python/zirbana/_lists.py"],
    "import json; from zirbana import Rest, Window, backend, delete, github, none
stated = backend(5, _2fa=True, read_only=True, window=Window({'from': 'a', 'max-age': 1}), rest=Rest(), rules=[delete('a'), none('b')],
    partitions=[{'every': '1d'}, {'every': 7}], ports=['http', 7], labels={'a': ['http', 7], 'b': 'http'}, delivery=github('c'),
    note='kept', pair=['a', 1], span={'start': 'a', 'end': 'b'})
print(json.dumps(stated, default=lambda held: {held._tag: held._record} if held._tag else held._record))"
)]
#[case::csharp(
    Language::CSharp, "Zirbana.Definition", "sdks/dotnet/Zirbana.Definition", ".", &["Declaration.cs", "Evaluation.cs", "Expression.cs"],
    r#"#:include Builders.g.cs
#:include Declaration.cs
#:include Evaluation.cs
#:include Expression.cs

using Zirbana.Definition;
using static Zirbana.Definition.Builders;

return Backend(5, _2fa: true, readOnly: true, window: new() { From = WindowFrom.A, MaxAge = 1 }, rest: new(), rules: [Delete("a"), None("b")],
    partitions: [Partition.Time("1d"), Partition.Count(7)], ports: ["http", 7], labels: new() { ["a"] = ["http", 7], ["b"] = "http" }, delivery: Github("c"),
    note: "kept", pair: new System.Text.Json.Nodes.JsonArray("a", 1), span: new() { Start = "a", End = "b" }).Write(args);"#
)]
#[case::rust(
    Language::Rust, "zirbana-declarations", "crates/definition/declarations", "declarations", &["declaration.rs", "evaluation.rs"],
    r#"---
[package]
edition = "2024"
[dependencies]
zirbana-declarations.path = "declarations"
---
use zirbana_declarations::{Backend, Partition, Rest, Span, Window, WindowFrom, backend, delete, github, json, none};
fn main() -> Backend {
    let window = Window::new(WindowFrom::A).max_age(1);
    backend(5)._2fa(true).read_only(true).window(window).rest(Rest::new()).rules((delete("a"), none("b")))
        .partitions([Partition::time("1d"), Partition::count(7)]).ports(("http", 7)).labels("a", ("http", 7)).labels("b", "http").delivery(github("c"))
        .note("kept").pair(json!(["a", 1])).span(Span::new("a").end("b"))
}
"#
)]
fn a_field_reaches_the_record_under_any_name(
    #[case] language: Language,
    #[case] name: &str,
    #[case] sdk: &str,
    #[case] within: &str,
    #[case] runtime: &[&str],
    #[case] program: &str,
) -> Result<(), Failure> {
    let ((schema, wanted), project) = (spellings(), TempDir::new_in(SCRATCH)?);
    let package = project.path().join(within);
    let builders = Builders::compile(&schema.try_into()?).map_err(|faults| faults.iter().join("\n"))?;
    let runtime = runtime.iter().map(|file| Ok((file.into(), fs_err::read_to_string(Path::new(ROOT).join(sdk).join(file))?))).collect::<io::Result<Vec<_>>>()?;
    let manifest = "[package]\nname = \"zirbana-declarations\"\nversion = \"1.0.0\"\nedition = \"2024\"\n[lib]\npath = \"lib.rs\"\n[dependencies]\nserde_json = \"1\"\n[workspace]\n";
    for (path, text) in iter::chain(builders.render(language, name, "1.0.0"), runtime).chain([("Cargo.toml".into(), manifest.to_owned())]) {
        let path = package.join(path);
        fs_err::create_dir_all(path.with_file_name(""))?;
        fs_err::write(path, text)?;
    }
    let file = filename(language, "backend");
    fs_err::write(project.path().join(&file), program)?;
    let printed = run(language, project.path(), &[OsStr::new(&file)])?;
    assert_eq!(read::<Value>(printed.lines().last().unwrap_or_default().as_bytes())?, wanted);
    Ok(())
}

// --- [OPERATIONS]

#[derive(JsonSchema)]
#[expect(dead_code, reason = "A case reads the schema alone")]
struct Status {
    #[schemars(extend("format" = "uuid"))]
    change: Option<String>,
}

#[derive(JsonSchema)]
#[expect(dead_code, reason = "A case reads the schema alone")]
struct Disk {
    status: disks::Status,
}

#[derive(JsonSchema)]
#[expect(dead_code, reason = "A case reads the schema alone")]
enum Copying {
    Branch,
    Clone,
}

#[derive(JsonSchema)]
#[expect(dead_code, reason = "A case reads the schema alone")]
struct Region(String);

#[derive(JsonSchema)]
#[expect(dead_code, reason = "A case reads the schema alone")]
struct Zone(String);

#[derive(JsonSchema)]
#[schemars(untagged)]
#[expect(dead_code, reason = "A case reads the schema alone")]
enum Place {
    Region(Region),
    Zone(Zone),
}

#[derive(JsonSchema)]
#[expect(dead_code, reason = "A case reads the schema alone")]
struct Machine {
    status: Status,
    disk: Disk,
    copying: Copying,
    place: Place,
}

#[test]
fn types_of_one_name_are_told_apart_by_the_type_that_holds_them_and_keep_their_format() -> Result<(), Failure> {
    let mut operations = Operations::new::<Machine, Disk>("");
    operations.register::<(), Machine>("inspect");
    let Sources { typescript, csharp, .. } = operations.render()?;
    let names = typescript.lines().filter_map(|line| line.strip_prefix("export interface ")?.split(' ').next()).filter(|name| name.contains("Status")).collect_vec();
    assert_eq!(names, ["DiskStatus", "MachineStatus"], "{typescript}");
    assert!(typescript.contains("readonly place: string;") && !typescript.contains("Zone"), "{typescript}");
    assert!(csharp.contains("public required Guid? Change ") && csharp.contains("record CloneCase()"), "{csharp}");
    Ok(())
}
