//! The builder generators of every language, read through what a writer meets: one description per capability and one row per language holding the calls a
//! writer writes there. Each module passes its language's checker beside those calls, refuses what the shapes refuse, and prints the one document the
//! description states, in Node for TypeScript and through the kernel's `stated` for Python. Each refusal of a description names its builder and field, its kind,
//! or its path, through every generator, and a test of one language states what that language alone shows a writer.

use core::error::Error;
use core::num::ParseIntError;
use core::{assert_matches, iter};
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

use proptest::prelude::*;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_codegen::{CodegenError, Fault, Unbuilt, python, typescript};

/// A language's generator, with what checks a writer's calls against its modules and runs them: a program, run in the folder of its declaring package, and its
/// arguments, the last a loader taking the calls, then the path and the text of each module, and the text its checker prints before the line of each refusal
/// of the calls.
#[derive(Clone, Copy)]
struct Runner {
    generate: fn(&Value) -> Result<Vec<(PathBuf, String)>, CodegenError>,
    program: &'static str,
    arguments: &'static [&'static str],
    package: &'static str,
    marker: &'static str,
}

/// TypeScript: `tsc` under the package's own compiler options over the modules, the package's manifest and kernel, and the calls, then Node, which prints the
/// `document` the calls export.
const TYPESCRIPT: Runner = Runner {
    generate: typescript::builders::modules,
    program: "node",
    arguments: &[
        "--input-type=module",
        "--eval",
        r#"
import { execFileSync } from "node:child_process";
import { cpSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { pathToFileURL } from "node:url";
const [calls, ...files] = process.argv.slice(1);
const folder = mkdtempSync(join(tmpdir(), "zirbana-"));
const compilerOptions = { noEmit: true, module: "nodenext", resolveJsonModule: true, rewriteRelativeImportExtensions: true, erasableSyntaxOnly: true, verbatimModuleSyntax: true };
try {
    const written = files.flatMap((name, index) => (index % 2 ? [] : [[name, files[index + 1]]]));
    for (const [name, source] of [...written, ["src/calls.ts", calls], ["tsconfig.json", JSON.stringify({ compilerOptions, include: ["src"] })]]) {
        mkdirSync(dirname(join(folder, name)), { recursive: true });
        writeFileSync(join(folder, name), source);
    }
    for (const name of ["package.json", "src/kernel.ts"]) cpSync(name, join(folder, name));
    let refused;
    try { execFileSync("../../../node_modules/.bin/tsc", ["--project", folder], { encoding: "utf8" }); } catch (error) { refused = error.stdout; }
    if (refused === undefined) process.stdout.write(JSON.stringify((await import(pathToFileURL(join(folder, "src/calls.ts")).href)).document));
    else { process.stdout.write(refused); process.exitCode = 2; }
} finally {
    rmSync(folder, { recursive: true, force: true });
}
"#,
    ],
    package: concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/javascript/zirbana"),
    marker: "src/calls.ts(",
};

/// Python: `ty` over the private `_generated` package, a copy of the kernel, and the calls, which read the package as `g`, in the package's environment, then
/// Python, which prints the `document` the calls bind as the kernel's `stated` holds it.
const PYTHON: Runner = Runner {
    generate: python::builders::modules,
    program: "uv",
    arguments: &[
        "run",
        "python",
        "-I",
        "-c",
        r#"
import json, pathlib, shutil, subprocess, sys, tempfile
with tempfile.TemporaryDirectory() as root:
    check = "import zirbana._generated as g" + sys.argv[1]
    settings = '[environment]\nroot = ["python"]\npython-version = "3.15"\n'
    for name, source in [*zip(sys.argv[2::2], sys.argv[3::2]), ("python/zirbana/__init__.py", ""), ("check.py", check), ("ty.toml", settings)]:
        path = pathlib.Path(root, name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source)
    shutil.copy("python/zirbana/_kernel.py", pathlib.Path(root, "python/zirbana/_kernel.py"))
    command = (sys.executable, "-m", "ty", "check", "--error-on-warning", "--output-format", "concise", "python", "check.py")
    checked = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
    if checked.returncode:
        print(checked.stdout, end="")
        sys.exit(2)
    sys.path.insert(0, str(pathlib.Path(root, "python")))
    from zirbana._kernel import stated
    namespace = {}
    exec(compile(check, "check.py", "exec"), namespace)
    print(json.dumps(stated(namespace["document"])), end="")
"#,
    ],
    package: concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/python/zirbana"),
    marker: "check.py:",
};

/// What keeps a writer's calls from printing a document or a refusal of theirs: the generator's refusal, the loader failing to start, the document it prints,
/// a line number of a refusal, or what the loader printed where a checker refuses a generated module or the calls fail as they run.
#[derive(Debug, thiserror::Error)]
enum Unran {
    #[error(transparent)]
    Generated(#[from] CodegenError),
    #[error(transparent)]
    Started(#[from] io::Error),
    #[error(transparent)]
    Printed(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Line(#[from] ParseIntError),
    #[error("the loader prints: {}{}", String::from_utf8_lossy(&.0.stdout), String::from_utf8_lossy(&.0.stderr))]
    Failed(Output),
}

/// Writes the modules `runner` generates of `description` beside a copy of its package's kernel, checks `calls` with them, and runs them, in a folder the loader
/// removes after: the `document` the calls bind, printed as a definition prints it, or the line of `calls` of each refusal of the checker.
fn ran(runner: Runner, description: &Value, calls: &str) -> Result<Result<Value, Vec<u32>>, Unran> {
    let modules = (runner.generate)(description)?;
    let files = modules.iter().flat_map(|(path, source)| [path.as_os_str(), OsStr::new(source)]);
    let output = Command::new(runner.program).current_dir(runner.package).args(runner.arguments).arg(calls).args(files).output()?;
    let printed = String::from_utf8_lossy(&output.stdout);
    match output.status.code() {
        Some(0) => Ok(Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&output.stdout))?)),
        Some(2) => printed
            .lines()
            .filter(|line| line.contains(": error"))
            .map(|line| match line.split_once(runner.marker) {
                Some((_, at)) => at.split_once(|character: char| !character.is_ascii_digit()).map_or(at, |(digits, _)| digits).parse().map_err(Unran::from),
                None => Err(Unran::Failed(output.clone())),
            })
            .collect::<Result<BTreeSet<u32>, _>>()
            .map(|lines| Err(lines.into_iter().collect())),
        Some(_) | None => Err(Unran::Failed(output)),
    }
}

/// The release the kernel states, which every manifest holds.
const RELEASE: &str = env!("CARGO_PKG_VERSION");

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

#[rstest]
#[case::typescript(TYPESCRIPT, ["src/generated/zirbana.ts", "src/generated/zirbana/hetzner.ts"], r#"
import { backend, zone } from "./generated/zirbana.ts";
import { hetzner } from "./generated/zirbana/hetzner.ts";
const servers = [hetzner.server("cx22", "fsn1", { zone: zone("example.com") }), hetzner.server("cx32", "hel1", { labels: { tier: "web" }, version: "2" })];
export const document = backend("studio", { machines: servers });
"#, r#"
import { backend } from "./generated/zirbana.ts";
import { hetzner } from "./generated/zirbana/hetzner.ts";
hetzner.server("cx22", { region: "fsn1" });
backend({ backend: "studio" });
"#, &[4, 5])]
#[case::python(PYTHON, ["python/zirbana/_generated/__init__.py", "python/zirbana/_generated/hetzner.py"], r#"
assert "hetzner" in g.__all__, g.__all__
servers = [g.hetzner.server("cx22", "fsn1", zone=g.zone("example.com")), g.hetzner.server("cx32", "hel1", labels={"tier": "web"}, version="2")]
document = g.backend("studio", machines=servers)
"#, r#"
g.hetzner.server("cx22", region="fsn1")
g.backend(backend="studio")
"#, &[2, 3])]
fn each_module_holds_its_builders_and_takes_arguments_in_call_order(
    #[case] runner: Runner,
    #[case] paths: [&str; 2],
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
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
                    "version": { "type": "string" },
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
    let built = (runner.generate)(&description)?.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    assert_eq!(built, paths.map(PathBuf::from), "a file per module, a vendor's one below the root's");
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!({
            "backend": "studio",
            "schema": RELEASE,
            "machines": [
                { "size": "cx22", "region": "fsn1", "release": RELEASE, "zone": "zone:example.com" },
                { "size": "cx32", "region": "hel1", "release": RELEASE, "labels": { "tier": "web" }, "version": "2" },
            ],
        })),
        "each argument at its position in call order, each option a key, the kernel's release filled, which a field named `version` hides not, a default left out, \
         and a zone printed as its identity"
    );
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "a field taken by position passed as an option, each refused");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { container, daemon, host } from "./generated/zirbana.ts";
const box = host("box");
const search = container("search", { hosts: [box], image: "<image>", on: box });
const first = daemon("first", { command: ["first"], peers: [search] });
export const document = [search, first, daemon("sync", { command: ["sync"], peers: [search], after: [first], spares: [box], watch: search })];
"#, r#"
import { container, daemon, host, type Container } from "./generated/zirbana.ts";
const search = container("search", { hosts: [], image: "<image>", on: host("box") });
daemon("text", { command: ["text"], peers: ["container:search"] });
daemon("empty", { command: [], peers: [search] });
daemon("kind", { command: ["kind"], peers: [search], watch: host("box") });
const named: Container = { id: "search", hosts: [], image: "<image>", on: "host:box" };
"#, &[4, 5, 6, 7])]
#[case::python(PYTHON, r#"
box = g.host("box")
search = g.container("search", hosts=[box], image="<image>", on=box)
first = g.daemon("first", command=["first"], peers=[search])
identity: g.ContainerId = search["id"]
document = [search, first, g.daemon("sync", command=("sync",), peers=[search], after=[first], spares=[box], watch=search)]
"#, r#"
search = g.container("search", hosts=[], image="<image>", on=g.host("box"))
g.daemon("text", command=["text"], peers=["container:search"])
g.daemon("kind", command=["kind"], peers=[search], watch=g.host("box"))
identity: g.ContainerId = "container:search"
"#, &[3, 4, 5])]
fn builder_takes_the_name_of_its_identity_and_a_reference_takes_the_thing_it_refers_to(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([
            { "id": "container:search", "hosts": ["host:box"], "image": "<image>", "on": "host:box" },
            { "id": "daemon:first", "command": ["first"], "peers": ["container:search"] },
            { "id": "daemon:sync", "command": ["sync"], "peers": ["container:search"], "after": ["daemon:first"], "spares": ["host:box"], "watch": "container:search" },
        ])),
        "an identity printed `<kind>:<name>`, and each thing a field refers to, alone, in a list, or in a list of at least one, printed as its identity field"
    );
    assert_eq!(
        ran(runner, &description, wrong)?,
        Err(refused.to_vec()),
        "an identity as text where its thing is wanted, a thing of another kind, and text where a document holds an identity of its kind, each refused, and in \
         TypeScript an empty list of at least one"
    );
    Ok(())
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { route, spread, zone } from "./generated/zirbana.ts";
const [site, docs] = [zone("example.com"), zone("example.org")];
export const document = [route(site), route(site, docs, "edge"), spread([]), spread([site], [docs])];
"#
)]
#[case::python(
    PYTHON,
    r#"
