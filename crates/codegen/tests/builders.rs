//! The builder generators of every language, read through what a writer meets: one description per capability and one row per language holding the calls a
//! writer writes there. Each module passes its language's checker beside those calls, refuses what the shapes refuse, and prints the one document the
//! description states, in Node for TypeScript and through the kernel's `stated` for Python. Each refusal of a description names its builder and field, its kind,
//! or its path, through the one reader both generators call first, and a test of one language states what that language alone shows a writer.

use core::assert_matches;
use core::num::ParseIntError;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

use proptest::prelude::{prop_assert_eq, proptest};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_codegen::{CodegenError, Fault, Named, Unbuilt, Unmade, python, typescript};

/// A language's generator, with what checks a writer's calls against its modules and runs them: a program, run in the folder of its declaring package, and its
/// arguments, the last a loader taking the calls, the wrong calls, then the path and the text of each module, and the text its checker prints before the line
/// of each refusal of the wrong calls.
#[derive(Clone, Copy)]
struct Runner {
    generate: fn(&Value) -> Result<Vec<(PathBuf, String)>, CodegenError>,
    program: &'static str,
    arguments: &'static [&'static str],
    package: &'static str,
    marker: &'static str,
}

/// TypeScript: `tsc` under the package's own compiler options, strict and with `exactOptionalPropertyTypes`, over the modules, the package's manifest and
/// kernel, the calls, and the wrong calls, then Node, which prints the `document` the calls export.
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
const [calls, wrong, ...files] = process.argv.slice(1);
const folder = mkdtempSync(join(tmpdir(), "zirbana-"));
const compilerOptions = {
    noEmit: true, strict: true, exactOptionalPropertyTypes: true, module: "nodenext", resolveJsonModule: true, rewriteRelativeImportExtensions: true,
    erasableSyntaxOnly: true, verbatimModuleSyntax: true, noFallthroughCasesInSwitch: true, noImplicitOverride: true, noPropertyAccessFromIndexSignature: true,
};
try {
    const written = files.flatMap((name, index) => (index % 2 ? [] : [[name, files[index + 1]]]));
    for (const [name, source] of [...written, ["src/calls.ts", calls], ["src/wrong.ts", wrong], ["tsconfig.json", JSON.stringify({ compilerOptions, include: ["src"] })]]) {
        mkdirSync(dirname(join(folder, name)), { recursive: true });
        writeFileSync(join(folder, name), source);
    }
    for (const name of ["package.json", "src/kernel.ts"]) cpSync(name, join(folder, name));
    let refused = "";
    try { execFileSync("../../../node_modules/.bin/tsc", ["--project", folder], { encoding: "utf8" }); } catch (error) { if (typeof error.status !== "number") throw error; refused = error.stdout; }
    process.stderr.write(refused);
    process.stdout.write(JSON.stringify((await import(pathToFileURL(join(folder, "src/calls.ts")).href)).document));
    process.exitCode = refused ? 2 : 0;
} finally {
    rmSync(folder, { recursive: true, force: true });
}
"#,
    ],
    package: concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/javascript/zirbana"),
    marker: "src/wrong.ts(",
};

/// Python: `ty` over the private `_generated` package, a copy of the kernel, the calls, and the wrong calls, which read the package as `g`, in the package's
/// environment, then Python, which prints the `document` the calls bind as the kernel's `stated` holds it.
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
    check, wrong = ("import zirbana._generated as g" + calls for calls in sys.argv[1:3])
    settings = '[environment]\nroot = ["python"]\npython-version = "3.15"\n'
    for name, source in [*zip(sys.argv[3::2], sys.argv[4::2]), ("python/zirbana/__init__.py", ""), ("check.py", check), ("wrong.py", wrong), ("ty.toml", settings)]:
        path = pathlib.Path(root, name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source)
    shutil.copy("python/zirbana/_kernel.py", pathlib.Path(root, "python/zirbana/_kernel.py"))
    command = (sys.executable, "-m", "ty", "check", "--error-on-warning", "--output-format", "concise", "python", "check.py", "wrong.py")
    checked = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
    print(checked.stdout, end="", file=sys.stderr)
    sys.path.insert(0, str(pathlib.Path(root, "python")))
    from zirbana._kernel import stated
    namespace = {}
    exec(compile(check, "check.py", "exec"), namespace)
    print(json.dumps(stated(namespace["document"])), end="")
    sys.exit(2 if checked.returncode else 0)
"#,
    ],
    package: concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/python/zirbana"),
    marker: "wrong.py:",
};

/// What keeps a writer's calls from printing a document and the refusals of the wrong calls: the generator's refusal, the loader failing to start, the document
/// it prints, a line number of a refusal, or what the loader printed where a checker refuses a generated module or the calls, or the calls fail as they run.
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

/// Writes the modules `runner` generates of `description` beside a copy of its package's kernel, checks `calls` and `wrong` with them in one run of the checker,
/// and runs `calls`, in a folder the loader removes after: the `document` the calls bind, printed as a definition prints it, and the line of `wrong` of each
/// refusal of the checker, which refuses nothing else.
fn ran(runner: Runner, description: &Value, calls: &str, wrong: &str) -> Result<(Value, Vec<u32>), Unran> {
    let modules = (runner.generate)(description)?;
    let files = modules.iter().flat_map(|(path, source)| [path.as_os_str(), OsStr::new(source)]);
    let output = Command::new(runner.program).current_dir(runner.package).args(runner.arguments).args([calls, wrong]).args(files).output()?;
    let refused = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|line| line.contains(": error") || line.contains(": warning"))
        .map(|line| match line.split_once(runner.marker) {
            Some((_, at)) => at.split_once(|character: char| !character.is_ascii_digit()).map_or(at, |(digits, _)| digits).parse().map_err(Unran::from),
            None => Err(Unran::Failed(output.clone())),
        })
        .collect::<Result<BTreeSet<u32>, _>>()?;
    match (output.status.code(), refused.is_empty()) {
        (Some(0), true) | (Some(2), false) => Ok((serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&output.stdout))?, refused.into_iter().collect())),
        (Some(_) | None, _) => Err(Unran::Failed(output)),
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
#[case::typescript(TYPESCRIPT, "//", ["src/generated/zirbana.ts", "src/generated/zirbana/google.ts"], r#"
import { backend, zone } from "./generated/zirbana.ts";
import { google } from "./generated/zirbana/google.ts";
const servers = [google.server("e2-small", "us-east1", { zone: zone("example.com") }), google.server("e2-medium", "europe-west1", { labels: { tier: "web" }, version: "2" })];
export const document = backend("studio", { machines: servers });
"#, r#"
import { backend } from "./generated/zirbana.ts";
import { google } from "./generated/zirbana/google.ts";
google.server("e2-small", { region: "us-east1" });
backend({ backend: "studio" });
"#, &[4, 5])]
#[case::python(PYTHON, "#", ["python/zirbana/_generated/__init__.py", "python/zirbana/_generated/google.py"], r#"
assert "google" in g.__all__, g.__all__
servers = [g.google.server("e2-small", "us-east1", zone=g.zone("example.com")), g.google.server("e2-medium", "europe-west1", labels={"tier": "web"}, version="2")]
document = g.backend("studio", machines=servers)
"#, r#"
g.google.server("e2-small", region="us-east1")
g.backend(backend="studio")
"#, &[2, 3])]
fn each_module_holds_its_builders_and_takes_arguments_in_call_order(
    #[case] runner: Runner,
    #[case] comment: &str,
    #[case] paths: [&str; 2],
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Unran> {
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
                    "labels": { "type": "object", "additionalProperties": { "type": "string" } },
                    "region": { "type": "string" },
                    "release": { "type": "string", "x-zirbana": { "fill": "version" } },
                    "size": { "type": "string" },
                    "version": { "type": "string" },
                    "zone": { "$ref": "#/$defs/Id_zone" },
                },
                "required": ["region", "release", "size"],
                "x-zirbana": { "builder": { "name": "server", "module": "zirbana/google", "positional": ["size", "region"] } },
            },
            "Zone": {
                "type": "object",
                "properties": { "domain": { "$ref": "#/$defs/Id_zone", "x-zirbana": "identity" } },
                "required": ["domain"],
                "x-zirbana": { "builder": { "name": "zone", "module": "zirbana", "positional": ["domain"] } },
            },
        },
    });
    let built = (runner.generate)(&description)?.into_iter().map(|(path, source)| (path, source.starts_with(comment))).collect::<Vec<_>>();
    assert_eq!(built, paths.map(|path| (PathBuf::from(path), true)), "a file per module, a vendor's one below the root's, each opening with a comment");
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!({
                "backend": "studio",
                "schema": RELEASE,
                "machines": [
                    { "size": "e2-small", "region": "us-east1", "release": RELEASE, "zone": "zone:example.com" },
                    { "size": "e2-medium", "region": "europe-west1", "release": RELEASE, "labels": { "tier": "web" }, "version": "2" },
                ],
            }),
            refused.to_vec()
        ),
        "each argument at its position in call order, each option a key and one not passed left out, the kernel's release filled, which a field named \
         `version` hides not, and a zone printed as its identity, and of the wrong calls, a field taken by position passed as an option, each refused"
    );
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
fn builder_takes_the_name_of_its_identity_and_a_reference_takes_the_thing_it_refers_to(#[case] runner: Runner, #[case] calls: &str, #[case] wrong: &str, #[case] refused: &[u32]) -> Result<(), Unran> {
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
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                { "id": "container:search", "hosts": ["host:box"], "image": "<image>", "on": "host:box" },
                { "id": "daemon:first", "command": ["first"], "peers": ["container:search"] },
                { "id": "daemon:sync", "command": ["sync"], "peers": ["container:search"], "after": ["daemon:first"], "spares": ["host:box"], "watch": "container:search" },
            ]),
            refused.to_vec()
        ),
        "an identity printed `<kind>:<name>`, and each thing a field refers to, alone, in a list, or in a list of at least one, printed as its identity field, and of the wrong calls, \
         an identity as text where its thing is wanted, a thing of another kind, and text where a document holds an identity of its kind, each refused, and in \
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
export const document = [route(site), route(site, docs, "edge"), route(site, undefined, undefined, { note: "n" }), spread([]), spread([site], [docs])];
"#
)]
#[case::python(
    PYTHON,
    r#"