site, docs = g.zone("example.com"), g.zone("example.org")
document = [g.route(site), g.route(site, docs, "edge"), g.spread([]), g.spread([site], [docs])]
"#
)]
fn positional_reference_takes_the_thing_and_an_optional_positional_may_be_left_out(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(
        ran(runner, &description, calls)?,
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

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { activity, ephemeral, expiring, file, node, pair, wrap, type Lifetime } from "./generated/zirbana.ts";
const time: string = expiring("2d").expiring.time;
const stable: Lifetime = "stable";
export const document = [
    node("./apps/docs"), pair({ pair: { host: "db" } }), wrap({ package: { folder: "./sql" } }), file("./bin/sync"),
    ephemeral(), expiring(time), expiring("2d", { renew: activity() }), stable,
];
"#, r#"
import { expiring, type Lifetime } from "./generated/zirbana.ts";
expiring("2d", { renew: "traffic" });
const lifetime: Lifetime = "forever";
"#, &[3, 4])]
#[case::python(PYTHON, r#"
fields: g.LifetimeExpiringFields = {"time": "2d"}
form: g.LifetimeExpiring = g.expiring(fields["time"])
binary: g.BinaryFile = g.file("./bin/sync")
stable: g.Lifetime = "stable"
document = [
    g.node("./apps/docs"), g.pair(pair={"host": "db"}), g.wrap(package={"folder": "./sql"}), binary,
    g.ephemeral(), form, g.expiring("2d", renew=g.activity()), stable,
]
"#, r#"
g.expiring("2d", renew="traffic")
lifetime: g.Lifetime = "forever"
"#, &[2, 3])]
fn form_of_a_union_is_tagged_by_its_key_and_a_record_that_is_no_form_never_is(#[case] runner: Runner, #[case] calls: &str, #[case] wrong: &str, #[case] refused: &[u32]) -> Result<(), Box<dyn Error>> {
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
                    { "const": "stable", "type": "string" },
                ],
            },
            "Package": { "type": "object", "properties": { "folder": { "type": "string" } }, "required": ["folder"] },
            "Pair": { "type": "object", "properties": { "pair": { "type": "object", "properties": { "host": { "type": "string" } }, "required": ["host"] } }, "x-zirbana": built("pair", json!([])) },
            "Renew": { "oneOf": [{ "const": "activity", "type": "string", "x-zirbana": built("activity", json!([])) }] },
            "Wrap": { "type": "object", "properties": { "package": { "$ref": "#/$defs/Package" } }, "x-zirbana": built("wrap", json!([])) },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([
            { "node": { "folder": "./apps/docs" } },
            { "pair": { "host": "db" } },
            { "package": { "folder": "./sql" } },
            { "file": "./bin/sync" },
            "ephemeral",
            { "expiring": { "time": "2d" } },
            { "expiring": { "time": "2d", "renew": "activity" } },
            "stable",
        ])),
        "a form whose one key holds a record, named or in place, tagged by it and typed as that form, a record of one record field and a form of one plain field \
         left as they are, a form with no field its word, and a word no builder makes stated as text"
    );
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "a word outside its set, each refused");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend, type Nothing } from "./generated/zirbana.ts";
const nothing: Nothing = null;
export const document = [backend({ keep: { attempts: "unlimited", cpus: 2, pids: 64, signal: "TERM" } }), backend({ keep: { attempts: 3 } }), backend()];
"#, r#"
import { backend } from "./generated/zirbana.ts";
backend({ keep: { signal: "KILL" } });
backend({ keep: { cpus: "2" } });
backend({ keep: { attempts: "always" } });
backend({ keep: { restart: "never" } });
"#, &[3, 4, 5, 6])]
#[case::python(PYTHON, r#"
nothing: g.Nothing = None
document = [g.backend(keep={"attempts": "unlimited", "cpus": 2, "pids": 64, "signal": "TERM"}), g.backend(keep={"attempts": 3}), g.backend()]
"#, r#"
g.backend(keep={"signal": "KILL"})
g.backend(keep={"cpus": "2"})
g.backend(keep={"attempts": "always"})
g.backend(keep={"restart": "never"})
"#, &[2, 3, 4, 5])]
fn closed_words_counts_and_records_with_no_builder_are_checked_where_a_writer_states_them(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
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
            "Nothing": { "type": "null" },
            "Signal": { "enum": ["HUP", "TERM"], "type": "string" },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([{ "keep": { "attempts": "unlimited", "cpus": 2, "pids": 64, "signal": "TERM" } }, { "keep": { "attempts": 3 } }, {}])),
        "a record with no builder stated in place, each word and count it holds, `null` leaving each field optional wherever it is listed, and `null` its own shape"
    );
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "a word outside its set, text for a count, and a key no field holds, each refused");
    Ok(())
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
import { hetzner } from "./generated/zirbana/hetzner.ts";
import { tailscale } from "./generated/zirbana/tailscale.ts";
export const document = backend({ capacity: hetzner.server("cx22", { region: "fsn1" }), network: tailscale.tailnet(), volume: hetzner.volume(10, cloudflare.zone("example.com")) });
"#
)]
#[case::python(
    PYTHON,
    r#"
assert {"cloudflare", "hetzner", "tailscale"} <= set(g.__all__), g.__all__
document = g.backend(capacity=g.hetzner.server("cx22", region="fsn1"), network=g.tailscale.tailnet(), volume=g.hetzner.volume(10, g.cloudflare.zone("example.com")))
"#
)]
fn vendor_modules_read_each_other_and_tag_each_value_by_module_and_builder(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!({ "capacity": { "hetzner.server": { "size": "cx22", "region": "fsn1" } }, "network": "tailscale.tailnet", "volume": { "size": 10, "zone": { "domain": "example.com" } } })),
        "each vendor's builders under its name, which the root module binds, a value tagged by module and builder as one key or as that text, and a vendor's type \
         read by another vendor and the root"
    );
    Ok(())
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
export const document = [backend({ store: cloudflare.r2() }), backend({ store: cloudflare.r2("state") }), backend({ store: cloudflare.r2("") }), backend({ store: "cloudflare.d1" })];
"#
)]
#[case::python(
    PYTHON,
    r#"
r2 = g.cloudflare.r2
document = [g.backend(store=r2()), g.backend(store=r2("state")), g.backend(store=r2("")), g.backend(store="cloudflare.d1")]
"#
)]
fn builder_of_a_word_and_a_record_of_one_tag_returns_the_word_where_its_one_argument_is_absent(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([{ "store": "cloudflare.r2" }, { "store": { "cloudflare.r2": { "bucket": "state" } } }, { "store": { "cloudflare.r2": { "bucket": "" } } }, { "store": "cloudflare.d1" }])),
        "one builder `r2` returning its word with no bucket and its tag holding any bucket given, an empty one included, and `cloudflare.d1`, another word of the \
         union, stated as text"
    );
    Ok(())
}

/// Requests of a backend: a database by its fields, a bucket and a cache by their words, and a queue by its word, by its name, by its retention, or by both,
/// beside an app whose builder makes its identity.
fn requests<const SHAPES: usize>(shapes: [(&str, Value); SHAPES]) -> Value {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let held = [
        ("App", json!({ "type": "object", "properties": { "id": { "$ref": "#/$defs/Id_app", "x-zirbana": "identity" } }, "required": ["id"], "x-zirbana": built("app", json!(["id"])) })),
        ("Id_app", json!({ "type": "string", "x-zirbana": { "kind": "app" } })),
        ("Queue", json!({ "type": "object", "properties": { "name": { "type": ["string", "null"] }, "retention": { "type": "string" } } })),
        (
            "Request",
            json!({
                "oneOf": [
                    { "type": "object", "properties": { "postgres": { "type": "object", "properties": {} } }, "required": ["postgres"], "x-zirbana": built("postgres", json!([])) },
                    { "const": "bucket", "type": "string", "x-zirbana": built("bucket", json!([])) },
                    { "const": "cache", "type": "string", "x-zirbana": built("cache", json!([])) },
                    {
                        "description": "A queue.",
                        "type": "object",
                        "properties": { "queue": { "$ref": "#/$defs/Queue" } },
                        "required": ["queue"],
                        "x-zirbana": built("queue", json!(["name"])),
                    },
                    { "const": "queue", "description": "A queue its app alone holds.", "type": "string" },
                ],
            }),
        ),
    ];
    let shapes = iter::chain(held, shapes).map(|(name, shape)| (name.to_owned(), shape)).collect();
    rooted(&json!({ "needs": { "type": ["object", "null"], "additionalProperties": { "$ref": "#/$defs/Request" } } }), &json!([]), &Value::Object(shapes))
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend, queue } from "./generated/zirbana.ts";
const uploads = queue("uploads", { retention: "7d" });
export const document = backend({ needs: { jobs: queue(), mail: queue({ retention: "1d" }), thumbs: queue("thumbs"), uploads, empty: queue({}) } });
"#, r#"
import { queue } from "./generated/zirbana.ts";
queue({ name: "uploads" });
queue("uploads", "7d");
queue({ retention: 7 });
"#, &[3, 4, 5])]
#[case::python(PYTHON, r#"
from typing import get_overloads
assert [overload.__doc__ for overload in get_overloads(g.queue)][:2] == ["A queue its app alone holds.", "A queue."], get_overloads(g.queue)
uploads = g.queue("uploads", retention="7d")
document = g.backend(needs={"jobs": g.queue(), "mail": g.queue(retention="1d"), "thumbs": g.queue("thumbs"), "uploads": uploads, "empty": g.queue()})
"#, r#"
g.queue(name="uploads")
g.queue("uploads", "7d")
g.queue(retention=7)
"#, &[2, 3, 4])]
fn builder_of_a_word_and_a_record_of_one_tag_takes_options_after_its_one_argument_or_alone(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
    assert_eq!(
        ran(runner, &requests([]), calls)?,
        Ok(json!({
            "needs": {
                "jobs": "queue",
                "mail": { "queue": { "retention": "1d" } },
                "thumbs": { "queue": { "name": "thumbs" } },
                "uploads": { "queue": { "name": "uploads", "retention": "7d" } },
                "empty": "queue",
            },
        })),
        "decisions [182] and [340]: the word with no argument and no option, the record holding the name, the options, or both, and in Python each overload with \
         its form's doc"
    );
    assert_eq!(ran(runner, &requests([]), wrong)?, Err(refused.to_vec()), "the argument as an option, an option by position, and an option of another type, each refused");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { bucket, cache, instance, postgres } from "./generated/zirbana.ts";
import { hetzner } from "./generated/zirbana/hetzner.ts";
export const document = [instance(postgres, "main"), instance(cache, "sessions", { spare: postgres }), instance(bucket, "files"), hetzner.rack(cache)];
"#, r#"
import { instance, postgres, queue } from "./generated/zirbana.ts";
instance(queue, "jobs");
instance("postgres", "main");
instance(postgres(), "main");
"#, &[3, 4, 5])]
#[case::python(PYTHON, r#"
document = [g.instance(g.postgres, "main"), g.instance(g.cache, "sessions", spare=g.postgres), g.instance(g.bucket, "files"), g.hetzner.rack(g.cache)]
"#, r#"
g.instance(g.queue, "jobs")
g.instance("postgres", "main")
g.instance(g.postgres(), "main")
"#, &[2, 3, 4])]
fn builder_passed_uncalled_where_a_field_takes_the_word_it_tags_prints_that_word(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
    let description = requests([
        (
            "Instance",
            json!({
                "type": "object",
                "properties": {
                    "id": { "$ref": "#/$defs/Id_instance", "x-zirbana": "identity" },
                    "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } },
                    "spare": { "anyOf": [{ "$ref": "#/$defs/Part" }, { "type": "null" }], "x-zirbana": { "uncalled": "Request" } },
                },
                "required": ["id", "part"],
                "x-zirbana": { "builder": { "name": "instance", "module": "zirbana", "positional": ["part", "id"] } },
            }),
        ),
        (
            "Rack",
            json!({
                "type": "object",
                "properties": { "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } } },
                "required": ["part"],
                "x-zirbana": { "builder": { "name": "rack", "module": "zirbana/hetzner", "positional": ["part"] } },
            }),
        ),
        ("Id_instance", json!({ "type": "string", "x-zirbana": { "kind": "instance" } })),
        ("Part", json!({ "enum": ["postgres", "bucket", "cache"], "type": "string" })),
    ]);
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([
            { "part": "postgres", "id": "instance:main" },
            { "part": "cache", "id": "instance:sessions", "spare": "postgres" },
            { "part": "bucket", "id": "instance:files" },
            { "part": "cache" },
        ])),
        "decision [173]: each request builder passed uncalled, printed as the word its form is tagged by, an optional one left out where absent, and a vendor's \
         builder taking the root's builders"
    );
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "a builder of a word the field does not hold, the word as text, and the builder called, each refused");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { app, instance, queue } from "./generated/zirbana.ts";
const [resize, uploads] = [app("resize"), queue("uploads", { retention: "7d" })];
export const document = [instance({ serves: [resize, uploads] }), instance({ serves: [queue("thumbs")] }), instance()];
"#, r#"
import { instance, postgres } from "./generated/zirbana.ts";
instance({ serves: [postgres()] });
instance({ serves: ["app:resize"] });
"#, &[3, 4])]
#[case::python(PYTHON, r#"
resize, uploads = g.app("resize"), g.queue("uploads", retention="7d")
item: g.InstanceServesItemQueue = uploads
document = [g.instance(serves=[resize, uploads]), g.instance(serves=[g.queue("thumbs")]), g.instance()]
"#, r#"
g.instance(serves=[g.postgres()])
g.instance(serves=["app:resize"])
"#, &[2, 3])]
fn list_takes_an_app_and_a_named_request_by_value_and_prints_each_as_its_own_field_prints_it(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
    let description = requests([(
        "Instance",
        json!({
            "type": "object",
            "properties": {
                "serves": {
                    "type": ["array", "null"],
                    "items": { "anyOf": [{ "type": "object", "properties": { "queue": { "$ref": "#/$defs/Queue" } }, "required": ["queue"] }, { "$ref": "#/$defs/Id_app" }] },
                    "minItems": 1,
                },
            },
            "x-zirbana": { "builder": { "name": "instance", "module": "zirbana", "positional": [] } },
        }),
    )]);
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([{ "serves": ["app:resize", { "queue": { "name": "uploads", "retention": "7d" } }] }, { "serves": [{ "queue": { "name": "thumbs" } }] }, {}])),
        "decision [153] and row [140]: an app printed as its identity and a named queue as `needs` prints it, each passed by value, and in Python under the class \
         the module declares for the list's item"
    );
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "a request of another form and an app's identity as text, each refused");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend, type Form, type Machine } from "./generated/zirbana.ts";
import { backblaze } from "./generated/zirbana/backblaze.ts";
import { cloudflare, type Zone } from "./generated/zirbana/cloudflare.ts";
import { digitalocean } from "./generated/zirbana/digitalocean.ts";
import { hetzner } from "./generated/zirbana/hetzner.ts";
const forms: ReadonlyArray<Form> = [backblaze.b2(), cloudflare.r2()];
const zone: Zone = cloudflare.zone();
const machines: ReadonlyArray<Machine> = [hetzner.server("edge", { size: "cx22", disk: digitalocean.disk(10) }), digitalocean.droplet("jobs", { plan: "s-1vcpu", disk: hetzner.disk(20) })];
export const document = [backend({ forms, zone }), ...machines];
"#, "import { type Form } from \"./generated/zirbana/backblaze.ts\";\nconst form: Form = \"backblaze.b2\";\n", &[1])]
#[case::python(PYTHON, r#"
from typing import get_type_hints
assert [get_type_hints(g.hetzner.server)["disk"], get_type_hints(g.digitalocean.droplet)["disk"]] == [g.digitalocean.Volume | None, g.hetzner.Disk | None]
assert [get_type_hints(g.hetzner.server)["return"], get_type_hints(g.digitalocean.droplet)["return"]] == [g.MachineDiskIdSize, g.MachineDiskIdPlan]
forms: list[g.Form] = [g.backblaze.b2(), g.cloudflare.r2()]
zone: g.cloudflare.Zone = g.cloudflare.zone()
machines: list[g.Machine] = [g.hetzner.server("edge", size="cx22", disk=g.digitalocean.disk(10)), g.digitalocean.droplet("jobs", plan="s-1vcpu", disk=g.hetzner.disk(20))]
document = [g.backend(forms=forms, zone=zone), *machines]
"#, "\nmachine: g.hetzner.Machine = g.hetzner.server(\"edge\", size=\"cx22\")\n", &[2])]
fn union_built_in_two_vendor_modules_sits_in_the_root_module_and_one_vendor_holds_its_own(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
    let word = |word: &str, name: &str, module: &str| json!({ "const": word, "type": "string", "x-zirbana": { "builder": { "name": name, "module": module, "positional": [] } } });
    let form = |field: &str, disk: &str, name: &str, module: &str| {
        json!({
            "type": "object",
            "properties": {
                "disk": { "anyOf": [{ "$ref": format!("#/$defs/{disk}") }, { "type": "null" }] },
                "id": { "$ref": "#/$defs/Id_machine", "x-zirbana": "identity" },
                field: { "type": "string" },
            },
            "required": ["id", field],
            "x-zirbana": { "builder": { "name": name, "module": module, "positional": ["id"] } },
        })
    };
    let disk = |size: &str, module: &str| {
        let builder = json!({ "builder": { "name": "disk", "module": module, "positional": [size] } });
        json!({ "type": "object", "properties": { size: { "type": "integer" } }, "required": [size], "x-zirbana": builder })
    };
    let description = rooted(
        &json!({ "forms": { "type": "array", "items": { "$ref": "#/$defs/Form" } }, "zone": { "$ref": "#/$defs/Zone" } }),
        &json!([]),
        &json!({
            "Disk": disk("size", "zirbana/hetzner"),
            "Form": { "oneOf": [word("backblaze.b2", "b2", "zirbana/backblaze"), word("cloudflare.r2", "r2", "zirbana/cloudflare")] },
            "Id_machine": { "type": "string", "x-zirbana": { "kind": "machine" } },
            "Machine": { "oneOf": [form("size", "Volume", "server", "zirbana/hetzner"), form("plan", "Disk", "droplet", "zirbana/digitalocean")] },
            "Volume": disk("gigabytes", "zirbana/digitalocean"),
            "Zone": { "oneOf": [word("cloudflare.zone", "zone", "zirbana/cloudflare")] },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([
            { "forms": ["backblaze.b2", "cloudflare.r2"], "zone": "cloudflare.zone" },
            { "id": "machine:edge", "size": "cx22", "disk": { "gigabytes": 10 } },
            { "id": "machine:jobs", "plan": "s-1vcpu", "disk": { "size": 20 } },
        ])),
        "row [139]: a union two vendors build exported by the root, one vendor alone builds exported by that vendor, and two vendor modules that read each other, \
         each builder returning its form"
    );
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "the union two vendors build, read off one vendor's module, refused");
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

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { app, node, setting, type App, type Package } from "./generated/zirbana.ts";
const apiUrl = setting("https://api.example.com");
const unkeyed: Package = { folder: "./apps/docs", env: { API_URL: apiUrl } };
const portfolio: App = app("portfolio", node("./apps/portfolio", { env: { API_URL: apiUrl } }), { settings: { apiUrl } });
export const document = [portfolio.source, app("docs", { python: { folder: "./apps/docs", env: { API_URL: "apiUrl" } } }).source];
"#
)]
#[case::python(
    PYTHON,
    r#"