site, docs = g.zone("example.com"), g.zone("example.org")
document = [g.route(site), g.route(site, docs, "edge"), g.route(site, note="n"), g.spread([]), g.spread([site], [docs])]
"#
)]
fn positional_reference_takes_the_thing_and_an_optional_positional_may_be_left_out(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Unran> {
    let zone = json!({ "$ref": "#/$defs/Id_zone" });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Id_zone": { "type": "string", "x-zirbana": { "kind": "zone" } },
            "Route": {
                "type": "object",
                "properties": { "fallback": zone, "label": { "type": "string" }, "note": { "type": "string" }, "release": { "type": "string", "x-zirbana": { "fill": "version" } }, "zone": zone },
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
        ran(runner, &description, calls, "")?,
        (
            json!([
                { "zone": "zone:example.com", "release": RELEASE },
                { "zone": "zone:example.com", "fallback": "zone:example.org", "label": "edge", "release": RELEASE },
                { "zone": "zone:example.com", "note": "n", "release": RELEASE },
                { "zones": [] },
                { "zones": ["zone:example.com"], "spares": ["zone:example.org"] },
            ]),
            Vec::new()
        ),
        "a thing taken by position, alone, in a list, or in a list of at least one, printed as its identity, each optional one left out, in TypeScript as \
         `undefined` before an option, and the release filled after"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { activity, ephemeral, expiring, file, node, pair, stop, wrap, type Lifetime } from "./generated/zirbana.ts";
const time: string = expiring("2d").expiring.time;
const stable: Lifetime = "stable";
export const document = [
    node("./apps/docs"), pair({ pair: { host: "db" } }), wrap({ package: { folder: "./sql" } }), file("./bin/sync"),
    ephemeral(), expiring(time), expiring("2d", { renew: activity() }), stable, stop("TERM"),
];
"#, r#"
import { expiring, type Lifetime } from "./generated/zirbana.ts";
expiring("2d", { renew: "traffic" });
const lifetime: Lifetime = "forever";
"#, &[3, 4])]
#[case::python(PYTHON, r#"
time: str = g.expiring("2d")["expiring"]["time"]
stable: g.Lifetime = "stable"
document = [
    g.node("./apps/docs"), g.pair(pair={"host": "db"}), g.wrap(package={"folder": "./sql"}), g.file("./bin/sync"),
    g.ephemeral(), g.expiring(time), g.expiring("2d", renew=g.activity()), stable, g.stop("TERM"),
]
"#, r#"
g.expiring("2d", renew="traffic")
lifetime: g.Lifetime = "forever"
"#, &[2, 3])]
fn form_of_a_union_is_tagged_by_its_key_and_a_record_that_is_no_form_never_is(#[case] runner: Runner, #[case] calls: &str, #[case] wrong: &str, #[case] refused: &[u32]) -> Result<(), Unran> {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Action": { "oneOf": [{ "type": "object", "properties": { "stop": { "$ref": "#/$defs/Signal" } }, "required": ["stop"], "x-zirbana": built("stop", json!(["stop"])) }] },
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
            "Signal": { "enum": ["HUP", "TERM"], "type": "string" },
            "Wrap": { "type": "object", "properties": { "package": { "$ref": "#/$defs/Package" } }, "x-zirbana": built("wrap", json!([])) },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                { "node": { "folder": "./apps/docs" } },
                { "pair": { "host": "db" } },
                { "package": { "folder": "./sql" } },
                { "file": "./bin/sync" },
                "ephemeral",
                { "expiring": { "time": "2d" } },
                { "expiring": { "time": "2d", "renew": "activity" } },
                "stable",
                { "stop": "TERM" },
            ]),
            refused.to_vec()
        ),
        "a form whose one key holds a record, named or in place, tagged by it and typed as that form, a record of one record field and a form of one plain field \
         left as they are, a form with no field its word, a word no builder makes stated as text, and a form whose one key names a closed set of words taking \
         that word by position, untagged, and of the wrong calls, a word outside its set, each refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend, type Nothing } from "./generated/zirbana.ts";
const nothing: Nothing = null;
export const document = [backend({ keep: { attempts: "unlimited", cpus: 2, pids: 64, public: false, signal: "TERM" } }), backend({ keep: { attempts: 3 } }), backend()];
"#, r#"
import { backend } from "./generated/zirbana.ts";
backend({ keep: { signal: "KILL" } });
backend({ keep: { cpus: "2" } });
backend({ keep: { attempts: "always" } });
backend({ keep: { restart: "never" } });
backend({ keep: { public: "false" } });
"#, &[3, 4, 5, 6, 7])]
#[case::python(PYTHON, r#"
nothing: g.Nothing = None
document = [g.backend(keep={"attempts": "unlimited", "cpus": 2, "pids": 64, "public": False, "signal": "TERM"}), g.backend(keep={"attempts": 3}), g.backend()]
"#, r#"
g.backend(keep={"signal": "KILL"})
g.backend(keep={"cpus": "2"})
g.backend(keep={"attempts": "always"})
g.backend(keep={"restart": "never"})
g.backend(keep={"public": "false"})
"#, &[2, 3, 4, 5, 6])]
fn closed_words_counts_and_records_with_no_builder_are_checked_where_a_writer_states_them(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Unran> {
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
                    "public": { "type": "boolean" },
                    "signal": { "anyOf": [{ "type": "null" }, { "$ref": "#/$defs/Signal" }] },
                },
            },
            "Nothing": { "type": "null" },
            "Signal": { "enum": ["HUP", "TERM"], "type": "string" },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (json!([{ "keep": { "attempts": "unlimited", "cpus": 2, "pids": 64, "public": false, "signal": "TERM" } }, { "keep": { "attempts": 3 } }, {}]), refused.to_vec()),
        "a record with no builder stated in place, each word, count, and truth it holds, `null` leaving each field optional wherever it is listed, and `null` its own shape, and of the wrong calls, \
         a word outside its set, text for a count, a key no field holds, and text for a truth, each refused"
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
fn builder_of_a_word_and_a_record_of_one_tag_returns_the_word_where_its_one_argument_is_absent(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Unran> {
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
        ran(runner, &description, calls, "")?,
        (json!([{ "store": "cloudflare.r2" }, { "store": { "cloudflare.r2": { "bucket": "state" } } }, { "store": { "cloudflare.r2": { "bucket": "" } } }, { "store": "cloudflare.d1" }]), Vec::new()),
        "one builder `r2` returning its word with no bucket and its tag holding any bucket given, an empty one included, and `cloudflare.d1`, another word of the \
         union, stated as text"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend, queue, type Queue } from "./generated/zirbana.ts";
const uploads = queue("uploads", { retention: "7d" });
const mail: { readonly queue: Queue } = queue({ retention: "1d" });
export const document = backend({ needs: { jobs: queue(), mail, thumbs: queue("thumbs"), uploads, empty: queue({}) } });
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
mail: g.RequestQueue = g.queue(retention="1d")
document = g.backend(needs={"jobs": g.queue(), "mail": mail, "thumbs": g.queue("thumbs"), "uploads": uploads, "empty": g.queue(retention=None)})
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
) -> Result<(), Unran> {
    let description = rooted(
        &json!({ "needs": { "type": ["object", "null"], "additionalProperties": { "$ref": "#/$defs/Request" } } }),
        &json!([]),
        &json!({
            "Queue": { "type": "object", "properties": { "name": { "type": ["string", "null"] }, "retention": { "type": "string" } } },
            "Request": {
                "oneOf": [
                    {
                        "description": "A queue.",
                        "type": "object",
                        "properties": { "queue": { "$ref": "#/$defs/Queue" } },
                        "required": ["queue"],
                        "x-zirbana": { "builder": { "name": "queue", "module": "zirbana", "positional": ["name"] } },
                    },
                    { "const": "queue", "description": "A queue its app alone holds.", "type": "string" },
                ],
            },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!({
                "needs": {
                    "jobs": "queue",
                    "mail": { "queue": { "retention": "1d" } },
                    "thumbs": { "queue": { "name": "thumbs" } },
                    "uploads": { "queue": { "name": "uploads", "retention": "7d" } },
                    "empty": "queue",
                },
            }),
            refused.to_vec()
        ),
        "decisions [182] and [340]: the word with no argument and no option, the record holding the name, the options, or both, typed as that record where an \
         option is passed alone, and in Python each overload with its form's doc, and of the wrong calls, the argument as an option, an option by position, and an option of another type, each refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { bucket, cache, instance, postgres } from "./generated/zirbana.ts";
import { google } from "./generated/zirbana/google.ts";
export const document = [instance(postgres, "main"), instance(cache, "sessions", { spare: postgres }), instance(bucket, "files"), google.rack(cache)];
"#, r#"
import { instance, postgres, queue } from "./generated/zirbana.ts";
instance(queue, "jobs");
instance("postgres", "main");
instance(postgres(), "main");
"#, &[3, 4, 5])]
#[case::python(PYTHON, r#"
document = [g.instance(g.postgres, "main"), g.instance(g.cache, "sessions", spare=g.postgres), g.instance(g.bucket, "files"), g.google.rack(g.cache)]
"#, r#"
g.instance(g.queue, "jobs")
g.instance("postgres", "main")
g.instance(g.postgres(), "main")
"#, &[2, 3, 4])]
fn builder_passed_uncalled_where_a_field_takes_the_word_it_tags_prints_that_word(#[case] runner: Runner, #[case] calls: &str, #[case] wrong: &str, #[case] refused: &[u32]) -> Result<(), Unran> {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Id_instance": { "type": "string", "x-zirbana": { "kind": "instance" } },
            "Instance": {
                "type": "object",
                "properties": {
                    "id": { "$ref": "#/$defs/Id_instance", "x-zirbana": "identity" },
                    "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } },
                    "spare": { "anyOf": [{ "$ref": "#/$defs/Part" }, { "type": "null" }], "x-zirbana": { "uncalled": "Request" } },
                },
                "required": ["id", "part"],
                "x-zirbana": built("instance", json!(["part", "id"])),
            },
            "Part": { "enum": ["postgres", "bucket", "cache"], "type": "string" },
            "Rack": {
                "type": "object",
                "properties": { "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } } },
                "required": ["part"],
                "x-zirbana": { "builder": { "name": "rack", "module": "zirbana/google", "positional": ["part"] } },
            },
            "Request": {
                "oneOf": [
                    { "type": "object", "properties": { "postgres": { "type": "object", "properties": {} } }, "required": ["postgres"], "x-zirbana": built("postgres", json!([])) },
                    { "const": "bucket", "type": "string", "x-zirbana": built("bucket", json!([])) },
                    { "const": "cache", "type": "string", "x-zirbana": built("cache", json!([])) },
                    { "const": "queue", "type": "string", "x-zirbana": built("queue", json!([])) },
                ],
            },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                { "part": "postgres", "id": "instance:main" },
                { "part": "cache", "id": "instance:sessions", "spare": "postgres" },
                { "part": "bucket", "id": "instance:files" },
                { "part": "cache" },
            ]),
            refused.to_vec()
        ),
        "decision [173]: each request builder passed uncalled, printed as the word its form is tagged by, an optional one left out where absent, and a vendor's \
         builder taking the root's builders, and of the wrong calls, a builder of a word the field does not hold, the word as text, and the builder called, each refused"
    );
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
) -> Result<(), Unran> {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "App": { "type": "object", "properties": { "id": { "$ref": "#/$defs/Id_app", "x-zirbana": "identity" } }, "required": ["id"], "x-zirbana": built("app", json!(["id"])) },
            "Id_app": { "type": "string", "x-zirbana": { "kind": "app" } },
            "Instance": {
                "type": "object",
                "properties": {
                    "serves": {
                        "type": ["array", "null"],
                        "items": { "anyOf": [{ "type": "object", "properties": { "queue": { "$ref": "#/$defs/Queue" } }, "required": ["queue"] }, { "$ref": "#/$defs/Id_app" }] },
                        "minItems": 1,
                    },
                },
                "x-zirbana": built("instance", json!([])),
            },
            "Queue": { "type": "object", "properties": { "name": { "type": ["string", "null"] }, "retention": { "type": "string" } } },
            "Request": {
                "oneOf": [
                    { "type": "object", "properties": { "postgres": { "type": "object", "properties": {} } }, "required": ["postgres"], "x-zirbana": built("postgres", json!([])) },
                    { "type": "object", "properties": { "queue": { "$ref": "#/$defs/Queue" } }, "required": ["queue"], "x-zirbana": built("queue", json!(["name"])) },
                ],
            },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (json!([{ "serves": ["app:resize", { "queue": { "name": "uploads", "retention": "7d" } }] }, { "serves": [{ "queue": { "name": "thumbs" } }] }, {}]), refused.to_vec()),
        "decision [153]: an app printed as its identity and a named queue as `needs` prints it, each passed by value, and of the wrong calls, \
         a request of another form and an app's identity as text, each refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend, type Form, type Machine } from "./generated/zirbana.ts";
import { backblaze } from "./generated/zirbana/backblaze.ts";
import { cloudflare, type Zone } from "./generated/zirbana/cloudflare.ts";
import { digitalocean } from "./generated/zirbana/digitalocean.ts";
import { google } from "./generated/zirbana/google.ts";
const forms: ReadonlyArray<Form> = [backblaze.b2(), cloudflare.r2()];
const zone: Zone = cloudflare.zone();
const machines: ReadonlyArray<Machine> = [google.server("edge", { size: "e2-small", disk: digitalocean.disk(10) }), digitalocean.droplet("jobs", { plan: "s-1vcpu", disk: google.disk(20) })];
export const document = [backend({ forms, zone }), ...machines];
"#, "import { type Form } from \"./generated/zirbana/backblaze.ts\";\nconst form: Form = \"backblaze.b2\";\n", &[1])]
#[case::python(PYTHON, r#"
from typing import get_type_hints
assert [get_type_hints(g.google.server)["disk"], get_type_hints(g.digitalocean.droplet)["disk"]] == [g.digitalocean.Volume | None, g.google.Disk | None]
forms: list[g.Form] = [g.backblaze.b2(), g.cloudflare.r2()]
zone: g.cloudflare.Zone = g.cloudflare.zone()
machines: list[g.Machine] = [g.google.server("edge", size="e2-small", disk=g.digitalocean.disk(10)), g.digitalocean.droplet("jobs", plan="s-1vcpu", disk=g.google.disk(20))]
document = [g.backend(forms=forms, zone=zone), *machines]
"#, "\nmachine: g.google.Machine = g.google.server(\"edge\", size=\"e2-small\")\n", &[2])]
fn union_built_in_two_vendor_modules_sits_in_the_root_module_and_one_vendor_holds_its_own(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Unran> {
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
            "Disk": disk("size", "zirbana/google"),
            "Form": { "oneOf": [word("backblaze.b2", "b2", "zirbana/backblaze"), word("cloudflare.r2", "r2", "zirbana/cloudflare")] },
            "Id_machine": { "type": "string", "x-zirbana": { "kind": "machine" } },
            "Machine": { "oneOf": [form("size", "Volume", "server", "zirbana/google"), form("plan", "Disk", "droplet", "zirbana/digitalocean")] },
            "Volume": disk("gigabytes", "zirbana/digitalocean"),
            "Zone": { "oneOf": [word("cloudflare.zone", "zone", "zirbana/cloudflare")] },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                { "forms": ["backblaze.b2", "cloudflare.r2"], "zone": "cloudflare.zone" },
                { "id": "machine:edge", "size": "e2-small", "disk": { "gigabytes": 10 } },
                { "id": "machine:jobs", "plan": "s-1vcpu", "disk": { "size": 20 } },
            ]),
            refused.to_vec()
        ),
        "a union two vendors build exported by the root, one vendor alone builds exported by that vendor, and two vendor modules that read each other, \
         each builder returning its form, and of the wrong calls, the union two vendors build, read off one vendor's module, refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, [
    "readonly attempts?: Attempts | string;",
    "readonly location?: Location | (string & {});",
    "readonly region?: \"us-east1\" | \"asia-east1\" | (string & {});",
    "readonly size?: \"e2-small\" | \"e2-medium\" | (string & {});",
    "readonly structure?: string | Folder;",
], r#"
import { backend } from "./generated/zirbana.ts";
export const document = backend({ attempts: 3, location: "europe-west1", region: "us-east1", size: "e2-standard-4", structure: { folder: "./sql" } });
"#)]
#[case::python(PYTHON, [
    "attempts: NotRequired[Attempts | str | None]",
    "location: NotRequired[Location | str | None]",
    "region: NotRequired[Literal[\"us-east1\", \"asia-east1\"] | str | None]",
    "size: NotRequired[Literal[\"e2-small\", \"e2-medium\"] | str | None]",
    "structure: NotRequired[str | Folder | None]",
], r#"
document = g.backend(attempts=3, location="europe-west1", region="us-east1", size="e2-standard-4", structure={"folder": "./sql"})
"#)]
fn known_names_beside_any_text_keep_their_completion(#[case] runner: Runner, #[case] declared: [&str; 5], #[case] calls: &str) -> Result<(), Unran> {
    let description = rooted(
        &json!({
            "attempts": { "anyOf": [{ "$ref": "#/$defs/Attempts" }, { "type": "string" }] },
            "location": { "anyOf": [{ "$ref": "#/$defs/Location" }, { "type": "string" }] },
            "region": { "anyOf": [{ "enum": ["us-east1", "asia-east1"], "type": "string" }, { "type": "string" }] },
            "size": { "anyOf": [{ "const": "e2-small", "type": "string" }, { "const": "e2-medium", "type": "string" }, { "type": "string" }] },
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
        ran(runner, &description, calls, "")?,
        (json!({ "attempts": 3, "location": "europe-west1", "region": "us-east1", "size": "e2-standard-4", "structure": { "folder": "./sql" } }), Vec::new()),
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
document = [
    g.instance([g.app("front"), "bucket", {"queue": "send"}], {"queue": "jobs"},
        maybe=["bucket", g.app("maybe")], queues=[{"queue": "mail"}, g.app("mailer")], reserve=[{"queue": "spill"}, g.app("reserve")], spare=g.app("spare"),
    ),
    g.instance([{"queue": "only"}], g.app("target"), queues=[], spare="bucket"),
    g.instance([g.app("ro")], "bucket", queues=[]),
]
"#
)]
fn reference_in_a_union_takes_the_thing_and_prints_its_identity_beside_other_values_printed_whole(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Unran> {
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
        ran(runner, &description, calls, "")?,
        (
            json!([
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
            ]),
            Vec::new()
        ),
        "each app printed as its identity field, whatever it is named, each request as given, in every placement, and each option left out absent"
    );
    Ok(())
}

/// TypeScript alone, whose doc comment `*/` ends: a doc of that text, of one line or of many, stays inside its comment.
#[test]
fn doc_text_stays_inside_its_comment_on_every_line() -> Result<(), Unran> {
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
    assert_eq!(ran(TYPESCRIPT, &description, calls, "")?, (json!({ "backend": "tools" }), Vec::new()), "the module parses with every comment closed where it should be");
    Ok(())
}

proptest! {
    /// TypeScript alone: each comment ends where the generator ends it, a field's doc of any text, `*/` and line breaks included, closing the field's comment and
    /// the builder's alone.
    #[test]
    fn doc_of_any_text_closes_only_the_comments_the_generator_writes(text in "[a-z */\\\\\n\r]{1,40}") {
        let description = rooted(&json!({ "backend": { "description": text, "type": "string" } }), &json!(["backend"]), &json!({}));
        let built = typescript::builders::modules(&description)?;
        prop_assert_eq!(built.iter().map(|(_, module)| module.matches("*/").count()).collect::<Vec<_>>(), [3], "one module, holding the root's comment, the field's, and the builder's");
    }
}

/// Python alone, whose docstring a quote or a backslash would end or escape and which lists each argument under `Args:`: a doc of that text, of one line or of
/// many, stays inside its docstring, and a builder of no doc keeps that list.
#[test]
fn doc_text_stays_inside_its_docstring_on_every_line() -> Result<(), Unran> {
    let description = json!({
        "title": "Document",
        "description": "Backend \"tools\", ending in \\",
        "type": "object",
        "properties": { "backend": { "description": "Name, in \"\"\"quotes\"\"\", ending in \\\nUnique per account.", "type": "string" } },
        "required": ["backend"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["backend"] } },
        "$defs": {
            "Bare": {
                "type": "object",
                "properties": { "name": { "description": "Name.", "type": "string" } },
                "required": ["name"],
                "x-zirbana": { "builder": { "name": "bare", "module": "zirbana", "positional": ["name"] } },
            },
            "Blank": { "description": "", "type": "object", "properties": {} },
            "Empty": { "description": "No fields.", "type": "object", "properties": {} },
        },
    });
    let calls = r#"
import inspect
assert g.Document.__doc__ == 'Backend "tools", ending in \\', g.Document.__doc__
assert g.backend.__doc__ == 'Backend "tools", ending in \\\n\nArgs:\n    backend: Name, in """quotes""", ending in \\\n        Unique per account.\n', g.backend.__doc__
assert g.Empty.__doc__ == "No fields.", g.Empty.__doc__
assert g.Blank.__doc__ is None, g.Blank.__doc__
assert inspect.getdoc(g.bare) == "Args:\n    name: Name.", g.bare.__doc__
document = g.backend("tools")
"#;
    assert_eq!(
        ran(PYTHON, &description, calls, "")?,
        (json!({ "backend": "tools" }), Vec::new()),
        "each quote and backslash of a doc kept in its docstring, of one line or of many, each line of a parameter's doc a line of its entry under `Args`, \
         a record of no field holding its doc alone, or nothing where its doc holds no text, and a builder of no doc each argument indented under `Args:` as \
         Python reads the docstring, with no line of doc above it"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, ["src/generated/zirbana.ts", "src/generated/zirbana/cloud/digitalocean.ts", "src/generated/zirbana/cloud/google.ts"], r#"
import { backend } from "./generated/zirbana.ts";
import { digitalocean } from "./generated/zirbana/cloud/digitalocean.ts";
import { google } from "./generated/zirbana/cloud/google.ts";
export const document = [backend({ app: google.webApp("docs"), machine: google.server("e2-small") }), backend({ machine: digitalocean.droplet("s-1vcpu", { app: google.webApp("api") }) })];
"#)]
#[case::python(PYTHON, ["python/zirbana/_generated/__init__.py", "python/zirbana/_generated/cloud/digitalocean.py", "python/zirbana/_generated/cloud/google.py"], r#"
from zirbana._generated.cloud import digitalocean, google
identity: google.WebAppId = google.web_app("docs")["id"]
document = [g.backend(app=google.web_app("docs"), machine=google.server("e2-small")), g.backend(machine=digitalocean.droplet("s-1vcpu", app=google.web_app("api")))]
"#)]
fn vendor_modules_two_levels_down_read_the_kernel_and_each_other_and_the_root_reads_them(#[case] runner: Runner, #[case] paths: [&str; 3], #[case] calls: &str) -> Result<(), Unran> {
    let form = |field: &str, name: &str, module: &str| {
        json!({
            "type": "object",
            "properties": { "app": { "$ref": "#/$defs/Id_web_app" }, field: { "type": "string" }, "release": { "type": "string", "x-zirbana": { "fill": "version" } } },
            "required": [field, "release"],
            "x-zirbana": { "builder": { "name": name, "module": module, "positional": [field] } },
        })
    };
    let description = rooted(
        &json!({ "app": { "$ref": "#/$defs/Id_web_app" }, "machine": { "$ref": "#/$defs/Machine" } }),
        &json!([]),
        &json!({
            "Id_web_app": { "type": "string", "x-zirbana": { "kind": "web-app" } },
            "Machine": { "oneOf": [form("size", "server", "zirbana/cloud/google"), form("plan", "droplet", "zirbana/cloud/digitalocean")] },
            "WebApp": {
                "type": "object",
                "properties": { "id": { "$ref": "#/$defs/Id_web_app", "x-zirbana": "identity" } },
                "required": ["id"],
                "x-zirbana": { "builder": { "name": "webApp", "module": "zirbana/cloud/google", "positional": ["id"] } },
            },
        }),
    );
    let built = (runner.generate)(&description)?.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    assert_eq!(built, paths.map(PathBuf::from), "a vendor two levels down, two folders down");
    assert_eq!(
        ran(runner, &description, calls, "")?,
        (json!([{ "app": "web-app:docs", "machine": { "size": "e2-small", "release": RELEASE } }, { "machine": { "plan": "s-1vcpu", "release": RELEASE, "app": "web-app:api" } }]), Vec::new()),
        "two vendor modules two folders below the root, one taking the app the other exports, each reading the kernel, and the root taking the app of one, its \
         identity named in upper camel case from its kind"
    );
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
fn option_of_a_key_no_identifier_spells_prints_the_identity_of_each_thing_it_refers_to(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Unran> {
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
        ran(runner, &description, calls, "")?,
        (json!([{ "run-after": ["host:box"], "on-host": "host:box" }, {}]), Vec::new()),
        "an option whose key no identifier spells, read and printed as the identity of each thing it refers to, alone or in a list, and absent where left out"
    );
    Ok(())
}

/// TypeScript alone, which quotes each key no identifier spells, where the test of every key of a Python record holds Python's.
#[test]
fn key_of_any_spelling_is_typed_and_printed_as_written() -> Result<(), Unran> {
    let keys = ["", "1st", "$ok", "_ok", "a-b", "google.server", "class", "default", "from", "None", "on-failure", "__secret", "__kept__"];
    let properties = keys.iter().map(|key| ((*key).to_owned(), json!({ "type": "string" }))).collect::<serde_json::Map<_, _>>();
    let description = rooted(&json!({ "record": { "$ref": "#/$defs/Record" } }), &json!([]), &json!({ "Record": { "type": "object", "properties": properties, "required": keys } }));
    let record = Value::Object(keys.iter().map(|key| ((*key).to_owned(), json!(key))).collect());
    assert_eq!(
        ran(TYPESCRIPT, &description, &format!("\nimport {{ backend }} from \"./generated/zirbana.ts\";\nexport const document = backend({{ record: {record} }});\n"), "")?,
        (json!({ "record": record }), Vec::new()),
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
fn names_follow_each_languages_spelling_while_keys_keep_their_own(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Unran> {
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
        ran(runner, &description, calls, "")?,
        (
            json!([
                { "from": "node" },
                { "from": "node", "on-failure": "retry", "retry-on": "timeout" },
                { "logLevel": "debug", "Class": "hot" },
                { "folder": { "path": "dist" }, "base": { "name": "web" }, "from": "node", "on-failure": "retry" },
            ]),
            Vec::new()
        ),
        "SHAPE.md section 07.1: each builder and parameter named as its language names one, in Python snake case with an underscore after a keyword and a key \
         no name spells taken as a name Python spells, by position or as a keyword, and each key printed as written"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { app, node, setting, type Package } from "./generated/zirbana.ts";
const [apiUrl, twice] = [setting("https://api.example.com"), setting("info")];
const ingest: Package = { folder: "./apps/ingest", env: { API_URL: apiUrl, NAMED: "apiUrl" } };
const shared = node("./apps/portfolio", { env: { API_URL: apiUrl, COPY: setting("https://api.example.com"), LEVEL: twice, LOOSE: setting("loose") } });
export const document = [
    app("portfolio", shared, { settings: { apiUrl, debug: twice, info: twice } }),
    app("mirror", shared, { settings: { url: apiUrl } }),
    app("ingest", { python: ingest }),
];
"#, "import { node } from \"./generated/zirbana.ts\";\nnode(\"./apps/docs\", { env: { API_URL: \"apiUrl\" } });\n", &[2])]
#[case::python(PYTHON, r#"
api_url, twice = g.setting("https://api.example.com"), g.setting("info")
ingest: g.Package = {"folder": "./apps/ingest", "env": {"API_URL": api_url, "NAMED": "apiUrl"}}
shared = g.node("./apps/portfolio", env={"API_URL": api_url, "COPY": g.setting("https://api.example.com"), "LEVEL": twice, "LOOSE": g.setting("loose")})
document = [
    g.app("portfolio", shared, settings={"apiUrl": api_url, "debug": twice, "info": twice}),
    g.app("mirror", shared, settings={"url": api_url}),
    g.app("ingest", {"python": ingest}),
]
"#, "\ng.node(\"./apps/docs\", env={\"API_URL\": \"apiUrl\"})\n", &[2])]
fn builder_prints_the_key_of_the_one_setting_holding_each_value_of_a_map_below_its_record(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Unran> {
    let package = json!({ "$ref": "#/$defs/Package" });
    let setting = json!({ "builder": { "name": "setting", "module": "zirbana", "positional": ["setting"] } });
    let description = rooted(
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
                "oneOf": [{ "type": "object", "properties": { "setting": { "type": "string" } }, "required": ["setting"], "x-zirbana": setting }],
            },
            "Source": {
                "oneOf": [
                    { "type": "object", "properties": { "node": package }, "required": ["node"], "x-zirbana": { "builder": { "name": "node", "module": "zirbana", "positional": ["folder"] } } },
                    { "type": "object", "properties": { "python": package }, "required": ["python"] },
                ],
            },
        }),
    );
    let env = |key: &str| json!({ "API_URL": key, "COPY": { "setting": "https://api.example.com" }, "LEVEL": { "setting": "info" }, "LOOSE": { "setting": "loose" } });
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                {
                    "id": "app:portfolio",
                    "settings": { "apiUrl": { "setting": "https://api.example.com" }, "debug": { "setting": "info" }, "info": { "setting": "info" } },
                    "source": { "node": { "folder": "./apps/portfolio", "env": env("apiUrl") } },
                },
                { "id": "app:mirror", "settings": { "url": { "setting": "https://api.example.com" } }, "source": { "node": { "folder": "./apps/portfolio", "env": env("url") } } },
                { "id": "app:ingest", "source": { "python": { "folder": "./apps/ingest", "env": { "API_URL": { "setting": "https://api.example.com" }, "NAMED": "apiUrl" } } } },
            ]),
            refused.to_vec()
        ),
        "decision [195]: the key of the one setting holding the same object, the value as passed where two keys, none, or only an equal object hold it, each \
         app keying its own copy of one source, and a source a writer states whole typed to hold a key or a value, and of the wrong calls, a setting's key as text, where its value is wanted, refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { app, postgres, receive } from "./generated/zirbana.ts";
const [ledger, warehouse] = [postgres(), postgres()];
export const document = [
    app("billing", { needs: { ledger, warehouse, invoices: receive({ database: ledger }), imports: receive({ database: warehouse }), bare: receive() } }),
    app("lone", { needs: { invoices: receive({ database: postgres() }) } }),
];
"#, "import { receive } from \"./generated/zirbana.ts\";\nreceive({ database: \"ledger\" });\n", &[2])]
#[case::python(PYTHON, r#"
ledger, warehouse = g.postgres(), g.postgres()
document = [
    g.app("billing", needs={"ledger": ledger, "warehouse": warehouse, "invoices": g.receive(database=ledger), "imports": g.receive(database=warehouse), "bare": g.receive()}),
    g.app("lone", needs={"invoices": g.receive(database=g.postgres())}),
]
"#, "\ng.receive(database=\"ledger\")\n", &[2])]
fn builder_prints_the_key_of_the_one_value_of_its_map_a_field_below_another_value_of_it_holds(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[u32],
) -> Result<(), Unran> {
    let form = |name: &str, fields: Value| json!({ "type": "object", "properties": { name: { "type": "object", "properties": fields } }, "required": [name], "x-zirbana": { "builder": { "name": name, "module": "zirbana", "positional": [] } } });
    let description = rooted(
        &json!({ "apps": { "type": "array", "items": { "$ref": "#/$defs/App" } } }),
        &json!([]),
        &json!({
            "App": {
                "type": "object",
                "properties": { "id": { "$ref": "#/$defs/Id_app", "x-zirbana": "identity" }, "needs": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Request" } } },
                "required": ["id"],
                "x-zirbana": { "builder": { "name": "app", "module": "zirbana", "positional": ["id"] } },
            },
            "Id_app": { "type": "string", "x-zirbana": { "kind": "app" } },
            "Request": { "oneOf": [form("postgres", json!({})), form("receive", json!({ "database": { "type": "string", "x-zirbana": { "key": "needs" } } }))] },
        }),
    );
    let received = |database: Value| json!({ "receive": { "database": database } });
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                {
                    "id": "app:billing",
                    "needs": {
                        "ledger": { "postgres": {} },
                        "warehouse": { "postgres": {} },
                        "invoices": received(json!("ledger")),
                        "imports": received(json!("warehouse")),
                        "bare": { "receive": {} },
                    },
                },
                { "id": "app:lone", "needs": { "invoices": received(json!({ "postgres": {} })) } },
            ]),
            refused.to_vec()
        ),
        "decision [559]: a field below a value of the map of its key role holds the key of the one value that is the same object, and the value as passed where no \
         key holds it, which the document refuses at its path, and of the wrong calls, a key as text, where the value is wanted, refused"
    );
    Ok(())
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
fn builder_whose_own_record_holds_the_keyed_field_prints_its_keys_and_a_builder_above_it_prints_none(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Unran> {
    let settings = json!({ "type": "object", "additionalProperties": { "$ref": "#/$defs/Setting" } });
    let setting = json!({ "builder": { "name": "setting", "module": "zirbana", "positional": ["setting"] } });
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
            "Setting": {
                "oneOf": [{ "type": "object", "properties": { "setting": { "type": "string" } }, "required": ["setting"], "x-zirbana": setting }],
            },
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
        ran(runner, &description, calls, "")?,
        (
            json!([
                { "node": { "folder": "./one", "env": { "A": "mine" }, "settings": { "mine": { "setting": "a" } } } },
                { "node": { "folder": "./two", "env": { "B": { "setting": "a" } }, "settings": { "elsewhere": { "setting": "b" } } } },
            ]),
            Vec::new()
        ),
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
const { source, check } = app("portfolio", { env: { LEVEL: level }, mounts: { TOKEN: token } }, { token }, { check: { env: { LEVEL: level } }, settings: { level } });
export const document = { source, check };
"#
)]
#[case::python(
    PYTHON,
    r#"