api_url = g.setting("https://api.example.com")
unkeyed: g.Package = {"folder": "./apps/docs", "env": {"API_URL": api_url}}
portfolio: g.App = g.app("portfolio", g.node("./apps/portfolio", env={"API_URL": api_url}), settings={"apiUrl": api_url})
document = [portfolio["source"], g.app("docs", {"python": {"folder": "./apps/docs", "env": {"API_URL": "apiUrl"}}})["source"]]
"#
)]
fn map_a_builder_prints_as_keys_is_typed_in_a_document_as_a_key_or_the_value_its_writer_passed(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
    assert_eq!(
        ran(runner, &keyed_settings(), calls)?,
        Ok(json!([{ "node": { "folder": "./apps/portfolio", "env": { "API_URL": "apiUrl" } } }, { "python": { "folder": "./apps/docs", "env": { "API_URL": "apiUrl" } } }])),
        "row [139]: an app's `env` typed as the key it holds after keying or the value as passed, so a source a writer states whole may hold either"
    );
    Ok(())
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { linode } from "./generated/zirbana/linode.ts";
import { vultr } from "./generated/zirbana/vultr.ts";
export const document = [linode.instance({ plan: "g6" }), vultr.instance({ plan: "vc2" })];
"#
)]
#[case::python(
    PYTHON,
    r#"
document = [g.linode.instance(plan="g6"), g.vultr.instance(plan="vc2")]
"#
)]
fn builder_name_in_two_modules_is_two_builders(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
    let instance = |module: &str| json!({ "type": "object", "properties": { "plan": { "type": "string" } }, "x-zirbana": { "builder": { "name": "instance", "module": module, "positional": [] } } });
    let description = rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({ "Linode": instance("zirbana/linode"), "Vultr": instance("zirbana/vultr") }));
    assert_eq!(ran(runner, &description, calls)?, Ok(json!([{ "plan": "g6" }, { "plan": "vc2" }])), "`instance` of Linode and of Vultr, each under its own vendor's name");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, [
    "readonly attempts?: Attempts | string;",
    "readonly location?: Location | (string & {});",
    "readonly region?: \"fsn1\" | \"nbg1\" | (string & {});",
    "readonly size?: \"cx22\" | \"cx32\" | (string & {});",
    "readonly structure?: string | Folder;",
], r#"
import { backend } from "./generated/zirbana.ts";
export const document = backend({ attempts: 3, location: "hel1", region: "fsn1", size: "cx43", structure: { folder: "./sql" } });
"#)]
#[case::python(PYTHON, [
    "attempts: NotRequired[Attempts | str | None]",
    "location: NotRequired[Location | str | None]",
    "region: NotRequired[Literal[\"fsn1\", \"nbg1\"] | str | None]",
    "size: NotRequired[Literal[\"cx22\", \"cx32\"] | str | None]",
    "structure: NotRequired[str | Folder | None]",
], r#"
document = g.backend(attempts=3, location="hel1", region="fsn1", size="cx43", structure={"folder": "./sql"})
"#)]
fn known_names_beside_any_text_keep_their_completion(#[case] runner: Runner, #[case] declared: [&str; 5], #[case] calls: &str) -> Result<(), Box<dyn Error>> {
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
    let built = (runner.generate)(&description)?;
    assert_eq!(
        built.first().map(|(_, text)| declared.into_iter().filter(|line| !text.lines().any(|held| held.trim() == *line)).collect::<Vec<_>>()),
        Some(Vec::new()),
        "text beside words alone, named or in place, as `string & {{}}` in TypeScript, which keeps each word's completion, and as `str` beside each `Literal` in \
         Python, and text beside a count or a record as text, each line of the document's type"
    );
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!({ "attempts": 3, "location": "hel1", "region": "fsn1", "size": "cx43", "structure": { "folder": "./sql" } })),
        "a known word and any text each accepted and printed as written"
    );
    Ok(())
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { app, instance } from "./generated/zirbana.ts";
export const document = [
    instance([app("front"), "bucket", { queue: "send" }], { queue: "jobs" }, {
        maybe: ["bucket", app("maybe")], queues: [{ queue: "mail" }, app("mailer")], reserve: [{ queue: "spill" }, app("reserve")], spare: app("spare"),
    }),
    instance([{ queue: "only" }], app("target"), { queues: [], spare: "bucket" }),
    instance([app("ro")], "bucket", { queues: [] }),
];
"#
)]
#[case::python(
    PYTHON,
    r#"
from types import MappingProxyType
from typing import cast
document = [
    g.instance([g.app("front"), "bucket", {"queue": "send"}], {"queue": "jobs"},
        maybe=["bucket", g.app("maybe")], queues=[{"queue": "mail"}, g.app("mailer")], reserve=[{"queue": "spill"}, g.app("reserve")], spare=g.app("spare"),
    ),
    g.instance([{"queue": "only"}], g.app("target"), queues=[], spare="bucket"),
    g.instance([cast(g.App, MappingProxyType(g.app("ro")))], "bucket", queues=[]),
]
"#
)]
fn reference_in_a_union_takes_the_thing_and_prints_its_identity_beside_other_values_printed_whole(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(
        ran(runner, &description, calls)?,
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
            { "serves": ["app:ro"], "target": "bucket", "queues": [] },
        ])),
        "each app printed as its identity field, whatever it is named, and in Python whatever mapping holds it, each request as given, in every placement, and \
         each option left out absent"
    );
    Ok(())
}

/// TypeScript alone, whose doc comment `*/` ends: a doc of that text, of one line or of many, stays inside its comment.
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
        "import * as _kernel from \"../kernel.ts\";\n",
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
        "    return _kernel.written({ backend: backend });\n",
        "}\n",
    ]
    .concat();
    assert_eq!(
        typescript::builders::modules(&description)?,
        vec![(PathBuf::from("src/generated/zirbana.ts"), zirbana)],
        "`*/` of a doc escaped on every line so it ends no comment of one line or of many, and each line of a field's doc, its blank line and its note of support \
         included, a line of its comment and of the function's"
    );
    let calls = "\nimport { backend } from \"./generated/zirbana.ts\";\nexport const document = backend(\"tools\");\n";
    assert_eq!(ran(TYPESCRIPT, &description, calls)?, Ok(json!({ "backend": "tools" })), "the module parses with every comment closed where it should be");
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_failure_persistence(proptest::test_runner::FileFailurePersistence::WithSource("proptest-regressions")))]

    /// TypeScript alone: each comment ends where the generator ends it, a field's doc of any text, `*/` and line breaks included, closing the field's comment and
    /// the builder's alone.
    #[test]
    fn doc_of_any_text_closes_only_the_comments_the_generator_writes(text in "[a-z */\\\\\n\r]{1,40}") {
        let description = rooted(&json!({ "backend": { "description": text, "type": "string" } }), &json!(["backend"]), &json!({}));
        let built = typescript::builders::modules(&description)?;
        prop_assert_eq!(built.iter().map(|(_, module)| module.matches("*/").count()).collect::<Vec<_>>(), [3], "one module, holding the root's comment, the field's, and the builder's");
    }
}