level, token = g.setting("info"), g.setting("t")
built = g.app("portfolio", {"env": {"LEVEL": level}, "mounts": {"TOKEN": token}}, {"token": token}, check={"env": {"LEVEL": level}}, settings={"level": level})
document = {"source": built["source"], "check": built.get("check")}
"#
)]
fn keyed_maps_under_two_fields_and_by_two_fields_each_print_the_keys_of_their_own(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Unran> {
    let keyed = |by: &str| json!({ "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": by } });
    let settings = json!({ "type": "object", "additionalProperties": { "$ref": "#/$defs/Setting" } });
    let setting = json!({ "builder": { "name": "setting", "module": "zirbana", "positional": ["setting"] } });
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
                "x-zirbana": { "builder": { "name": "app", "module": "zirbana", "positional": ["id", "source", "secrets"] } },
            },
            "Id_app": { "type": "string", "x-zirbana": { "kind": "app" } },
            "Setting": {
                "oneOf": [{ "type": "object", "properties": { "setting": { "type": "string" } }, "required": ["setting"], "x-zirbana": setting }],
            },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, "")?,
        (json!({ "source": { "env": { "LEVEL": "level" }, "mounts": { "TOKEN": "token" } }, "check": { "env": { "LEVEL": "level" } } }), Vec::new()),
        "two fields above maps keyed by one field, and two maps under one field keyed by two fields, one taken by position, each printed with the keys of its own"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { app, container, place, route } from "./generated/zirbana.ts";