/// Python alone, whose docstring a quote or a backslash would end or escape: a doc of that text, of one line or of many, stays inside its docstring.
#[test]
fn doc_text_stays_inside_its_docstring_on_every_line() -> Result<(), Box<dyn Error>> {
    let description = json!({
        "title": "Document",
        "description": "Backend \"tools\", ending in \\",
        "type": "object",
        "properties": { "backend": { "description": "Name, in \"\"\"quotes\"\"\", ending in \\\nUnique per account.", "type": "string" } },
        "required": ["backend"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["backend"] } },
        "$defs": { "Blank": { "description": "", "type": "object", "properties": {} }, "Empty": { "description": "No fields.", "type": "object", "properties": {} } },
    });
    let calls = r#"
assert g.Document.__doc__ == 'Backend "tools", ending in \\', g.Document.__doc__
assert g.backend.__doc__ == 'Backend "tools", ending in \\\n\nArgs:\n    backend: Name, in """quotes""", ending in \\\n        Unique per account.\n', g.backend.__doc__
assert g.Empty.__doc__ == "No fields.", g.Empty.__doc__
blank: g.Blank = {}
document = g.backend("tools")
"#;
    assert_eq!(
        ran(PYTHON, &description, calls)?,
        Ok(json!({ "backend": "tools" })),
        "each quote and backslash of a doc kept in its docstring, of one line or of many, each line of a parameter's doc a line of its entry under `Args`, \
         and a record of no field holding its doc alone, or nothing where its doc holds no text"
    );
    Ok(())
}

/// Python alone, whose docstring lists each argument under `Args:`: a builder whose own doc holds no text keeps that list.
#[rstest]
#[case::empty(json!(""))]
#[case::absent(Value::Null)]
fn builder_of_a_doc_of_no_text_keeps_each_argument_under_args(#[case] doc: Value) -> Result<(), Box<dyn Error>> {
    let description = json!({
        "title": "Document",
        "description": doc,
        "type": "object",
        "properties": { "backend": { "description": "Name.", "type": "string" } },
        "required": ["backend"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["backend"] } },
    });
    let calls = "\nimport inspect\nassert inspect.getdoc(g.backend) == \"Args:\\n    backend: Name.\", g.backend.__doc__\ndocument = g.backend(\"tools\")\n";
    assert_eq!(ran(PYTHON, &description, calls)?, Ok(json!({ "backend": "tools" })), "each argument indented under `Args:` as Python reads the docstring, with no line of doc above it");
    Ok(())
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { backend } from "./generated/zirbana.ts";
export const document = [backend([]), backend(["web"], "edge"), backend([], undefined, { note: "n" })];
"#
)]
#[case::python(
    PYTHON,
    r#"
document = [g.backend([]), g.backend(["web"], "edge"), g.backend([], note="n")]
"#
)]
fn list_of_no_least_count_takes_no_item_and_an_optional_option_may_follow_an_optional_positional(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
    let description = json!({
        "title": "Document",
        "type": "object",
        "properties": { "label": { "type": "string" }, "note": { "type": "string" }, "tags": { "type": "array", "items": { "type": "string" }, "minItems": 0 } },
        "required": ["tags"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["tags", "label"] } },
    });
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([{ "tags": [] }, { "tags": ["web"], "label": "edge" }, { "tags": [], "note": "n" }])),
        "a list of at least none empty, an optional positional left out or given, and an optional option after it"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, "\nimport { stop } from \"./generated/zirbana.ts\";\nexport const document = stop(\"TERM\");\n")]
#[case::python(PYTHON, "\ndocument = g.stop(\"TERM\")\n")]
fn form_whose_one_key_holds_no_record_stays_untagged(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(ran(runner, &description, calls)?, Ok(json!({ "stop": "TERM" })), "a form whose one key names a closed set of words takes that word by position");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, ["src/generated/zirbana.ts", "src/generated/zirbana/cloud/digitalocean.ts", "src/generated/zirbana/cloud/hetzner.ts"], r#"
import { backend } from "./generated/zirbana.ts";
import { digitalocean } from "./generated/zirbana/cloud/digitalocean.ts";
import { hetzner } from "./generated/zirbana/cloud/hetzner.ts";
export const document = [backend({ app: hetzner.webApp("docs"), machine: hetzner.server("cx22") }), backend({ machine: digitalocean.droplet("s-1vcpu") })];
"#)]
#[case::python(PYTHON, ["python/zirbana/_generated/__init__.py", "python/zirbana/_generated/cloud/digitalocean.py", "python/zirbana/_generated/cloud/hetzner.py"], r#"
from zirbana._generated.cloud import digitalocean, hetzner
identity: hetzner.WebAppId = hetzner.web_app("docs")["id"]
document = [g.backend(app=hetzner.web_app("docs"), machine=hetzner.server("cx22")), g.backend(machine=digitalocean.droplet("s-1vcpu"))]
"#)]
fn vendor_modules_two_levels_down_read_the_kernel_and_each_other_and_the_root_reads_them(#[case] runner: Runner, #[case] paths: [&str; 3], #[case] calls: &str) -> Result<(), Box<dyn Error>> {
    let form = |field: &str, name: &str, module: &str| {
        json!({
            "type": "object",
            "properties": { field: { "type": "string" }, "release": { "type": "string", "x-zirbana": { "fill": "version" } } },
            "required": [field, "release"],
            "x-zirbana": { "builder": { "name": name, "module": module, "positional": [field] } },
        })
    };
    let description = rooted(
        &json!({ "app": { "$ref": "#/$defs/Id_web_app" }, "machine": { "$ref": "#/$defs/Machine" } }),
        &json!([]),
        &json!({
            "Id_web_app": { "type": "string", "x-zirbana": { "kind": "web-app" } },
            "Machine": { "oneOf": [form("size", "server", "zirbana/cloud/hetzner"), form("plan", "droplet", "zirbana/cloud/digitalocean")] },
            "WebApp": {
                "type": "object",
                "properties": { "id": { "$ref": "#/$defs/Id_web_app", "x-zirbana": "identity" } },
                "required": ["id"],
                "x-zirbana": { "builder": { "name": "webApp", "module": "zirbana/cloud/hetzner", "positional": ["id"] } },
            },
        }),
    );
    let built = (runner.generate)(&description)?.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    assert_eq!(built, paths.map(PathBuf::from), "a vendor two levels down, two folders down");
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([{ "app": "web-app:docs", "machine": { "size": "cx22", "release": RELEASE } }, { "machine": { "plan": "s-1vcpu", "release": RELEASE } }])),
        "two vendor modules two folders below the root, one exporting the union the other's builder returns, each reading the kernel, and the root taking the app \
         of one, its identity named in upper camel case from its kind"
    );
    assert_eq!((runner.generate)(&json!({ "title": "Document", "type": "object", "properties": {} }))?, Vec::new(), "a description of no builder makes no module");
    Ok(())
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { backend, host } from "./generated/zirbana.ts";
const box = host("box");
export const document = [backend({ "run-after": [box], "on-host": box }), backend({})];
"#
)]
#[case::python(
    PYTHON,
    r#"
box = g.host("box")
document = [g.backend(run_after=[box], on_host=box), g.backend()]
"#
)]
fn option_of_a_key_no_identifier_spells_prints_the_identity_of_each_thing_it_refers_to(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "on-host": { "$ref": "#/$defs/Id_host" }, "run-after": { "type": "array", "items": { "$ref": "#/$defs/Id_host" } } }),
        &json!([]),
        &json!({
            "Host": {
                "type": "object",
                "properties": { "id": { "$ref": "#/$defs/Id_host", "x-zirbana": "identity" } },
                "required": ["id"],
                "x-zirbana": { "builder": { "name": "host", "module": "zirbana", "positional": ["id"] } },
            },
            "Id_host": { "type": "string", "x-zirbana": { "kind": "host" } },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([{ "run-after": ["host:box"], "on-host": "host:box" }, {}])),
        "an option whose key no identifier spells, read and printed as the identity of each thing it refers to, alone or in a list, and absent where left out"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, "\nimport { backend } from \"./generated/zirbana.ts\";\nexport const document = backend({ record: RECORD });\n")]
#[case::python(PYTHON, "\ndocument = g.backend(record=RECORD)\n")]
fn key_of_any_spelling_is_typed_and_printed_as_written(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
    let keys = ["", "1st", "$ok", "_ok", "a-b", "hetzner.server", "class", "default", "from", "None", "on-failure", "__secret", "__kept__"];
    let properties = keys.iter().map(|key| ((*key).to_owned(), json!({ "type": "string" }))).collect::<serde_json::Map<_, _>>();
    let description = rooted(&json!({ "record": { "$ref": "#/$defs/Record" } }), &json!([]), &json!({ "Record": { "type": "object", "properties": properties, "required": keys } }));
    let record = Value::Object(keys.iter().map(|key| ((*key).to_owned(), json!(key))).collect());
    assert_eq!(
        ran(runner, &description, &calls.replace("RECORD", &record.to_string()))?,
        Ok(json!({ "record": record })),
        "every key, an identifier, a keyword, a name Python renames, or none of them, a key of its record's type, printed as written"
    );
    Ok(())
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { backend, files, responseCache } from "./generated/zirbana.ts";
export const document = [
    backend("node"), backend("node", { "on-failure": "retry", "retry-on": "timeout" }), responseCache("debug", { Class: "hot" }),
    files({ path: "dist" }, { from: "node", "on-failure": "retry", base: { name: "web" } }),
];
"#
)]
#[case::python(
    PYTHON,
    r#"