const portfolio = app("portfolio", { processes: { web: { port: 3000 }, work: { entry: "w.js" } } });
const row = { port: 1 };
const [first, second] = [app("first", { processes: { web: row } }), app("second", { processes: { web: row } })];
const crons = app("crons", { tasks: { nightly: { entry: "n.js" } } });
export const document = [
    portfolio, place(portfolio.processes.work, "box"), place(first.processes.web, "one"), place(second.processes.web, "two"),
    route(portfolio.processes.web), route(container("search")), place(crons.tasks.nightly, "box"),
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
crons = g.app("crons", tasks={"nightly": {"entry": "n.js"}})
try:
    g.place({"port": 1}, "box")
except TypeError as error:
    assert str(error) == "place(): `process` takes a row a builder returned, and was given {'port': 1}", error
else:
    raise AssertionError("a row no app returned is refused at the call")
document = [
    portfolio, g.place(portfolio["processes"]["work"], "box"), g.place(first["processes"]["web"], "one"), g.place(second["processes"]["web"], "two"),
    g.route(portfolio["processes"]["web"]), g.route(g.container("search")), g.place(crons["tasks"]["nightly"], "box"),
]
"#, "\ng.place(g.app(\"bare\")[\"processes\"][\"web\"], \"box\")\n", &[2])]
fn builder_attaches_a_reference_to_each_row_of_a_map_and_a_field_taking_one_prints_it(#[case] runner: Runner, #[case] calls: &str, #[case] wrong: &str, #[case] refused: &[u32]) -> Result<(), Unran> {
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
                "tasks": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Process" }, "x-zirbana": { "attach": "ProcessReference" } },
            })),
            "Container": made("container", json!({ "id": identity("container") })),
            "Id_app": { "type": "string", "x-zirbana": { "kind": "app" } },
            "Id_container": { "type": "string", "x-zirbana": { "kind": "container" } },
            "Place": {
                "type": "object",
                "properties": { "backup": { "$ref": "#/$defs/ProcessReference" }, "machine": { "type": "string" }, "process": { "$ref": "#/$defs/ProcessReference" } },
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
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                { "id": "app:portfolio", "processes": { "web": { "port": 3000 }, "work": { "entry": "w.js" } } },
                { "process": reference("portfolio", "work"), "machine": "box" },
                { "process": reference("first", "web"), "machine": "one" },
                { "process": reference("second", "web"), "machine": "two" },
                { "target": reference("portfolio", "web") },
                { "target": "container:search" },
                { "process": reference("crons", "nightly"), "machine": "box" },
            ]),
            refused.to_vec()
        ),
        "decision [150]: the app printed with no reference, each place and route printing the reference of its row and leaving out one not passed, as SHAPE.md section 03.5 draws \
         `place(portfolio.processes.work, box)`, one row passed to two apps carrying each app's, a container beside it printed as its identity, a row of a \
         second map passed without the first, and in Python a \
         row no app returned refused at the call, naming builder and field, and of the wrong calls, \
          a process of an app stating none refused, and in TypeScript a process its app does not declare and a row no app returned"
    );
    Ok(())
}