import inspect
from typing import get_type_hints
kinds = {name: parameter.kind for name, parameter in inspect.signature(g.backend).parameters.items()}
assert kinds == {"from_": inspect.Parameter.POSITIONAL_ONLY, "on_failure": inspect.Parameter.KEYWORD_ONLY, "retry_on": inspect.Parameter.KEYWORD_ONLY}, kinds
assert list(get_type_hints(g.Files)) == ["base", "folder", "from", "on-failure"]
document = [
    g.backend("node"), g.backend("node", on_failure="retry", retry_on="timeout"), g.response_cache("debug", class_="hot"),
    g.files({"path": "dist"}, from_="node", on_failure="retry", base={"name": "web"}),
]
"#
)]
fn names_follow_each_languages_spelling_while_keys_keep_their_own(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
    let description = json!({
        "title": "Document",
        "type": "object",
        "properties": { "from": { "type": "string" }, "on-failure": { "type": "string" }, "retry-on": { "type": "string" } },
        "required": ["from"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["from"] } },
        "$defs": {
            "Cache": {
                "type": "object",
                "properties": { "Class": { "type": ["string", "null"] }, "logLevel": { "type": "string" } },
                "required": ["logLevel"],
                "x-zirbana": { "builder": { "name": "responseCache", "module": "zirbana", "positional": ["logLevel"] } },
            },
            "Files": {
                "type": "object",
                "properties": {
                    "base": { "anyOf": [{ "$ref": "#/$defs/Source" }, { "type": "null" }] },
                    "folder": { "type": "object", "properties": { "path": { "type": "string" } }, "required": ["path"] },
                    "from": { "type": ["string", "null"] },
                    "on-failure": { "type": ["string", "null"] },
                },
                "required": ["folder"],
                "x-zirbana": { "builder": { "name": "files", "module": "zirbana", "positional": ["folder"] } },
            },
            "Source": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
        },
    });
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([
            { "from": "node" },
            { "from": "node", "on-failure": "retry", "retry-on": "timeout" },
            { "logLevel": "debug", "Class": "hot" },
            { "folder": { "path": "dist" }, "base": { "name": "web" }, "from": "node", "on-failure": "retry" },
        ])),
        "SHAPE.md section 07.1: each builder and parameter named as its language names one, in Python snake case with an underscore after a keyword and a key \
         no name spells taken as a name Python spells, by position or as a keyword, and each key printed as written"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, "\nimport { activity, backend } from \"./generated/zirbana.ts\";\nexport const document = [backend({ renew: activity() }), backend()];\n", r#"
import { backend } from "./generated/zirbana.ts";
backend("activity");
"#, &[3])]
#[case::python(PYTHON, "\ndocument = [g.backend(renew=g.activity()), g.backend()]\n", "\ng.backend(\"activity\")\n", &[2])]
fn builder_of_the_one_form_of_a_shape_and_with_no_positional_field_takes_options_alone(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "renew": { "anyOf": [{ "$ref": "#/$defs/Renew" }, { "type": "null" }] } }),
        &json!([]),
        &json!({ "Renew": { "oneOf": [{ "const": "activity", "type": "string", "x-zirbana": { "builder": { "name": "activity", "module": "zirbana", "positional": [] } } }] } }),
    );
    assert_eq!(ran(runner, &description, calls)?, Ok(json!([{ "renew": "activity" }, {}])), "the builder of the one form, and options alone, each left out");
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "an option by position, refused");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { app, node, setting } from "./generated/zirbana.ts";
const [apiUrl, twice] = [setting("https://api.example.com"), setting("info")];
const shared = node("./apps/portfolio", { env: { API_URL: apiUrl, LEVEL: twice, LOOSE: setting("loose") } });
export const document = [
    app("portfolio", shared, { settings: { apiUrl, debug: twice, info: twice } }),
    app("mirror", shared, { settings: { url: apiUrl } }),
    app("ingest", { python: { folder: "./apps/ingest", env: { API_URL: apiUrl } } }),
];
"#, "import { node } from \"./generated/zirbana.ts\";\nnode(\"./apps/docs\", { env: { API_URL: \"apiUrl\" } });\n", &[2])]
#[case::python(PYTHON, r#"
api_url, twice = g.setting("https://api.example.com"), g.setting("info")
shared = g.node("./apps/portfolio", env={"API_URL": api_url, "LEVEL": twice, "LOOSE": g.setting("loose")})
document = [
    g.app("portfolio", shared, settings={"apiUrl": api_url, "debug": twice, "info": twice}),
    g.app("mirror", shared, settings={"url": api_url}),
    g.app("ingest", {"python": {"folder": "./apps/ingest", "env": {"API_URL": api_url}}}),
]
"#, "\ng.node(\"./apps/docs\", env={\"API_URL\": \"apiUrl\"})\n", &[2])]
fn builder_prints_the_key_of_the_one_setting_holding_each_value_of_a_map_below_its_record(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
    let env = |key: &str| json!({ "API_URL": key, "LEVEL": { "setting": "info" }, "LOOSE": { "setting": "loose" } });
    assert_eq!(
        ran(runner, &keyed_settings(), calls)?,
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
    assert_eq!(ran(runner, &keyed_settings(), wrong)?, Err(refused.to_vec()), "a setting's key as text, where its value is wanted, refused");
    Ok(())
}

/// A setting by its builder, which `env` and `mounts` of a package name by key.
fn setting() -> Value {
    let builder = json!({ "builder": { "name": "setting", "module": "zirbana", "positional": ["setting"] } });
    json!({ "oneOf": [{ "type": "object", "properties": { "setting": { "type": "string" } }, "required": ["setting"], "x-zirbana": builder }] })
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { app, node, setting } from "./generated/zirbana.ts";
const [shared, other] = [setting("a"), setting("b")];
export const document = [
    app("one", node("./one", { env: { A: shared }, settings: { mine: shared } }), { settings: { theirs: shared } }).source,
    app("two", node("./two", { env: { B: shared }, settings: { elsewhere: other } }), { settings: { theirs: shared } }).source,
];
"#
)]
#[case::python(
    PYTHON,
    r#"
shared, other = g.setting("a"), g.setting("b")
document = [
    g.app("one", g.node("./one", env={"A": shared}, settings={"mine": shared}), settings={"theirs": shared})["source"],
    g.app("two", g.node("./two", env={"B": shared}, settings={"elsewhere": other}), settings={"theirs": shared})["source"],
]
"#
)]
fn builder_whose_own_record_holds_the_keyed_field_prints_its_keys_and_a_builder_above_it_prints_none(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([
            { "node": { "folder": "./one", "env": { "A": "mine" }, "settings": { "mine": { "setting": "a" } } } },
            { "node": { "folder": "./two", "env": { "B": { "setting": "a" } }, "settings": { "elsewhere": { "setting": "b" } } } },
        ])),
        "decision [195]: the nearest builder whose record holds `settings` prints the key, and the value as passed where none of its own holds it, whatever the app above holds"
    );
    Ok(())
}

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { app, setting } from "./generated/zirbana.ts";
const [level, token] = [setting("info"), setting("t")];
const { source, check } = app("portfolio", { env: { LEVEL: level }, mounts: { TOKEN: token } }, { check: { env: { LEVEL: level } }, settings: { level }, secrets: { token } });
export const document = { source, check };
"#
)]
#[case::python(
    PYTHON,
    r#"
level, token = g.setting("info"), g.setting("t")
built = g.app("portfolio", {"env": {"LEVEL": level}, "mounts": {"TOKEN": token}}, check={"env": {"LEVEL": level}}, settings={"level": level}, secrets={"token": token})
document = {"source": built["source"], "check": built.get("check")}
"#
)]
fn keyed_maps_under_two_fields_and_by_two_fields_each_print_the_keys_of_their_own(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!({ "source": { "env": { "LEVEL": "level" }, "mounts": { "TOKEN": "token" } }, "check": { "env": { "LEVEL": "level" } } })),
        "row [145]: two fields above maps keyed by one field, and two maps under one field keyed by two fields, each printed with the keys of its own"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { app, container, place, route } from "./generated/zirbana.ts";
const portfolio = app("portfolio", { processes: { web: { port: 3000 }, work: { entry: "w.js" } } });
const row = { port: 1 };
const [first, second] = [app("first", { processes: { web: row } }), app("second", { processes: { web: row } })];
export const document = [
    portfolio, place(portfolio.processes.work, "box"), place(first.processes.web, "one"), place(second.processes.web, "two"),
    route(portfolio.processes.web), route(container("search")),
];
"#, r#"
import { app, place } from "./generated/zirbana.ts";
const [portfolio, bare] = [app("portfolio", { processes: { web: { port: 3000 } } }), app("bare")];
place(portfolio.processes.cron, "box");
place({ entry: "x.js" }, "box");
place(bare.processes.web, "box");
"#, &[4, 5, 6])]
#[case::python(PYTHON, r#"
portfolio = g.app("portfolio", processes={"web": {"port": 3000}, "work": {"entry": "w.js"}})
apps: list[g.App] = [portfolio, g.app("bare")]
row: g.Process = {"port": 1}
first, second = g.app("first", processes={"web": row}), g.app("second", processes={"web": row})
try:
    g.place({"port": 1}, "box")