/// Python alone, whose overloads state which maps a call passes: a map a builder attaches references to, taken by position and left out, is typed absent.
#[test]
fn map_attached_and_taken_by_position_is_typed_present_only_where_a_call_passes_it() -> Result<(), Unran> {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Id_pool": { "type": "string", "x-zirbana": { "kind": "pool" } },
            "Job": { "type": "object", "properties": { "port": { "type": "integer" } } },
            "JobReference": { "type": "object", "properties": { "job": { "type": "string" }, "pool": { "$ref": "#/$defs/Id_pool" } }, "required": ["job", "pool"] },
            "Pick": { "type": "object", "properties": { "job": { "$ref": "#/$defs/JobReference" } }, "required": ["job"], "x-zirbana": built("pick", json!(["job"])) },
            "Pool": {
                "type": "object",
                "properties": {
                    "id": { "$ref": "#/$defs/Id_pool", "x-zirbana": "identity" },
                    "jobs": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Job" }, "x-zirbana": { "attach": "JobReference" } },
                },
                "required": ["id"],
                "x-zirbana": built("pool", json!(["id", "jobs"])),
            },
        }),
    );
    let calls = "\ndocument = [g.pick(g.pool(\"a\", {\"j\": {\"port\": 1}})[\"jobs\"][\"j\"]), g.pool(\"b\")]\n";
    assert_eq!(
        ran(PYTHON, &description, calls, "\ng.pick(g.pool(\"b\")[\"jobs\"][\"j\"])\n")?,
        (json!([{ "job": { "pool": "pool:a", "job": "j" } }, { "id": "pool:b" }]), vec![2]),
        "a row of a map passed by position, printed as its reference, and of the wrong calls, a row of a map the call left out, refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { container, host, instance } from "./generated/zirbana.ts";
const refused = (call: () => unknown): string => { try { call(); return "accepted"; } catch (error) { return String(error); } };
export const document = [
    refused(() => container("search", { on: "box" as never })), refused(() => container("search", { on: { id: "host:box" } as never })),
    refused(() => container("search", { on: container("other") as never })), refused(() => instance("cache" as never)), container("found", { on: host("box") }),
];
"#, &[
    "TypeError: container(): `on` takes a host a builder returned, and was given \"box\"",
    "TypeError: container(): `on` takes a host a builder returned, and was given {\"id\":\"host:box\"}",
    "TypeError: container(): `on` takes a host a builder returned, and was given {\"id\":\"container:other\"}",
    "TypeError: instance(): `part` takes one of the builders cache, bucket, uncalled, and was given \"cache\"",
])]
#[case::python(PYTHON, r#"
from collections.abc import Callable
from typing import cast
def refused(call: Callable[[], object]) -> str:
    try:
        call()
    except TypeError as error:
        return str(error)
    return "accepted"
document = [
    refused(lambda: g.container("search", on=cast(g.Host, "box"))), refused(lambda: g.container("search", on={"id": g.HostId("host:box")})),
    refused(lambda: g.container("search", on=cast(g.Host, g.container("other")))), refused(lambda: g.instance(cast(g.Callable, "cache"))), g.container("found", on=g.host("box")),
]
"#, &[
    "container(): `on` takes a host a builder returned, and was given 'box'",
    "container(): `on` takes a host a builder returned, and was given {'id': 'host:box'}",
    "container(): `on` takes a host a builder returned, and was given {'id': 'container:other', 'on': None}",
    "instance(): `part` takes one of the builders cache, bucket, uncalled, and was given 'cache'",
])]
fn step_refuses_at_the_call_a_value_no_builder_of_its_kind_returned_naming_builder_and_field(#[case] runner: Runner, #[case] calls: &str, #[case] refusals: &[&str]) -> Result<(), Unran> {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Container": {
                "type": "object",
                "properties": { "id": { "$ref": "#/$defs/Id_container", "x-zirbana": "identity" }, "on": { "$ref": "#/$defs/Id_host" } },
                "required": ["id"],
                "x-zirbana": built("container", json!(["id"])),
            },
            "Host": { "type": "object", "properties": { "id": { "$ref": "#/$defs/Id_host", "x-zirbana": "identity" } }, "required": ["id"], "x-zirbana": built("host", json!(["id"])) },
            "Id_container": { "type": "string", "x-zirbana": { "kind": "container" } },
            "Id_host": { "type": "string", "x-zirbana": { "kind": "host" } },
            "Instance": {
                "type": "object",
                "properties": { "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } } },
                "required": ["part"],
                "x-zirbana": built("instance", json!(["part"])),
            },
            "Part": { "enum": ["cache", "bucket"], "type": "string" },
            "Request": {
                "oneOf": [{ "const": "cache", "type": "string", "x-zirbana": built("cache", json!([])) }, { "const": "bucket", "type": "string", "x-zirbana": built("bucket", json!([])) }],
            },
        }),
    );
    let printed = refusals.iter().map(|refusal| json!(refusal)).chain([json!({ "id": "container:found", "on": "host:box" })]).collect::<Vec<_>>();
    assert_eq!(
        ran(runner, &description, calls, "")?,
        (Value::Array(printed), Vec::new()),
        "SHAPE.md section 07.1: text, a record no builder returned, and a thing of another kind where a host is wanted, and text where a builder is taken \
         uncalled, each refused at the call naming its builder and field, beside a host a builder returned, printed as its identity"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
export const document = backend({ database: cloudflare.d1(), forms: [cloudflare.r2(), "backblaze.b2"], primary: cloudflare.d1("main"), store: cloudflare.r2("state") });
"#, r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
backend({ store: cloudflare.r2() });
backend({ forms: [cloudflare.r2("state")] });
"#, &[4, 5])]
#[case::python(PYTHON, r#"
r2, d1 = g.cloudflare.r2, g.cloudflare.d1
document = g.backend(database=d1(), forms=[r2(), "backblaze.b2"], primary=d1("main"), store=r2("state"))
"#, r#"
r2 = g.cloudflare.r2
g.backend(store=r2())
g.backend(forms=[r2("state")])
"#, &[3, 4])]
fn builder_of_a_word_of_one_shape_and_a_record_of_another_takes_an_overload_for_each(#[case] runner: Runner, #[case] calls: &str, #[case] wrong: &str, #[case] refused: &[u32]) -> Result<(), Unran> {
    let description = rooted(
        &json!({
            "database": { "$ref": "#/$defs/Database" },
            "forms": { "type": "array", "items": { "$ref": "#/$defs/Form" } },
            "primary": { "$ref": "#/$defs/Primary" },
            "store": { "$ref": "#/$defs/Bucket" },
        }),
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
            "D1": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
            "Database": { "oneOf": [{ "const": "cloudflare.d1", "type": "string", "x-zirbana": { "builder": { "name": "d1", "module": "zirbana/cloudflare", "positional": [] } } }] },
            "Form": {
                "oneOf": [
                    { "const": "cloudflare.r2", "type": "string", "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": [] } } },
                    { "const": "backblaze.b2", "type": "string" },
                ],
            },
            "Primary": {
                "oneOf": [{
                    "type": "object",
                    "properties": { "cloudflare.d1": { "$ref": "#/$defs/D1" } },
                    "required": ["cloudflare.d1"],
                    "x-zirbana": { "builder": { "name": "d1", "module": "zirbana/cloudflare", "positional": ["name"] } },
                }],
            },
            "R2": { "type": "object", "properties": { "bucket": { "type": "string" } }, "required": ["bucket"] },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!({
                "database": "cloudflare.d1",
                "forms": ["cloudflare.r2", "backblaze.b2"],
                "primary": { "cloudflare.d1": { "name": "main" } },
                "store": { "cloudflare.r2": { "bucket": "state" } },
            }),
            refused.to_vec()
        ),
        "one builder `r2` returning the word of `Form` with no bucket and the record of `Bucket` with one, and one `d1` of a word whose shape the reader meets \
         first and a record it meets after, and of the wrong calls, the word where a bucket is wanted and the record where a form is wanted, each refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { route } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
import { route53 } from "./generated/zirbana/route53.ts";
const { zone } = cloudflare;
export const document = [
    route(zone("example.com"), { mirrors: [route53.zone("example.org")], spare: route53.zone("example.dev") }),
    route(route53.zone("example.net"), { fallback: zone("example.io"), spare: "none" }),
];
"#, "import { route } from \"./generated/zirbana.ts\";\nroute(\"zone:example.com\");\n", &[2])]
#[case::python(PYTHON, r#"
zone = g.cloudflare.zone
document = [
    g.route(zone("example.com"), mirrors=[g.route53.zone("example.org")], spare=g.route53.zone("example.dev")),
    g.route(g.route53.zone("example.net"), fallback=zone("example.io"), spare="none"),
]
"#, "\ng.route(\"zone:example.com\")\n", &[2])]
fn reference_to_a_thing_whose_builder_tags_it_prints_the_identity_under_its_tag(#[case] runner: Runner, #[case] calls: &str, #[case] wrong: &str, #[case] refused: &[u32]) -> Result<(), Unran> {
    let zone = json!({ "$ref": "#/$defs/Id_zone" });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "CloudflareZone": { "type": "object", "properties": { "id": { "$ref": "#/$defs/Id_zone", "x-zirbana": "identity" } }, "required": ["id"] },
            "Id_zone": { "type": "string", "x-zirbana": { "kind": "zone" } },
            "Route": {
                "type": "object",
                "properties": {
                    "fallback": zone,
                    "mirrors": { "type": "array", "items": zone },
                    "spare": { "anyOf": [{ "$ref": "#/$defs/Id_zone" }, { "const": "none", "type": "string" }] },
                    "zone": zone,
                },
                "required": ["zone"],
                "x-zirbana": { "builder": { "name": "route", "module": "zirbana", "positional": ["zone"] } },
            },
            "Zone": {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": { "cloudflare.zone": { "$ref": "#/$defs/CloudflareZone" } },
                        "required": ["cloudflare.zone"],
                        "x-zirbana": { "builder": { "name": "zone", "module": "zirbana/cloudflare", "positional": ["id"] } },
                    },
                    {
                        "type": "object",
                        "properties": { "route53.zone": { "$ref": "#/$defs/CloudflareZone" } },
                        "required": ["route53.zone"],
                        "x-zirbana": { "builder": { "name": "zone", "module": "zirbana/route53", "positional": ["id"] } },
                    },
                ],
            },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                { "zone": "zone:example.com", "mirrors": ["zone:example.org"], "spare": "zone:example.dev" },
                { "zone": "zone:example.net", "fallback": "zone:example.io", "spare": "none" },
            ]),
            refused.to_vec()
        ),
        "a zone taken as the value either vendor's builder tags, and its identity read under whichever tag it holds, alone, left out, in a list, or beside a \
         word of a union, and of the wrong calls, a zone's identity as text, refused"
    );
    Ok(())
}