except AttributeError:
    pass
else:
    raise AssertionError("a row no app returned is refused where it is read")
document = [
    portfolio, g.place(portfolio["processes"]["work"], "box"), g.place(first["processes"]["web"], "one"), g.place(second["processes"]["web"], "two"),
    g.route(portfolio["processes"]["web"]), g.route(g.container("search")),
]
"#, "\ng.place(g.app(\"bare\")[\"processes\"][\"web\"], \"box\")\n", &[2])]
fn builder_attaches_a_reference_to_each_row_of_a_map_and_a_field_taking_one_prints_it(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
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
    let reference = |app: &str, process: &str| json!({ "app": format!("app:{app}"), "process": process });
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([
            { "id": "app:portfolio", "processes": { "web": { "port": 3000 }, "work": { "entry": "w.js" } } },
            { "process": reference("portfolio", "work"), "machine": "box" },
            { "process": reference("first", "web"), "machine": "one" },
            { "process": reference("second", "web"), "machine": "two" },
            { "target": reference("portfolio", "web") },
            { "target": "container:search" },
        ])),
        "decision [150]: the app printed with no reference, each place and route printing the reference of its row, as SHAPE.md section 03.5 draws \
         `place(portfolio.processes.work, box)`, one row passed to two apps carrying each app's, a container beside it printed as its identity, and in Python a \
         row no app returned refused as it is read"
    );
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "a process of an app stating none refused, and in TypeScript a process its app does not declare and a row no app returned");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
export const document = backend({ forms: [cloudflare.r2(), "backblaze.b2"], store: cloudflare.r2("state") });
"#, r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
backend({ store: cloudflare.r2() });
backend({ forms: [cloudflare.r2("state")] });
"#, &[4, 5])]
#[case::python(PYTHON, r#"
r2 = g.cloudflare.r2
document = g.backend(forms=[r2(), "backblaze.b2"], store=r2("state"))
"#, r#"
r2 = g.cloudflare.r2
g.backend(store=r2())
g.backend(forms=[r2("state")])
"#, &[3, 4])]
fn builder_of_a_word_of_one_shape_and_a_record_of_another_takes_an_overload_for_each(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!({ "forms": ["cloudflare.r2", "backblaze.b2"], "store": { "cloudflare.r2": { "bucket": "state" } } })),
        "one builder `r2` returning the word of `Form` with no bucket and the record of `Bucket` with one"
    );
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "the word where a bucket is wanted and the record where a form is wanted, each refused");
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { route } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
const { zone } = cloudflare;
export const document = [route(zone("example.com"), { mirrors: [zone("example.org")] }), route(zone("example.net"), { fallback: zone("example.io") })];
"#, "import { route } from \"./generated/zirbana.ts\";\nroute(\"zone:example.com\");\n", &[2])]
#[case::python(PYTHON, r#"
zone = g.cloudflare.zone
document = [g.route(zone("example.com"), mirrors=[zone("example.org")]), g.route(zone("example.net"), fallback=zone("example.io"))]
"#, "\ng.route(\"zone:example.com\")\n", &[2])]
fn reference_to_a_thing_whose_builder_tags_it_prints_the_identity_under_its_tag(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Box<dyn Error>> {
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
    assert_eq!(
        ran(runner, &description, calls)?,
        Ok(json!([{ "zone": "zone:example.com", "mirrors": ["zone:example.org"] }, { "zone": "zone:example.net", "fallback": "zone:example.io" }])),
        "a zone taken as the value its vendor's builder tags, and its identity read under whichever tag it holds, alone, left out, or in a list"
    );
    assert_eq!(ran(runner, &description, wrong)?, Err(refused.to_vec()), "a zone's identity as text, refused");
    Ok(())
}

/// Python alone, which states a record no name holds as a class: each such class named from where it sits, which no other shape takes.
#[test]
fn record_no_name_holds_takes_a_class_named_from_where_it_sits_that_no_other_shape_takes() -> Result<(), Box<dyn Error>> {
    let tagged = |key: &str, field: &str, word: &str| {
        let form = json!({ "type": "object", "properties": { field: { "type": "string" } }, "required": [field] });
        json!({ "oneOf": [{ "type": "object", "properties": { key: form }, "required": [key] }, { "const": word, "type": "string" }] })
    };
    let limits = json!({ "type": "object", "properties": { "max": { "type": "integer" } }, "required": ["max"] });
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Backup": tagged("backblaze", "bucket", "none"),
            "Items": { "type": "array", "items": { "type": "object", "properties": { "key": { "type": "string" } }, "required": ["key"] } },
            "Labels": { "type": "object", "additionalProperties": { "type": "object", "properties": { "text": { "type": "string" } }, "required": ["text"] } },
            "Postgres": { "type": "object", "properties": { "limits": limits } },
            "Probe": {
                "oneOf": [{
                    "type": "object",
                    "properties": { "http": { "type": "string" }, "options": { "type": "object", "properties": { "timeout": { "type": "integer" } }, "required": ["timeout"] } },
                    "required": ["http"],
                    "x-zirbana": built("http", json!(["http"])),
                }],
            },
            "Request": {
                "oneOf": [
                    { "type": "object", "properties": { "database": { "$ref": "#/$defs/Postgres" } }, "required": ["database"], "x-zirbana": built("database", json!([])) },
                    { "type": "object", "properties": { "store": { "type": "object", "properties": { "limits": limits } } }, "required": ["store"], "x-zirbana": built("store", json!([])) },
                ],
            },
            "Store": tagged("backblaze", "region", "local"),
        }),
    );
    let calls = r#"
backup: g.BackupBackblazeFields = {"bucket": "b"}
store: g.StoreBackblazeFields = {"region": "r"}
item: g.ItemsItem = {"key": "k"}
label: g.LabelsValue = {"text": "t"}
document = [g.http("/health", options={"timeout": 3}), g.database(limits={"max": 2}), g.store(limits={"max": 3})]
"#;
    assert_eq!(
        ran(PYTHON, &description, calls)?,
        Ok(json!([{ "http": "/health", "options": { "timeout": 3 } }, { "database": { "limits": { "max": 2 } } }, { "store": { "limits": { "max": 3 } } }])),
        "two unions tagging a record by one key each naming it for its own form, the record of a list or map named for its item or value, and each parameter \
         typed by its class"
    );
    let wrong = "\nbackup: g.BackupBackblazeFields = {\"region\": \"r\"}\ng.store(limits={\"min\": 1})\n";
    assert_eq!(ran(PYTHON, &description, wrong)?, Err(vec![2, 3]), "each class holding its own fields alone");
    Ok(())
}

/// Python alone, which reads a class off the module that defines it: a builder whose shape another module exports takes each class its parameters take off that
/// module.
#[test]
fn builder_of_a_shape_another_module_exports_reads_each_class_its_parameters_take_off_that_module() -> Result<(), Box<dyn Error>> {
    let fields = |size: &str| json!({ "backup": { "type": "object", "properties": { "days": { "type": "integer" } }, "required": ["days"] }, size: { "type": "string" } });
    let form = |tag: Option<&str>, size: &str, name: &str, module: &str| {
        let builder = json!({ "builder": { "name": name, "module": module, "positional": [size] } });
        tag.map_or_else(
            || json!({ "type": "object", "properties": fields(size), "required": [size], "x-zirbana": builder }),
            |tag| json!({ "type": "object", "properties": { tag: { "type": "object", "properties": fields(size), "required": [size] } }, "required": [tag], "x-zirbana": builder }),
        )
    };
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Machine": { "oneOf": [form(None, "size", "server", "zirbana/hetzner"), form(None, "plan", "droplet", "zirbana/digitalocean")] },
            "Tagged": { "oneOf": [form(Some("hetzner.box"), "size", "box", "zirbana/hetzner"), form(Some("digitalocean.vm"), "plan", "vm", "zirbana/digitalocean")] },
        }),
    );
    let calls = "\ndocument = [g.digitalocean.droplet(\"s-1vcpu\", backup={\"days\": 7}), g.digitalocean.vm(\"s-1vcpu\", backup={\"days\": 7})]\n";
    assert_eq!(
        ran(PYTHON, &description, calls)?,
        Ok(json!([{ "plan": "s-1vcpu", "backup": { "days": 7 } }, { "digitalocean.vm": { "plan": "s-1vcpu", "backup": { "days": 7 } } }])),
        "the class of the record `backup` holds read off the module that defines it, under a form with fields or a tagged one"
    );
    Ok(())
}

/// Python alone, which names a class for each record no name holds and spells a run of words as one `Literal`: the record a record field holds is named for its
/// key, and words side by side join one `Literal`.
#[test]
fn record_of_one_record_field_names_it_for_its_key_and_words_side_by_side_join_one_literal() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Choice": { "oneOf": [{ "const": "a", "type": "string" }, { "const": "b", "type": "string" }, { "type": "integer" }, { "const": "c", "type": "string" }] },
            "Pair": {
                "type": "object",
                "properties": { "inner": { "type": "object", "properties": { "host": { "type": "string" } }, "required": ["host"] } },
                "required": ["inner"],
                "x-zirbana": { "builder": { "name": "pair", "module": "zirbana", "positional": [] } },
            },
        }),
    );
    let calls = r#"