/// Python alone, which states a record no name holds as a class: each such class holds the fields of where it sits, which no other shape's class takes.
#[test]
fn record_no_name_holds_takes_a_class_named_from_where_it_sits_that_no_other_shape_takes() -> Result<(), Unran> {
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
backup: g.Backup = {"backblaze": {"bucket": "b"}}
store: g.Store = {"backblaze": {"region": "r"}}
items: g.Items = [{"key": "k"}]
labels: g.Labels = {"a": {"text": "t"}}
document = [backup, store, items, labels, g.http("/health", options={"timeout": 3}), g.database(limits={"max": 2}), g.store(limits={"max": 3})]
"#;
    let wrong = r#"
backup: g.Backup = {"backblaze": {"region": "r"}}
store: g.Store = {"backblaze": {"bucket": "b"}}
items: g.Items = [{"name": "k"}]
labels: g.Labels = {"a": {"name": "t"}}
g.store(limits={"min": 1})
"#;
    assert_eq!(
        ran(PYTHON, &description, calls, wrong)?,
        (
            json!([
                { "backblaze": { "bucket": "b" } },
                { "backblaze": { "region": "r" } },
                [{ "key": "k" }],
                { "a": { "text": "t" } },
                { "http": "/health", "options": { "timeout": 3 } },
                { "database": { "limits": { "max": 2 } } },
                { "store": { "limits": { "max": 3 } } },
            ]),
            vec![2, 3, 4, 5, 6]
        ),
        "two unions tagging a record by one key, a list's item, a map's value, and each parameter, each typed by the fields where it sits, and of the wrong calls, \
         the fields of another place, each refused"
    );
    Ok(())
}

/// Python alone, which reads a class off the module that defines it: a builder whose shape another module exports takes each class its parameters take off that
/// module.
#[test]
fn builder_of_a_shape_another_module_exports_reads_each_class_its_parameters_take_off_that_module() -> Result<(), Unran> {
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
            "Machine": { "oneOf": [form(None, "size", "server", "zirbana/google"), form(None, "plan", "droplet", "zirbana/digitalocean")] },
            "Tagged": { "oneOf": [form(Some("google.box"), "size", "box", "zirbana/google"), form(Some("digitalocean.vm"), "plan", "vm", "zirbana/digitalocean")] },
        }),
    );
    let calls = "\ndocument = [g.digitalocean.droplet(\"s-1vcpu\", backup={\"days\": 7}), g.digitalocean.vm(\"s-1vcpu\", backup={\"days\": 7})]\n";
    assert_eq!(
        ran(PYTHON, &description, calls, "")?,
        (json!([{ "plan": "s-1vcpu", "backup": { "days": 7 } }, { "digitalocean.vm": { "plan": "s-1vcpu", "backup": { "days": 7 } } }]), Vec::new()),
        "the class of the record `backup` holds read off the module that defines it, under a form with fields or a tagged one"
    );
    Ok(())
}

/// Python alone, which states a record in a class body unless a key spells no name there: each key, whichever form its record takes, the key of that record.
#[test]
fn every_key_stays_the_key_of_its_record_whether_or_not_python_spells_it_as_a_name() -> Result<(), Unran> {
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
        ran(PYTHON, &rooted(&json!({}), &json!([]), &Value::Object(shapes)), &calls, "")?,
        (json!(keys.iter().map(|key| [key]).collect::<Vec<_>>()), Vec::new()),
        "every keyword, name Python renames or not, and text no name spells, the key of its record"
    );
    Ok(())
}

#[rstest]
#[case::no_field(json!({}), json!([]))]
#[case::kernel_value_alone(json!({ "schema": { "type": "string", "x-zirbana": { "fill": "version" } } }), json!([]))]
#[case::two_positionals(json!({ "bucket": { "type": "string" }, "region": { "type": "string" } }), json!(["bucket", "region"]))]
#[case::no_field_by_position(json!({ "bucket": { "type": "string" } }), json!([]))]
#[case::kernel_value_after_the_argument(
    json!({ "bucket": { "type": "string" }, "schema": { "type": "string", "x-zirbana": { "fill": "version" } } }),
    json!(["bucket"])
)]
#[case::identity_by_position(
    json!({ "bucket": { "$ref": "#/$defs/Id_bucket", "x-zirbana": "identity" } }),
    json!(["bucket"]),
    serde_json::Map::from_iter([("Id_bucket".to_owned(), json!({ "type": "string", "x-zirbana": { "kind": "bucket" } }))])
)]
#[case::required_option(json!({ "bucket": { "type": "string" }, "region": { "type": "string" } }), json!(["bucket"]), serde_json::Map::new(), &["region"])]
#[case::list_by_position(json!({ "buckets": { "type": "array", "items": { "type": "string" } } }), json!(["buckets"]))]
#[case::record_by_position(json!({ "bucket": { "type": "object", "properties": { "name": { "type": "string" } } } }), json!(["bucket"]))]
#[case::thing_by_position(
    json!({ "zone": { "$ref": "#/$defs/Id_zone" } }),
    json!(["zone"]),
    serde_json::Map::from_iter([("Id_zone".to_owned(), json!({ "type": "string", "x-zirbana": { "kind": "zone" } }))])
)]
fn builder_of_a_word_and_a_record_holding_other_than_one_argument_is_refused_by_its_name(
    #[case] properties: Value,
    #[case] positional: Value,
    #[case(default)] mut shapes: serde_json::Map<String, Value>,
    #[case(default)] required: &[&str],
) {
    shapes.insert(
        "Store".to_owned(),
        json!({
            "oneOf": [
                { "const": "r2", "type": "string" },
                {
                    "properties": { "r2": { "type": "object", "properties": properties, "required": required } },
                    "required": ["r2"],
                    "type": "object",
                    "x-zirbana": { "builder": { "name": "r2", "module": "zirbana", "positional": positional } },
                },
            ],
        }),
    );
    let description = rooted(&json!({ "store": { "$ref": "#/$defs/Store" } }), &json!([]), &Value::Object(shapes));
    assert_matches!(
        typescript::builders::modules(&description),
        Err(CodegenError::Unbuilt { builder, fault: Unbuilt::Word }) if builder == "r2",
        "the builder whose word form leaves no one plain argument of text, a count, a truth, or a word to be absent, or leaves an option required, and that fault"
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
#[case::word_of_another_tag(("zirbana/cloudflare", "r2"), json!({
    "Bucket": {
        "oneOf": [{
            "properties": { "cloudflare.r2": { "type": "object", "properties": { "bucket": { "type": "string" } } } },
            "required": ["cloudflare.r2"],
            "type": "object",
            "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": ["bucket"] } },
        }],
    },
    "Form": { "oneOf": [{ "const": "cloudflare.d1", "type": "string", "x-zirbana": { "builder": { "name": "r2", "module": "zirbana/cloudflare", "positional": [] } } }] },
}))]
#[case::two_shapes(("zirbana", "bucket"), json!({
    "Bucket": { "type": "object", "properties": { "name": { "type": "string" } }, "x-zirbana": { "builder": { "name": "bucket", "module": "zirbana", "positional": [] } } },
    "Store": { "type": "object", "properties": { "size": { "type": "string" } }, "x-zirbana": { "builder": { "name": "bucket", "module": "zirbana", "positional": [] } } },
}))]
fn builder_name_repeated_in_one_module_is_refused_naming_module_and_builder(#[case] repeated: (&str, &str), #[case] shapes: Value) {
    let description = rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &shapes);
    assert_matches!(
        typescript::builders::modules(&description),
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
#[case::attach_of_a_shape_holding_an_identity_of_another_kind(
    rooted(&json!({
        "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" },
        "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } },
    }), &json!(["id"]), &json!({
        "Held": {
            "type": "object",
            "properties": { "name": { "type": "string" }, "other": { "$ref": "#/$defs/Id_other" } },
            "required": ["name", "other"],
        },
        "Id_backend": { "type": "string", "x-zirbana": { "kind": "backend" } },
        "Id_other": { "type": "string", "x-zirbana": { "kind": "other" } },
        "Row": { "type": "object", "properties": {} },
    })),
    ("backend", "rows", Fault::Unattached),
)]
#[case::attach_of_a_shape_holding_no_text_beside_the_identity(
    rooted(&json!({
        "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" },
        "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } },
    }), &json!(["id"]), &json!({
        "Held": {
            "type": "object",
            "properties": { "backend": { "$ref": "#/$defs/Id_backend" }, "count": { "type": "integer" } },
            "required": ["backend", "count"],
        },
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
#[case::uncalled_word_of_a_record_no_tag_holds(
    rooted(&json!({ "part": { "enum": ["cache"], "type": "string", "x-zirbana": { "uncalled": "Request" } } }), &json!([]), &json!({
        "Request": { "type": "object", "properties": { "cache": { "type": "string" } }, "x-zirbana": { "builder": { "name": "cache", "module": "zirbana", "positional": [] } } },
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
#[case::second_identity_by_position(
    rooted(&json!({ "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" }, "key": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" } }), &json!(["id", "key"]), &json!({
        "Id_backend": { "type": "string", "x-zirbana": { "kind": "backend" } },
    })),
    ("backend", "key", Fault::Collides),
)]
#[case::positional_named_as_the_options(
    rooted(&json!({ "note": { "type": "string" }, "options": { "type": "string" } }), &json!(["options"]), &json!({})),
    ("backend", "options", Fault::Collides),
)]
#[case::positional_named_as_the_kernel(rooted(&json!({ "_kernel": { "type": "string" } }), &json!(["_kernel"]), &json!({})), ("backend", "_kernel", Fault::Collides))]
#[case::positional_named_as_the_body_binds(rooted(&json!({ "_0": { "type": "string" } }), &json!(["_0"]), &json!({})), ("backend", "_0", Fault::Collides))]
#[case::attach_by_a_builder_that_tags_what_it_makes(
    rooted(&json!({ "store": { "$ref": "#/$defs/Store" } }), &json!([]), &json!({
        "Held": { "type": "object", "properties": { "backend": { "$ref": "#/$defs/Id_backend" }, "name": { "type": "string" } }, "required": ["backend", "name"] },
        "Id_backend": { "type": "string", "x-zirbana": { "kind": "backend" } },
        "Row": { "type": "object", "properties": {} },
        "Store": {
            "oneOf": [{
                "type": "object",
                "properties": { "r2": { "type": "object", "properties": {
                    "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" },
                    "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } },
                }, "required": ["id"] } },
                "required": ["r2"],
                "x-zirbana": { "builder": { "name": "r2", "module": "zirbana", "positional": ["id"] } },
            }],
        },
    })),
    ("r2", "rows", Fault::Unattached),
)]
#[case::key_of_a_field_two_builders_hold_as_maps_of_different_values(
    rooted(&json!({
        "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } },
        "settings": { "type": "object", "additionalProperties": { "type": "string" } },
    }), &json!([]), &json!({
        "Other": {
            "type": "object",
            "properties": {
                "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } },
                "settings": { "type": "object", "additionalProperties": { "type": "integer" } },
            },
            "x-zirbana": { "builder": { "name": "other", "module": "zirbana", "positional": [] } },
        },
    })),
    ("other", "env", Fault::Rekeyed),
)]
fn misplaced_field_is_refused_naming_builder_and_field(#[case] description: Value, #[case] refusal: (&str, &str, Fault)) {
    assert_matches!(
        typescript::builders::modules(&description),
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
fn builder_of_a_shape_that_is_neither_a_record_nor_a_word_is_refused_by_its_name(#[case] restart: Value) {
    let description = rooted(&json!({ "backend": { "description": "Name.", "type": "string" } }), &json!(["backend"]), &json!({ "Restart": restart }));
    assert_matches!(
        typescript::builders::modules(&description),
        Err(CodegenError::Unbuilt { builder, fault: Unbuilt::Shape }) if builder == "restart",
        "the builder of a shape that makes no record and no word, and that fault"
    );
}

#[rstest]
#[case::no_builder(json!({ "Id_machine": { "description": "Identity.", "type": "string", "x-zirbana": { "kind": "machine" } }, }), Unmade::Absent)]
#[case::builders_of_two_fields(
    json!({
        "Id_machine": { "description": "Identity.", "type": "string", "x-zirbana": { "kind": "machine" } },
        "Box": {
            "type": "object",
            "properties": { "id": { "$ref": "#/$defs/Id_machine", "x-zirbana": "identity" } },
            "required": ["id"],
            "x-zirbana": { "builder": { "name": "box", "module": "zirbana", "positional": ["id"] } },
        },
        "Rack": {
            "type": "object",
            "properties": { "key": { "$ref": "#/$defs/Id_machine", "x-zirbana": "identity" } },
            "required": ["key"],
            "x-zirbana": { "builder": { "name": "rack", "module": "zirbana", "positional": ["key"] } },
        },
    }),
    Unmade::Split,
)]
#[case::builders_tagging_one_and_not_another(
    json!({
        "Id_machine": { "description": "Identity.", "type": "string", "x-zirbana": { "kind": "machine" } },
        "Machine": {
            "oneOf": [
                {
                    "type": "object",
                    "properties": { "id": { "$ref": "#/$defs/Id_machine", "x-zirbana": "identity" } },
                    "required": ["id"],
                    "x-zirbana": { "builder": { "name": "box", "module": "zirbana", "positional": ["id"] } },
                },
                {
                    "type": "object",
                    "properties": { "google.server": { "type": "object", "properties": { "id": { "$ref": "#/$defs/Id_machine", "x-zirbana": "identity" } }, "required": ["id"] } },
                    "required": ["google.server"],
                    "x-zirbana": { "builder": { "name": "server", "module": "zirbana/google", "positional": ["id"] } },
                },
            ],
        },
    }),
    Unmade::Split,
)]
fn kind_no_one_builder_shape_makes_is_refused_by_its_kind(#[case] shapes: Value, #[case] fault: Unmade) {
    let description = rooted(&json!({ "on": { "$ref": "#/$defs/Id_machine", "description": "Machine it lands on." } }), &json!([]), &shapes);
    assert_matches!(
        typescript::builders::modules(&description),
        Err(CodegenError::Kind { kind, fault: refused }) if kind == "machine" && refused == fault,
        "the kind the description declares, which no builder makes or its builders make apart"
    );
}

#[rstest]
#[case::reference_to_no_shape(typescript::builders::modules, rooted(&json!({ "server": { "$ref": "#/$defs/Server" } }), &json!([]), &json!({})), ("Server", Named::Unknown))]
#[case::root_named_again_under_defs(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({ "Document": { "type": "object", "properties": {} } })),
    ("Document", Named::Twice),
)]
#[case::union_holding_itself(
    typescript::builders::modules,
    rooted(&json!({ "mode": { "$ref": "#/$defs/Mode" } }), &json!([]), &json!({
        "Mode": { "anyOf": [{ "const": "on", "type": "string" }, { "$ref": "#/$defs/State" }] },
        "State": { "anyOf": [{ "$ref": "#/$defs/Mode" }, { "const": "off", "type": "string" }] },
    })),
    ("Mode", Named::Cycle),
)]
#[case::vendor_builder_named_as_its_vendor(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({
        "Secrets": { "type": "object", "properties": {}, "x-zirbana": { "builder": { "name": "doppler", "module": "zirbana/doppler", "positional": [] } } },
    })),
    ("doppler", Named::Twice),
)]
#[case::union_of_a_record_of_no_field_named_as_the_union(
    python::builders::modules,
    rooted(&json!({ "mode": { "$ref": "#/$defs/Mode" } }), &json!([]), &json!({ "Mode": { "anyOf": [{ "type": "object", "properties": {} }, { "const": "off", "type": "string" }] } })),
    ("Mode", Named::Twice),
)]
#[case::records_under_keys_python_names_alike(
    python::builders::modules,
    rooted(&json!({ "record": { "$ref": "#/$defs/Record" } }), &json!([]), &json!({
        "Record": { "type": "object", "properties": {
            "on-failure": { "type": "object", "properties": { "a": { "type": "string" } } },
            "on_failure": { "type": "object", "properties": { "b": { "type": "string" } } },
        } },
    })),
    ("RecordOnFailure", Named::Twice),
)]
fn name_of_no_one_thing_a_module_declares_is_refused(#[case] generate: fn(&Value) -> Result<Vec<(PathBuf, String)>, CodegenError>, #[case] description: Value, #[case] refusal: (&str, Named)) {
    assert_matches!(generate(&description), Err(CodegenError::Name { name, fault }) if (name.as_str(), fault) == refusal, "the name, and what it names besides or fails to");
}

/// Python alone, which spells each parameter in snake case and names a class field by its key.
#[rstest]
#[case::options_python_spells_alike(json!({ "on-failure": { "type": "string" }, "on_failure": { "type": "string" } }), &[], json!({}), ("on_failure", Fault::Collides))]
#[case::option_python_spells_as_a_keyword_with_its_underscore(json!({ "class": { "type": "string" }, "class_": { "type": "string" } }), &[], json!({}), ("class_", Fault::Collides))]
#[case::option_python_spells_as_no_name(json!({ "1st": { "type": "string" } }), &[], json!({}), ("1st", Fault::Unspelled))]
#[case::attached_map_left_out_under_a_key_no_class_field_spells(
    json!({ "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" }, "on-x": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } } }),
    &["id"],
    json!({
        "Held": { "type": "object", "properties": { "backend": { "$ref": "#/$defs/Id_backend" }, "name": { "type": "string" } }, "required": ["backend", "name"] },
        "Id_backend": { "type": "string", "x-zirbana": { "kind": "backend" } },
        "Row": { "type": "object", "properties": {} },
    }),
    ("on-x", Fault::Unattached),
)]
fn parameter_python_cannot_spell_apart_is_refused_naming_builder_and_field(#[case] properties: Value, #[case] positional: &[&str], #[case] shapes: Value, #[case] refusal: (&str, Fault)) {
    let description = rooted(&properties, &json!(positional), &shapes);
    assert_matches!(typescript::builders::modules(&description), Ok(_), "a description TypeScript writes, since its keys are keys of its options");
    assert_matches!(
        python::builders::modules(&description),
        Err(CodegenError::Field { builder, field, fault }) if (builder.as_str(), field.as_str(), fault) == ("backend", refusal.0, refusal.1),
        "the builder, the field, and what Python cannot spell of it"
    );
}

#[test]
fn builder_named_by_no_identifier_is_refused_by_its_name() {
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Box": { "type": "object", "properties": {}, "x-zirbana": { "builder": { "name": "web-box", "module": "zirbana", "positional": [] } } },
        }),
    );
    assert_matches!(
        typescript::builders::modules(&description),
        Err(CodegenError::Unbuilt { builder, fault: Unbuilt::Unspelled }) if builder == "web-box",
        "the builder whose name no language spells as a function"
    );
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
#[case::set_of_no_word(rooted(&json!({ "mode": { "enum": [], "type": "string" } }), &json!([]), &json!({})), &["properties", "mode"])]
#[case::kind_holding_a_character_an_identity_template_reads(rooted(&json!({}), &json!([]), &json!({ "Id_box": { "type": "string", "x-zirbana": { "kind": "b`x" } } })), &["$defs", "Id_box"])]
#[case::kind_holding_a_capital(rooted(&json!({}), &json!([]), &json!({ "Id_box": { "type": "string", "x-zirbana": { "kind": "Box" } } })), &["$defs", "Id_box"])]
#[case::kind_holding_a_control_character(rooted(&json!({}), &json!([]), &json!({ "Id_box": { "type": "string", "x-zirbana": { "kind": "b\u{12}x" } } })), &["$defs", "Id_box"])]
fn shape_no_generator_reads_is_refused_at_its_path(#[case] description: Value, #[case] path: &[&str]) {
    assert_matches!(
        typescript::builders::modules(&description),
        Err(CodegenError::Shape { source }) if source.path().iter().map(ToString::to_string).eq(path.iter().copied()),
        "the path of the key or shape no generator reads, key by key"
    );
}