from typing import Literal
assert g.Choice.__value__ == Literal["a", "b"] | int | Literal["c"], g.Choice.__value__
inner: g.PairInner = {"host": "db"}
document = g.pair(inner=inner)
"#;
    assert_eq!(
        ran(PYTHON, &description, calls)?,
        Ok(json!({ "inner": { "host": "db" } })),
        "the record a plain record holds named for its key, and words side by side one `Literal` beside each other member"
    );
    assert_eq!(ran(PYTHON, &description, "\nchoice: g.Choice = \"d\"\n")?, Err(vec![2]), "a word outside its set, refused");
    Ok(())
}

/// Python alone, which states a record in a class body unless a key spells no name there: each key, whichever form its record takes, the key of that record.
#[test]
fn every_key_stays_the_key_of_its_record_whether_or_not_python_spells_it_as_a_name() -> Result<(), Box<dyn Error>> {
    let keys = "False None True and as assert async await break class continue def del elif else except finally for from global \
                if import in is lambda nonlocal not or pass raise return try while with yield"
        .split(' ')
        .chain(["on-failure", "1st", "", "__secret", "__a_", "___", "__kept__", "v2"])
        .collect::<Vec<_>>();
    let shapes = keys.iter().enumerate().map(|(index, key)| (format!("Key{index}"), json!({ "type": "object", "properties": { (*key): { "type": "string" } }, "required": [key] }))).collect();
    let calls = format!(
        "\nimport keyword\nfrom typing import get_type_hints\ndocument = [list(get_type_hints(getattr(g, f\"Key{{index}}\"))) for index in range({})]\n\
         assert set(keyword.kwlist) <= {{key for [key] in document}}, set(keyword.kwlist)\n",
        keys.len()
    );
    assert_eq!(
        ran(PYTHON, &rooted(&json!({}), &json!([]), &Value::Object(shapes)), &calls)?,
        Ok(json!(keys.iter().map(|key| [key]).collect::<Vec<_>>())),
        "every keyword, name Python renames or not, and text no name spells, the key of its record"
    );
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
    #[case(default(serde_json::Map::new()))] mut shapes: serde_json::Map<String, Value>,
    #[values(TYPESCRIPT, PYTHON)] runner: Runner,
) {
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
        (runner.generate)(&description),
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
fn builder_name_repeated_in_one_module_is_refused_naming_module_and_builder(#[case] repeated: (&str, &str), #[case] shapes: Value, #[values(TYPESCRIPT, PYTHON)] runner: Runner) {
    let description = rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &shapes);
    assert_matches!(
        (runner.generate)(&description),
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
#[case::attach_of_a_shape_holding_a_field_beside_the_identity_and_the_key(
    rooted(&json!({
        "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" },
        "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } },
    }), &json!(["id"]), &json!({
        "Held": {
            "type": "object",
            "properties": { "backend": { "$ref": "#/$defs/Id_backend" }, "name": { "type": "string" }, "note": { "type": "string" } },
            "required": ["backend", "name"],
        },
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
#[case::positional_word_javascript_reserves(rooted(&json!({ "class": { "type": "string" } }), &json!(["class"]), &json!({})), ("backend", "class", Fault::Unspelled))]
#[case::positional_word_strict_javascript_names_no_parameter(rooted(&json!({ "arguments": { "type": "string" } }), &json!(["arguments"]), &json!({})), ("backend", "arguments", Fault::Unspelled))]
#[case::positional_key_no_identifier(rooted(&json!({ "max-size": { "type": "string" } }), &json!(["max-size"]), &json!({})), ("backend", "max-size", Fault::Unspelled))]
#[case::uncalled_of_a_shape_no_builder_makes(
    rooted(&json!({ "part": { "enum": ["cache"], "type": "string", "x-zirbana": { "uncalled": "Request" } } }), &json!([]), &json!({})),
    ("backend", "part", Fault::Uncalled),
)]
fn misplaced_field_is_refused_naming_builder_and_field(#[case] description: Value, #[case] refusal: (&str, &str, Fault), #[values(TYPESCRIPT, PYTHON)] runner: Runner) {
    assert_matches!(
        (runner.generate)(&description),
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
fn builder_of_a_shape_that_is_neither_a_record_nor_a_word_is_refused_by_its_name(#[case] restart: Value, #[values(TYPESCRIPT, PYTHON)] runner: Runner) {
    let description = rooted(&json!({ "backend": { "description": "Name.", "type": "string" } }), &json!(["backend"]), &json!({ "Restart": restart }));
    assert_matches!(
        (runner.generate)(&description),
        Err(CodegenError::Unbuilt { builder, fault: Unbuilt::Shape }) if builder == "restart",
        "the builder of a shape that makes no record and no word, and that fault"
    );
}

#[rstest]
fn kind_no_builder_makes_is_refused_by_its_kind(#[values(TYPESCRIPT, PYTHON)] runner: Runner) {
    let description = rooted(
        &json!({ "on": { "$ref": "#/$defs/Id_machine", "description": "Machine it lands on." } }),
        &json!([]),
        &json!({
            "Id_machine": { "description": "Identity.", "type": "string", "x-zirbana": { "kind": "machine" } },
        }),
    );
    assert_matches!((runner.generate)(&description), Err(CodegenError::Kind { kind }) if kind == "machine", "the kind the description declares, which no builder makes");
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
    &["x-zirbana", "builder", "namespace"],
)]
#[case::role_no_generator_reads(rooted(&json!({ "schema": { "description": "Release.", "type": "string", "x-zirbana": "default" } }), &json!([]), &json!({})), &["properties", "schema", "x-zirbana"])]
#[case::field_of_no_type(rooted(&json!({ "backend": { "description": "Name." } }), &json!(["backend"]), &json!({})), &["properties", "backend"])]
#[case::named_shape_of_no_type(rooted(&json!({}), &json!([]), &json!({ "Server": { "description": "One server.", "properties": {} } })), &["$defs", "Server"])]
#[case::type_no_generator_reads(rooted(&json!({ "backend": { "description": "Name.", "type": "number" } }), &json!(["backend"]), &json!({})), &["properties", "backend", "type"])]
#[case::two_types_neither_null(rooted(&json!({ "both": { "description": "Two types.", "type": ["string", "integer"] } }), &json!([]), &json!({})), &["properties", "both"])]
#[case::reference_outside_the_description(
    rooted(&json!({ "server": { "$ref": "#/definitions/Server", "description": "One server." } }), &json!([]), &json!({ "Server": { "type": "object", "properties": {} } })),
    &["properties", "server"],
)]
#[case::list_of_no_item(rooted(&json!({ "list": { "description": "Items.", "type": "array" } }), &json!([]), &json!({})), &["properties", "list"])]
#[case::list_of_at_least_two(
    rooted(&json!({ "pair": { "description": "Two names.", "type": "array", "items": { "type": "string" }, "minItems": 2 } }), &json!([]), &json!({})),
    &["properties", "pair"],
)]
#[case::object_of_no_field_and_no_value(rooted(&json!({ "bare": { "description": "Anything.", "type": "object" } }), &json!([]), &json!({})), &["properties", "bare"])]
#[case::open_record(
    rooted(&json!({ "open": { "description": "Any key.", "type": "object", "properties": { "name": { "type": "string" } }, "additionalProperties": true } }), &json!([]), &json!({})),
    &["properties", "open"],
)]
#[case::closed_object_of_no_field(rooted(&json!({ "closed": { "type": "object", "additionalProperties": false } }), &json!([]), &json!({})), &["properties", "closed"])]
#[case::union_of_null_alone(rooted(&json!({ "empty": { "anyOf": [{ "type": "null" }] } }), &json!([]), &json!({})), &["properties", "empty"])]
#[case::record_with_values_beside_its_fields(
    rooted(&json!({ "mixed": { "description": "Both.", "type": "object", "properties": { "name": { "type": "string" } }, "additionalProperties": { "type": "string" } } }), &json!([]), &json!({})),
    &["properties", "mixed"],
)]
#[case::word_holding_a_control_character(rooted(&json!({ "mode": { "const": "a\u{12}b", "type": "string" } }), &json!([]), &json!({})), &["properties", "mode"])]
#[case::word_of_a_set_holding_a_control_character(rooted(&json!({ "mode": { "enum": ["plain", "a\u{11}b"], "type": "string" } }), &json!([]), &json!({})), &["properties", "mode"])]
#[case::key_holding_a_control_character(
    rooted(&json!({ "record": { "type": "object", "properties": { "a\u{12}b": { "type": "string" } } } }), &json!([]), &json!({})),
    &["properties", "record"],
)]
#[case::kind_holding_a_control_character(rooted(&json!({}), &json!([]), &json!({ "Id_box": { "type": "string", "x-zirbana": { "kind": "b\u{12}x" } } })), &["$defs", "Id_box"])]
fn shape_no_generator_reads_is_refused_at_its_path(#[case] description: Value, #[case] path: &[&str], #[values(TYPESCRIPT, PYTHON)] runner: Runner) {
    assert_matches!(
        (runner.generate)(&description),
        Err(CodegenError::Shape { source }) if source.path().iter().map(ToString::to_string).eq(path.iter().copied()),
        "the path of the key or shape no generator reads, key by key"
    );
}
