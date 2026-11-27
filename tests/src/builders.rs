use core::assert_matches;
use core::num::ParseIntError;
use std::ffi::OsStr;
use std::io;
use std::path::PathBuf;
use std::process::{Command, Output};

use proptest::prelude::{prop_assert_eq, proptest};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_codegen::{CodegenError, Description, Fault, Named, Unbuilt, Unmade, python, typescript};

// --- [TYPES] ---------------------------------------------------------------------------

type Generate = fn(&Description<'_>) -> Result<Vec<(PathBuf, String)>, CodegenError>;

// --- [CONSTANTS] -----------------------------------------------------------------------

const RELEASE: &str = env!("CARGO_PKG_VERSION");

// --- [MODELS] --------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Runner {
    generate: Generate,
    program: &'static str,
    arguments: &'static [&'static str],
    package: &'static str,
    marker: &'static str,
    line: char,
    code: (&'static str, &'static str),
}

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
    types: ["node"], typeRoots: [join(process.cwd(), "node_modules/@types")],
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
    package: concat!(env!("CARGO_MANIFEST_DIR"), "/../packages/javascript/zirbana"),
    marker: "src/wrong.ts(",
    line: ',',
    code: ("error ", ":"),
};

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
    for kept in ("_kernel.py", "_generated/_version.py"):
        shutil.copy(pathlib.Path("python/zirbana", kept), pathlib.Path(root, "python/zirbana", kept))
    command = (sys.executable, "-m", "ty", "check", "--error-on-warning", "--output-format", "concise", "python", "check.py", "wrong.py")
    checked = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
    print(checked.stdout, end="", file=sys.stderr)
    sys.path.insert(0, str(pathlib.Path(root, "python")))
    from zirbana._kernel import stated
    namespace = {}
    exec(compile(check, "check.py", "exec"), namespace)
    print(json.dumps(stated(namespace["document"])[0]), end="")
    sys.exit(2 if checked.returncode else 0)
"#,
    ],
    package: concat!(env!("CARGO_MANIFEST_DIR"), "/../packages/python/zirbana"),
    marker: "wrong.py:",
    line: ':',
    code: ("[", "]"),
};

// --- [ERRORS] --------------------------------------------------------------------------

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

// --- [OPERATIONS] ----------------------------------------------------------------------

fn written(generate: Generate, description: &Value) -> Result<Vec<(PathBuf, String)>, CodegenError> { generate(&Description::read(description)?) }

fn ran(runner: Runner, description: &Value, calls: &str, wrong: &str) -> Result<(Value, Vec<(u32, String)>), Unran> {
    fn diagnostic(runner: Runner, printed: &str) -> Option<(&str, &str)> {
        let (_, at) = printed.split_once(runner.marker)?;
        let (number, rest) = at.split_once(runner.line)?;
        let (_, coded) = rest.split_once(runner.code.0)?;
        Some((number, coded.split_once(runner.code.1)?.0))
    }
    let modules = written(runner.generate, description)?;
    let files = modules.iter().flat_map(|(path, source)| [path.as_os_str(), OsStr::new(source)]);
    let output = Command::new(runner.program).current_dir(runner.package).args(runner.arguments).args([calls, wrong]).args(files).output()?;
    let refused = String::from_utf8_lossy(&output.stderr)
        .lines()
        .filter(|printed| printed.contains(": error") || printed.contains(": warning"))
        .map(|printed| match diagnostic(runner, printed) {
            Some((number, code)) => Ok((number.parse::<u32>()?, code.to_owned())),
            None => Err(Unran::Failed(output.clone())),
        })
        .collect::<Result<Vec<_>, Unran>>()?;
    match (output.status.code(), refused.is_empty()) {
        (Some(0), true) | (Some(2), false) => Ok((serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&output.stdout))?, refused)),
        (Some(_) | None, _) => Err(Unran::Failed(output)),
    }
}

fn owned(refused: &[(u32, &str)]) -> Vec<(u32, String)> { refused.iter().map(|(line, code)| (*line, (*code).to_owned())).collect() }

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

// --- [MODULES]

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
"#, &[(4, "TS2345"), (5, "TS2345")])]
#[case::python(PYTHON, "#", ["python/zirbana/_generated/__init__.py", "python/zirbana/_generated/google.py"], r#"
assert "google" in g.__all__, g.__all__
servers = [g.google.server("e2-small", "us-east1", zone=g.zone("example.com")), g.google.server("e2-medium", "europe-west1", labels={"tier": "web"}, version="2")]
document = g.backend("studio", machines=servers)
"#, r#"
g.google.server("e2-small", region="us-east1")
g.backend(backend="studio")
"#, &[(2, "positional-only-parameter-as-kwarg"), (3, "positional-only-parameter-as-kwarg")])]
fn builder_takes_its_positional_fields_in_order_and_every_other_field_as_an_option(
    #[case] runner: Runner,
    #[case] comment: &str,
    #[case] paths: [&str; 2],
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[(u32, &str)],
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
            "Id_zone": { "type": "string", "x-zirbana": { "kind": { "word": "zone", "part": "name" } } },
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
    let headed = written(runner.generate, &description)?
        .into_iter()
        .map(|(path, source)| (path, source.lines().next().is_some_and(|first| first.starts_with(comment) && first.contains("`cargo xtask write`"))))
        .collect::<Vec<_>>();
    assert_eq!(headed, paths.map(|path| (PathBuf::from(path), true)), "a file per module, the vendor's below the root's, each opening with a comment naming `cargo xtask write`");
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
            owned(refused)
        ),
        "each argument at its position, each option a key and one not passed left out, the kernel's release filled beside a field named `version`, and of \
         the wrong calls, a field taken by position passed as an option, each refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, ["src/generated/zirbana.ts", "src/generated/zirbana/cloud/digitalocean.ts", "src/generated/zirbana/cloud/google.ts"], r#"
import { backend, type Machine } from "./generated/zirbana.ts";
import { digitalocean, type Volume } from "./generated/zirbana/cloud/digitalocean.ts";
import { google } from "./generated/zirbana/cloud/google.ts";
const volume: Volume = digitalocean.disk(10);
const edge: Machine = google.server("edge", { size: "e2-small", disk: volume });
export const document = [backend({ machine: edge }), digitalocean.droplet("jobs", { plan: "s-1vcpu", disk: google.disk(20) })];
"#)]
#[case::python(PYTHON, ["python/zirbana/_generated/__init__.py", "python/zirbana/_generated/cloud/digitalocean.py", "python/zirbana/_generated/cloud/google.py"], r#"
from zirbana._generated.cloud import digitalocean, google
volume: digitalocean.Volume = digitalocean.disk(10)
edge: g.Machine = google.server("edge", size="e2-small", disk=volume)
document = [g.backend(machine=edge), digitalocean.droplet("jobs", plan="s-1vcpu", disk=google.disk(20))]
"#)]
fn union_two_vendors_build_sits_in_the_root_and_a_shape_one_vendor_builds_in_that_vendor(#[case] runner: Runner, #[case] paths: [&str; 3], #[case] calls: &str) -> Result<(), Unran> {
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
        &json!({ "machine": { "$ref": "#/$defs/Machine" } }),
        &json!([]),
        &json!({
            "Disk": disk("size", "zirbana/cloud/google"),
            "Id_machine": { "type": "string", "x-zirbana": { "kind": { "word": "machine", "part": "name" } } },
            "Machine": { "oneOf": [form("size", "Volume", "server", "zirbana/cloud/google"), form("plan", "Disk", "droplet", "zirbana/cloud/digitalocean")] },
            "Volume": disk("gigabytes", "zirbana/cloud/digitalocean"),
        }),
    );
    let built = written(runner.generate, &description)?.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    assert_eq!(built, paths.map(PathBuf::from), "a vendor two levels down, two folders down");
    assert_eq!(
        ran(runner, &description, calls, "")?,
        (
            json!([
                { "machine": { "id": "machine:edge", "size": "e2-small", "disk": { "gigabytes": 10 } } },
                { "id": "machine:jobs", "plan": "s-1vcpu", "disk": { "size": 20 } },
            ]),
            Vec::new()
        ),
        "the union both vendors build read off the root, each vendor's disk off its own module, and each vendor's builder taking the other's disk"
    );
    Ok(())
}

// --- [REFERENCES]

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { container, daemon, host, route } from "./generated/zirbana.ts";
const box = host("box");
const search = container("search", { hosts: [box], image: "<image>", on: box });
const first = daemon("first", { command: ["first"], peers: [search], watch: "none" });
export const document = [
    search, first, daemon("sync", { command: ["sync"], peers: [search], after: [first], spares: [box], watch: search }),
    route(search), route(search, undefined, "edge"), route(search, search, undefined, { note: "n" }),
];
"#, r#"
import { container, daemon, host } from "./generated/zirbana.ts";
const search = container("search", { hosts: [], image: "<image>", on: host("box") });
daemon("text", { command: ["text"], peers: ["container:search"] });
daemon("empty", { command: [], peers: [search] });
daemon("kind", { command: ["kind"], peers: [search], watch: host("box") });
"#, &[(4, "TS2322"), (5, "TS2322"), (6, "TS2322")])]
#[case::python(PYTHON, r#"
box = g.host("box")
search = g.container("search", hosts=[box], image="<image>", on=box)
first = g.daemon("first", command=["first"], peers=[search], watch="none")
document = [
    search, first, g.daemon("sync", command=("sync",), peers=[search], after=[first], spares=[box], watch=search),
    g.route(search), g.route(search, None, "edge"), g.route(search, search, note="n"),
]
"#, r#"
search = g.container("search", hosts=[], image="<image>", on=g.host("box"))
g.daemon("text", command=["text"], peers=["container:search"])
g.daemon("kind", command=["kind"], peers=[search], watch=g.host("box"))
"#, &[(3, "invalid-argument-type"), (4, "invalid-argument-type")])]
fn reference_takes_the_thing_a_builder_of_its_kind_returned_and_prints_its_identity(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[(u32, &str)],
) -> Result<(), Unran> {
    let kind = |word: &str| json!({ "type": "string", "x-zirbana": { "kind": { "word": word, "part": "name" } } });
    let identity = |id: &str| json!({ "$ref": format!("#/$defs/Id_{id}"), "x-zirbana": "identity" });
    let list = |id: &str, least: u64| json!({ "type": "array", "items": { "$ref": format!("#/$defs/Id_{id}") }, "minItems": least });
    let made = |id: &str, positional: Value, properties: Value, required: Value| {
        let builder = json!({ "builder": { "name": id, "module": "zirbana", "positional": positional } });
        json!({ "type": "object", "properties": properties, "required": required, "x-zirbana": builder })
    };
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Container": made(
                "container",
                json!(["id"]),
                json!({ "hosts": list("host", 0), "id": identity("container"), "image": { "type": "string" }, "on": { "$ref": "#/$defs/Id_host" } }),
                json!(["hosts", "id", "image", "on"]),
            ),
            "Daemon": made("daemon", json!(["id"]), json!({
                "after": list("daemon", 0),
                "command": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                "id": identity("daemon"),
                "peers": list("container", 1),
                "spares": list("host", 1),
                "watch": { "anyOf": [{ "$ref": "#/$defs/Id_container" }, { "const": "none", "type": "string" }, { "type": "null" }] },
            }), json!(["command", "id", "peers"])),
            "Host": made("host", json!(["key"]), json!({ "key": identity("host") }), json!(["key"])),
            "Id_container": kind("container"),
            "Id_daemon": kind("daemon"),
            "Id_host": kind("host"),
            "Route": made("route", json!(["target", "fallback", "label"]), json!({
                "fallback": { "$ref": "#/$defs/Id_container" },
                "label": { "type": "string" },
                "note": { "type": "string" },
                "release": { "type": "string", "x-zirbana": { "fill": "version" } },
                "target": { "$ref": "#/$defs/Id_container" },
            }), json!(["release", "target"])),
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                { "id": "container:search", "hosts": ["host:box"], "image": "<image>", "on": "host:box" },
                { "id": "daemon:first", "command": ["first"], "peers": ["container:search"], "watch": "none" },
                { "id": "daemon:sync", "command": ["sync"], "peers": ["container:search"], "after": ["daemon:first"], "spares": ["host:box"], "watch": "container:search" },
                { "target": "container:search", "release": RELEASE },
                { "target": "container:search", "label": "edge", "release": RELEASE },
                { "target": "container:search", "fallback": "container:search", "note": "n", "release": RELEASE },
            ]),
            owned(refused)
        ),
        "an identity printed `<kind>:<name>` from the name its builder takes, each thing a field refers to, alone, in a list, in a list of at least one, beside \
         a word of a union, or by position, printed as its identity, an optional positional left out, and of the wrong calls, an identity as text where its \
         thing is wanted, a thing of another kind, and in TypeScript an empty list of at least one, each refused"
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
"#, "import { route } from \"./generated/zirbana.ts\";\nroute(\"zone:example.com\");\n", &[(2, "TS2345")])]
#[case::python(PYTHON, r#"
zone = g.cloudflare.zone
document = [
    g.route(zone("example.com"), mirrors=[g.route53.zone("example.org")], spare=g.route53.zone("example.dev")),
    g.route(g.route53.zone("example.net"), fallback=zone("example.io"), spare="none"),
]
"#, "\ng.route(\"zone:example.com\")\n", &[(2, "invalid-argument-type")])]
fn reference_to_a_thing_its_builder_tags_reads_the_identity_under_the_tag(#[case] runner: Runner, #[case] calls: &str, #[case] wrong: &str, #[case] refused: &[(u32, &str)]) -> Result<(), Unran> {
    let zone = json!({ "$ref": "#/$defs/Id_zone" });
    let tagged = |tag: &str, module: &str| {
        json!({
            "type": "object",
            "properties": { tag: { "$ref": "#/$defs/HeldZone" } },
            "required": [tag],
            "x-zirbana": { "builder": { "name": "zone", "module": module, "positional": ["id"] } },
        })
    };
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "HeldZone": { "type": "object", "properties": { "id": { "$ref": "#/$defs/Id_zone", "x-zirbana": "identity" } }, "required": ["id"] },
            "Id_zone": { "type": "string", "x-zirbana": { "kind": { "word": "zone", "part": "name" } } },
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
            "Zone": { "oneOf": [tagged("cloudflare.zone", "zirbana/cloudflare"), tagged("route53.zone", "zirbana/route53")] },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                { "zone": "zone:example.com", "mirrors": ["zone:example.org"], "spare": "zone:example.dev" },
                { "zone": "zone:example.net", "fallback": "zone:example.io", "spare": "none" },
            ]),
            owned(refused)
        ),
        "a zone either vendor's builder tags, its identity read under whichever tag it holds, alone, in a list, or beside a word of a union, and of the \
         wrong calls, a zone's identity as text, refused"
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
    "TypeError: container(): `on` takes host as a builder returned it, and was given 'box'",
    "TypeError: container(): `on` takes host as a builder returned it, and was given { id: 'host:box' }",
    "TypeError: container(): `on` takes host as a builder returned it, and was given { id: 'container:other' }",
    "TypeError: instance(): `part` takes cache or bucket uncalled, and was given 'cache'",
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
    "container(): `on` takes host as a builder returned it, and was given 'box'",
    "container(): `on` takes host as a builder returned it, and was given {'id': 'host:box'}",
    "container(): `on` takes host as a builder returned it, and was given {'id': 'container:other', 'on': None}",
    "instance(): `part` takes cache or bucket uncalled, and was given 'cache'",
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
            "Id_container": { "type": "string", "x-zirbana": { "kind": { "word": "container", "part": "name" } } },
            "Id_host": { "type": "string", "x-zirbana": { "kind": { "word": "host", "part": "name" } } },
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
        "text, a record no builder returned, and a thing of another kind where a host is wanted, and text where a builder is taken uncalled, each refused \
         at the call naming its builder and field, beside a host a builder returned, printed as its identity"
    );
    Ok(())
}

#[test]
fn union_step_takes_a_plain_member_and_a_list_of_its_members_and_refuses_any_other_value_naming_each_it_takes() -> Result<(), Unran> {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let tagged = json!({ "type": "object", "properties": { "queue": { "$ref": "#/$defs/Queue" } }, "required": ["queue"] });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Form": { "enum": ["r2"], "type": "string" },
            "Id_machine": { "type": "string", "x-zirbana": { "kind": { "word": "machine", "part": "name" } } },
            "Machine": {
                "type": "object",
                "properties": { "id": { "$ref": "#/$defs/Id_machine", "x-zirbana": "identity" } },
                "required": ["id"],
                "x-zirbana": built("machine", json!(["id"])),
            },
            "Place": {
                "type": "object",
                "properties": {
                    "on": {
                        "anyOf": [
                            { "$ref": "#/$defs/Id_machine" },
                            { "type": "array", "items": { "$ref": "#/$defs/Id_machine" } },
                            { "$ref": "#/$defs/Form" },
                        ],
                    },
                    "serves": { "type": "array", "items": { "anyOf": [{ "$ref": "#/$defs/Id_machine" }, tagged] }, "minItems": 1 },
                },
                "required": ["on"],
                "x-zirbana": built("place", json!(["on"])),
            },
            "Queue": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
            "Request": {
                "oneOf": [{
                    "type": "object",
                    "properties": { "queue": { "$ref": "#/$defs/Queue" } },
                    "required": ["queue"],
                    "x-zirbana": built("queue", json!(["name"])),
                }],
            },
        }),
    );
    let calls = r#"
import { machine, place, queue } from "./generated/zirbana.ts";
const refused = (call: () => unknown): string => { try { call(); return "accepted"; } catch (error) { return String(error); } };
const box = machine("box");
export const document = [
    place(box), place([box]), place("r2"), place(box, { serves: [queue("jobs"), box] }), place(box, { serves: [] as never }),
    refused(() => place("machine:box" as never)), refused(() => place(box, { serves: [{ queue: { name: "jobs" } }] })),
];
"#;
    assert_eq!(
        ran(TYPESCRIPT, &description, calls, "")?,
        (
            json!([
                { "on": "machine:box" },
                { "on": ["machine:box"] },
                { "on": "r2" },
                { "on": "machine:box", "serves": [{ "queue": { "name": "jobs" } }, "machine:box"] },
                { "on": "machine:box", "serves": [] },
                "TypeError: place(): `on` takes machine as a builder returned it, `r2`, or a list, each machine as a builder returned it or `r2`, \
                 and was given 'machine:box'",
                "TypeError: place(): `serves` takes machine as a builder returned it or a record under `queue` as a builder returned it, \
                 and was given { queue: { name: 'jobs' } }",
            ]),
            Vec::new()
        ),
        "a thing, a list of things, a word of the union, and a tagged record a builder returned each taken, an empty list of at least one left \
         for the document to refuse at its path, and an identity as text and a tagged record no builder returned each refused at the call \
         naming what the field takes"
    );
    let python = r#"
from collections.abc import Callable
from typing import cast
def refused(call: Callable[[], object]) -> str:
    try:
        call()
    except TypeError as error:
        return str(error)
    return "accepted"
box = g.machine("box")
document = [
    g.place(box), g.place([box]), g.place("r2"),
    refused(lambda: g.place(cast(g.Machine, "machine:box"))), refused(lambda: g.place(box, serves=[cast(g.Machine, [box])])),
]
"#;
    assert_eq!(
        ran(PYTHON, &description, python, "")?,
        (
            json!([
                { "on": "machine:box" },
                { "on": ["machine:box"] },
                { "on": "r2" },
                "place(): `on` takes machine as a builder returned it, `r2`, or a list, each machine as a builder returned it or `r2`, \
                 and was given 'machine:box'",
                "place(): `serves` takes machine as a builder returned it or a record under `queue` as a builder returned it, \
                 and was given [{'id': 'machine:box'}]",
            ]),
            Vec::new()
        ),
        "a list of the union's members taken where the union holds a list, and a list refused where it holds none, \
         naming the list clause alone where it applies"
    );
    Ok(())
}

// --- [WORDS]

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend, queue, receive, type Queue } from "./generated/zirbana.ts";
const uploads = queue("uploads", { retention: "7d" });
const mail: { readonly queue: Queue } = queue({ retention: "1d" });
export const document = [backend({ needs: { jobs: queue(), mail, thumbs: queue("thumbs"), uploads, empty: queue({}) } }), receive(uploads)];
"#, r#"
import { queue, receive } from "./generated/zirbana.ts";
queue({ name: "uploads" });
queue("uploads", "7d");
queue({ retention: 7 });
receive(queue({ retention: "1d" }));
"#, &[(3, "TS2769"), (4, "TS2559"), (5, "TS2769"), (6, "TS2345")])]
#[case::python(PYTHON, r#"
uploads = g.queue("uploads", retention="7d")
mail: g.RequestQueue = g.queue(retention="1d")
document = [g.backend(needs={"jobs": g.queue(), "mail": mail, "thumbs": g.queue("thumbs"), "uploads": uploads, "empty": g.queue(retention=None)}), g.receive(uploads)]
"#, r#"
g.queue(name="uploads")
g.queue("uploads", "7d")
g.queue(retention=7)
g.receive(g.queue(retention="1d"))
"#, &[(2, "no-matching-overload"), (3, "no-matching-overload"), (4, "no-matching-overload"), (5, "invalid-argument-type")])]
fn builder_of_a_word_and_a_record_of_one_tag_returns_the_word_where_its_one_argument_and_every_option_are_absent(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[(u32, &str)],
) -> Result<(), Unran> {
    let description = rooted(
        &json!({ "needs": { "type": ["object", "null"], "additionalProperties": { "$ref": "#/$defs/Request" } } }),
        &json!([]),
        &json!({
            "Queue": { "type": "object", "properties": { "name": { "type": ["string", "null"] }, "retention": { "type": "string" } } },
            "Receive": {
                "type": "object",
                "properties": {
                    "queue": { "type": "object", "properties": { "queue": { "$ref": "#/$defs/Queue", "required": ["name"] } }, "required": ["queue"] },
                },
                "required": ["queue"],
                "x-zirbana": { "builder": { "name": "receive", "module": "zirbana", "positional": ["queue"] } },
            },
            "Request": {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": { "queue": { "$ref": "#/$defs/Queue" } },
                        "required": ["queue"],
                        "x-zirbana": { "builder": { "name": "queue", "module": "zirbana", "positional": ["name"] } },
                    },
                    { "const": "queue", "type": "string" },
                ],
            },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                {
                    "needs": {
                        "jobs": "queue",
                        "mail": { "queue": { "retention": "1d" } },
                        "thumbs": { "queue": { "name": "thumbs" } },
                        "uploads": { "queue": { "name": "uploads", "retention": "7d" } },
                        "empty": "queue",
                    },
                },
                { "queue": { "queue": { "name": "uploads", "retention": "7d" } } },
            ]),
            owned(refused)
        ),
        "the word with no argument and no option, the record holding the name, the options, or both, typed as that record where an option is passed alone, \
         and of the wrong calls, the argument as an option, an option by position, an option of another type, and a queue of no name where a reference \
         requires one, each refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
export const document = backend({ database: cloudflare.d1(), forms: [cloudflare.r2(), "backblaze.b2"], primary: cloudflare.d1("main"), store: cloudflare.r2("") });
"#, r#"
import { backend } from "./generated/zirbana.ts";
import { cloudflare } from "./generated/zirbana/cloudflare.ts";
backend({ store: cloudflare.r2() });
backend({ forms: [cloudflare.r2("state")] });
"#, &[(4, "TS2322"), (5, "TS2322")])]
#[case::python(PYTHON, r#"
r2, d1 = g.cloudflare.r2, g.cloudflare.d1
document = g.backend(database=d1(), forms=[r2(), "backblaze.b2"], primary=d1("main"), store=r2(""))
"#, r#"
r2 = g.cloudflare.r2
g.backend(store=r2())
g.backend(forms=[r2("state")])
"#, &[(3, "invalid-argument-type"), (4, "invalid-argument-type")])]
fn builder_of_a_word_of_one_shape_and_a_record_of_another_returns_the_record_where_its_argument_is_given(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[(u32, &str)],
) -> Result<(), Unran> {
    let builder = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana/cloudflare", "positional": positional } });
    let tagged = |name: &str, shape: &str, positional: &str| {
        let tag = format!("cloudflare.{name}");
        json!({
            "oneOf": [{
                "type": "object",
                "properties": { tag.clone(): { "$ref": format!("#/$defs/{shape}") } },
                "required": [tag],
                "x-zirbana": builder(name, json!([positional])),
            }],
        })
    };
    let description = rooted(
        &json!({
            "database": { "$ref": "#/$defs/Database" },
            "forms": { "type": "array", "items": { "$ref": "#/$defs/Form" } },
            "primary": { "$ref": "#/$defs/Primary" },
            "store": { "$ref": "#/$defs/Bucket" },
        }),
        &json!([]),
        &json!({
            "Bucket": tagged("r2", "R2", "bucket"),
            "D1": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
            "Database": { "oneOf": [{ "const": "cloudflare.d1", "type": "string", "x-zirbana": builder("d1", json!([])) }] },
            "Form": { "oneOf": [{ "const": "cloudflare.r2", "type": "string", "x-zirbana": builder("r2", json!([])) }, { "const": "backblaze.b2", "type": "string" }] },
            "Primary": tagged("d1", "D1", "name"),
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
                "store": { "cloudflare.r2": { "bucket": "" } },
            }),
            owned(refused)
        ),
        "one `r2` returning the word of `Form` with no bucket and the record of `Bucket` with any bucket, an empty one included, one `d1` of a word whose \
         shape the reader meets first, a word no builder makes stated as text, and of the wrong calls, the word where a bucket is wanted and the record \
         where a form is wanted, each refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { bucket, cache, instance, postgres } from "./generated/zirbana.ts";
import { aws } from "./generated/zirbana/aws.ts";
import { digitalocean } from "./generated/zirbana/digitalocean.ts";
export const document = [
    instance(postgres, "main", { standby: cache, vendor: aws.server }), instance(cache, "sessions", { spare: postgres, standby: "none", vendor: digitalocean.server }),
    instance(bucket, "files"),
    aws.rack(cache),
];
"#, r#"
import { instance, postgres, queue } from "./generated/zirbana.ts";
instance(queue, "jobs");
instance("postgres", "main");
instance(postgres(), "main");
"#, &[(3, "TS2345"), (4, "TS2345"), (5, "TS2345")])]
#[case::python(PYTHON, r#"
document = [
    g.instance(g.postgres, "main", standby=g.cache, vendor=g.aws.server), g.instance(g.cache, "sessions", spare=g.postgres, standby="none", vendor=g.digitalocean.server),
    g.instance(g.bucket, "files"),
    g.aws.rack(g.cache),
]
"#, r#"
g.instance(g.queue, "jobs")
g.instance("postgres", "main")
g.instance(g.postgres(), "main")
"#, &[(2, "invalid-argument-type"), (3, "invalid-argument-type"), (4, "invalid-argument-type")])]
fn builder_passed_uncalled_where_a_field_takes_the_word_it_makes_prints_that_word(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[(u32, &str)],
) -> Result<(), Unran> {
    let built = |name: &str, module: &str, positional: Value| json!({ "builder": { "name": name, "module": module, "positional": positional } });
    let word = |word: &str, name: &str, module: &str| json!({ "const": word, "type": "string", "x-zirbana": built(name, module, json!([])) });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Id_instance": { "type": "string", "x-zirbana": { "kind": { "word": "instance", "part": "name" } } },
            "Instance": {
                "type": "object",
                "properties": {
                    "id": { "$ref": "#/$defs/Id_instance", "x-zirbana": "identity" },
                    "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } },
                    "spare": { "anyOf": [{ "$ref": "#/$defs/Part" }, { "type": "null" }], "x-zirbana": { "uncalled": "Request" } },
                    "standby": { "anyOf": [{ "const": "cache", "type": "string", "x-zirbana": { "uncalled": "Request" } }, { "const": "none", "type": "string" }, { "type": "null" }] },
                    "vendor": { "anyOf": [{ "$ref": "#/$defs/Vendor" }, { "type": "null" }], "x-zirbana": { "uncalled": "Server" } },
                },
                "required": ["id", "part"],
                "x-zirbana": built("instance", "zirbana", json!(["part", "id"])),
            },
            "Part": { "enum": ["postgres", "bucket", "cache"], "type": "string" },
            "Rack": {
                "type": "object",
                "properties": { "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } } },
                "required": ["part"],
                "x-zirbana": built("rack", "zirbana/aws", json!(["part"])),
            },
            "Request": {
                "oneOf": [
                    { "type": "object", "properties": { "postgres": { "type": "object", "properties": {} } }, "required": ["postgres"], "x-zirbana": built("postgres", "zirbana", json!([])) },
                    word("bucket", "bucket", "zirbana"),
                    word("cache", "cache", "zirbana"),
                    word("queue", "queue", "zirbana"),
                ],
            },
            "Server": { "oneOf": [word("aws.server", "server", "zirbana/aws"), word("digitalocean.server", "server", "zirbana/digitalocean")] },
            "Vendor": { "enum": ["aws.server", "digitalocean.server"], "type": "string" },
        }),
    );
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                { "part": "postgres", "id": "instance:main", "standby": "cache", "vendor": "aws.server" },
                { "part": "cache", "id": "instance:sessions", "spare": "postgres", "standby": "none", "vendor": "digitalocean.server" },
                { "part": "bucket", "id": "instance:files" },
                { "part": "cache" },
            ]),
            owned(refused)
        ),
        "each request builder passed uncalled, printed as the word its form is tagged by, an optional one left out, one beside a word of a union, two vendors' \
         builders of one name each printed as its own word, and a vendor's builder taking the root's, and of the wrong calls, a builder of a word the field does not hold, the word as \
         text, and the builder called, each refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { activity, backend, ephemeral, expiring, file, node, pair, stop, wrap, type Lifetime, type Nothing } from "./generated/zirbana.ts";
const time: string = expiring("2d").expiring.time;
const stable: Lifetime = "stable";
const nothing: Nothing = null;
export const document = [
    node("./apps/docs"), pair({ pair: { host: "db" } }), wrap({ package: { folder: "./sql" } }), file("./bin/sync"),
    ephemeral(), expiring(time), expiring("2d", { renew: activity() }), stable, stop("TERM"), nothing,
    backend({ keep: { attempts: "unlimited", cpus: 2, pids: 64, public: false, signal: "TERM" } }), backend({ keep: { attempts: 3 } }), backend(),
];
"#, r#"
import { backend, expiring, type Lifetime } from "./generated/zirbana.ts";
expiring("2d", { renew: "traffic" });
const lifetime: Lifetime = "forever";
backend({ keep: { signal: "KILL" } });
backend({ keep: { cpus: "2" } });
backend({ keep: { restart: "never" } });
backend({ keep: { public: "false" } });
"#, &[(3, "TS2322"), (4, "TS2322"), (5, "TS2322"), (6, "TS2322"), (7, "TS2353"), (8, "TS2322")])]
#[case::python(PYTHON, r#"
time: str = g.expiring("2d")["expiring"]["time"]
stable: g.Lifetime = "stable"
nothing: g.Nothing = None
document = [
    g.node("./apps/docs"), g.pair(pair={"host": "db"}), g.wrap(package={"folder": "./sql"}), g.file("./bin/sync"),
    g.ephemeral(), g.expiring(time), g.expiring("2d", renew=g.activity()), stable, g.stop("TERM"), nothing,
    g.backend(keep={"attempts": "unlimited", "cpus": 2, "pids": 64, "public": False, "signal": "TERM"}), g.backend(keep={"attempts": 3}), g.backend(),
]
"#, r#"
g.expiring("2d", renew="traffic")
lifetime: g.Lifetime = "forever"
g.backend(keep={"signal": "KILL"})
g.backend(keep={"cpus": "2"})
g.backend(keep={"restart": "never"})
g.backend(keep={"public": "false"})
"#, &[
    (2, "invalid-argument-type"),
    (3, "invalid-assignment"),
    (4, "invalid-argument-type"),
    (4, "invalid-argument-type"),
    (5, "invalid-argument-type"),
    (5, "invalid-argument-type"),
    (6, "invalid-argument-type"),
    (6, "unknown-typed-dict-constructor-key"),
    (7, "invalid-argument-type"),
    (7, "invalid-argument-type"),
])]
fn form_of_a_union_is_tagged_by_its_key_and_each_word_count_and_record_is_checked_where_a_writer_states_it(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[(u32, &str)],
) -> Result<(), Unran> {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let description = rooted(
        &json!({ "keep": { "anyOf": [{ "$ref": "#/$defs/Keep" }, { "type": "null" }] } }),
        &json!([]),
        &json!({
            "Action": { "oneOf": [{ "type": "object", "properties": { "stop": { "$ref": "#/$defs/Signal" } }, "required": ["stop"], "x-zirbana": built("stop", json!(["stop"])) }] },
            "Attempts": { "anyOf": [{ "const": "unlimited", "type": "string" }, { "minimum": 1, "type": "integer" }] },
            "Base": { "oneOf": [{ "type": "object", "properties": { "node": { "$ref": "#/$defs/Package" } }, "required": ["node"], "x-zirbana": built("node", json!(["folder"])) }] },
            "Binary": {
                "oneOf": [
                    { "const": "present", "type": "string" },
                    { "type": "object", "properties": { "file": { "type": "string" } }, "required": ["file"], "x-zirbana": built("file", json!(["file"])) },
                ],
            },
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
            "Nothing": { "type": "null" },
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
                null,
                { "keep": { "attempts": "unlimited", "cpus": 2, "pids": 64, "public": false, "signal": "TERM" } },
                { "keep": { "attempts": 3 } },
                {},
            ]),
            owned(refused)
        ),
        "a form whose one key holds a record, named or in place, tagged by it, a record of one record field and a form of one plain field left as they are, \
         a form of no field its word, a word no builder makes stated as text, a form taking a closed word by position untagged, `null` its own shape and \
         leaving each field optional wherever it is listed, and of the wrong calls, a word outside its set, text for a count or a truth, and a key no field \
         holds, each refused"
    );
    Ok(())
}

// --- [ROWS]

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
"#, &[(4, "TS2339"), (5, "TS2345"), (6, "TS18048"), (6, "TS2379"), (6, "TS4111")])]
#[case::python(PYTHON, r#"
portfolio = g.app("portfolio", processes={"web": {"port": 3000}, "work": {"entry": "w.js"}})
row: g.Process = {"port": 1}
first, second = g.app("first", processes={"web": row}), g.app("second", processes={"web": row})
crons = g.app("crons", tasks={"nightly": {"entry": "n.js"}})
try:
    g.place({"port": 1}, "box")
except TypeError as error:
    assert str(error) == "place(): `process` takes a row as a builder returned it, and was given {'port': 1}", error
else:
    raise AssertionError("a row no app returned is refused at the call")
document = [
    portfolio, g.place(portfolio["processes"]["work"], "box"), g.place(first["processes"]["web"], "one"), g.place(second["processes"]["web"], "two"),
    g.route(portfolio["processes"]["web"]), g.route(g.container("search")), g.place(crons["tasks"]["nightly"], "box"),
]
"#, "\ng.place(g.app(\"bare\")[\"processes\"][\"web\"], \"box\")\n", &[(2, "not-subscriptable")])]
fn builder_attaches_a_reference_to_each_row_of_a_map_and_a_field_taking_one_prints_it(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[(u32, &str)],
) -> Result<(), Unran> {
    let identity = |id: &str| json!({ "$ref": format!("#/$defs/Id_{id}"), "x-zirbana": "identity" });
    let made = |id: &str, properties: Value| {
        let builder = json!({ "builder": { "name": id, "module": "zirbana", "positional": ["id"] } });
        json!({ "type": "object", "properties": properties, "required": ["id"], "x-zirbana": builder })
    };
    let rows = json!({ "type": "object", "additionalProperties": { "$ref": "#/$defs/Process" }, "x-zirbana": { "attach": "ProcessReference" } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "App": made("app", json!({ "id": identity("app"), "processes": rows, "tasks": rows })),
            "Container": made("container", json!({ "id": identity("container") })),
            "Id_app": { "type": "string", "x-zirbana": { "kind": { "word": "app", "part": "name" } } },
            "Id_container": { "type": "string", "x-zirbana": { "kind": { "word": "container", "part": "name" } } },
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
            owned(refused)
        ),
        "the app printed with no reference, each place and route printing the reference of its row and leaving out one not passed, one row passed to two \
         apps holding each app's, a container beside it printed as its identity, a row of a second map passed without the first, in Python a row no app \
         returned refused at the call naming builder and field, and of the wrong calls, a process of an app stating none, and in TypeScript a process its app \
         does not declare and a row no app returned, each refused"
    );
    Ok(())
}

#[rstest]
#[case::typescript(TYPESCRIPT, r#"
import { app, node, postgres, receive, secret, setting, type Package } from "./generated/zirbana.ts";
const [apiUrl, twice] = [setting("https://api.example.com"), setting("info")];
const [key, token] = [secret(), secret()];
const [ledger, warehouse] = [postgres(), postgres()];
const ingest: Package = { folder: "./apps/ingest", env: { API_URL: apiUrl, NAMED: "apiUrl" } };
const shared = node("./apps/portfolio", { env: { API_URL: apiUrl, COPY: setting("https://api.example.com"), LEVEL: twice, LOOSE: setting("loose") } });
export const document = [
    app("portfolio", shared, {
        settings: { apiUrl, debug: twice, info: twice }, needs: { ledger, warehouse, invoices: receive({ database: ledger }), bare: receive() },
    }),
    app("mirror", shared, { settings: { url: apiUrl }, needs: { invoices: receive({ database: postgres() }) } }),
    app("ingest", { python: ingest }),
    app("vault", node("./apps/vault", { env: { KEY: key, INLINE: secret() } }), { settings: { key, token } }),
];
"#, "import { node, receive } from \"./generated/zirbana.ts\";\nnode(\"./apps/docs\", { env: { API_URL: \"apiUrl\" } });\nreceive({ database: \"ledger\" });\n", &[(2, "TS2322"), (3, "TS2322")])]
#[case::python(PYTHON, r#"
api_url, twice = g.setting("https://api.example.com"), g.setting("info")
key, token = g.secret(), g.secret()
ledger, warehouse = g.postgres(), g.postgres()
ingest: g.Package = {"folder": "./apps/ingest", "env": {"API_URL": api_url, "NAMED": "apiUrl"}}
shared = g.node("./apps/portfolio", env={"API_URL": api_url, "COPY": g.setting("https://api.example.com"), "LEVEL": twice, "LOOSE": g.setting("loose")})
document = [
    g.app(
        "portfolio", shared, settings={"apiUrl": api_url, "debug": twice, "info": twice},
        needs={"ledger": ledger, "warehouse": warehouse, "invoices": g.receive(database=ledger), "bare": g.receive()},
    ),
    g.app("mirror", shared, settings={"url": api_url}, needs={"invoices": g.receive(database=g.postgres())}),
    g.app("ingest", {"python": ingest}),
    g.app("vault", g.node("./apps/vault", env={"KEY": key, "INLINE": g.secret()}), settings={"key": key, "token": token}),
]
"#, "\ng.node(\"./apps/docs\", env={\"API_URL\": \"apiUrl\"})\ng.receive(database=\"ledger\")\n", &[(2, "invalid-argument-type"), (3, "invalid-argument-type")])]
fn builder_prints_the_key_of_the_one_value_of_its_map_that_is_the_object_a_keyed_field_holds(
    #[case] runner: Runner,
    #[case] calls: &str,
    #[case] wrong: &str,
    #[case] refused: &[(u32, &str)],
) -> Result<(), Unran> {
    let package = json!({ "$ref": "#/$defs/Package" });
    let form = |name: &str, positional: Value, fields: Value| {
        json!({
            "type": "object",
            "properties": { name: { "type": "object", "properties": fields } },
            "required": [name],
            "x-zirbana": { "builder": { "name": name, "module": "zirbana", "positional": positional } },
        })
    };
    let description = rooted(
        &json!({ "apps": { "type": "array", "items": { "$ref": "#/$defs/App" } } }),
        &json!([]),
        &json!({
            "App": {
                "type": "object",
                "properties": {
                    "id": { "$ref": "#/$defs/Id_app", "x-zirbana": "identity" },
                    "needs": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Request" } },
                    "settings": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Setting" } },
                    "source": { "$ref": "#/$defs/Source" },
                },
                "required": ["id", "source"],
                "x-zirbana": { "builder": { "name": "app", "module": "zirbana", "positional": ["id", "source"] } },
            },
            "Id_app": { "type": "string", "x-zirbana": { "kind": { "word": "app", "part": "name" } } },
            "Package": {
                "type": "object",
                "properties": { "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } }, "folder": { "type": "string" } },
                "required": ["folder"],
            },
            "Request": { "oneOf": [form("postgres", json!([]), json!({})), form("receive", json!([]), json!({ "database": { "type": "string", "x-zirbana": { "key": "needs" } } }))] },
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
    );
    let env = |key: &str| json!({ "API_URL": key, "COPY": { "setting": "https://api.example.com" }, "LEVEL": { "setting": "info" }, "LOOSE": { "setting": "loose" } });
    assert_eq!(
        ran(runner, &description, calls, wrong)?,
        (
            json!([
                {
                    "id": "app:portfolio",
                    "settings": { "apiUrl": { "setting": "https://api.example.com" }, "debug": { "setting": "info" }, "info": { "setting": "info" } },
                    "needs": {
                        "ledger": { "postgres": {} },
                        "warehouse": { "postgres": {} },
                        "invoices": { "receive": { "database": "ledger" } },
                        "bare": { "receive": {} },
                    },
                    "source": { "node": { "folder": "./apps/portfolio", "env": env("apiUrl") } },
                },
                {
                    "id": "app:mirror",
                    "settings": { "url": { "setting": "https://api.example.com" } },
                    "needs": { "invoices": { "receive": { "database": { "postgres": {} } } } },
                    "source": { "node": { "folder": "./apps/portfolio", "env": env("url") } },
                },
                {
                    "id": "app:ingest",
                    "source": {
                        "python": { "folder": "./apps/ingest", "env": { "API_URL": { "setting": "https://api.example.com" }, "NAMED": "apiUrl" } },
                    },
                },
                {
                    "id": "app:vault",
                    "settings": { "key": "secret", "token": "secret" },
                    "source": { "node": { "folder": "./apps/vault", "env": { "KEY": "key", "INLINE": "secret" } } },
                },
            ]),
            owned(refused)
        ),
        "the key of the one setting or need that is the same object, the value as passed where two keys, none, or only an equal object hold it, \
         each app keying its own copy of one source, a source a writer states whole typed to hold a key or a value, each call of a word's builder \
         its own value printed as that word, and of the wrong calls, a key as text where the value is wanted, each refused"
    );
    Ok(())
}

// --- [RECORDS]

#[test]
fn relational_database_reads_each_property_of_its_values_and_refuses_one_missing_or_malformed_by_name() -> Result<(), Unran> {
    let calls = r#"
import { relationalDatabase } from "./generated/zirbana.ts";
const refused = (call: () => unknown): string => { try { call(); return "accepted"; } catch (error) { return String(error); } };
const values = {
    HOST: "db.internal", PORT: "6432", USER: "shop", PASSWORD: "p4ss", DATABASE: "orders",
    URL: "postgres://url", POOL_URL: "postgres://pool", READ_URL: "postgres://read", TLS: "true",
};
const read = relationalDatabase(values);
const { HOST: _, ...hostless } = values;
export const document = [
    read, [read.password, read.url, read.poolUrl, read.readUrl],
    [relationalDatabase({ ...values, PORT: "1" }).port, relationalDatabase({ ...values, PORT: "65535", TLS: "false" }).tls],
    refused(() => relationalDatabase({ ...values, PORT: "0", TLS: "yes" })), refused(() => relationalDatabase({ ...values, PORT: "65536" })),
    refused(() => relationalDatabase(hostless)),
];
"#;
    assert_eq!(
        ran(TYPESCRIPT, &rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({})), calls, "")?,
        (
            json!([
                {
                    "host": "db.internal", "port": 6432, "user": "shop", "database": "orders", "tls": true,
                    "password": "<hidden>", "url": "<hidden>", "poolUrl": "<hidden>", "readUrl": "<hidden>",
                },
                ["p4ss", "postgres://url", "postgres://pool", "postgres://read"],
                [1, false],
                "Error: relational-database values cannot be read: PORT holds \"0\", not a port from 1 to 65535, \
                 TLS holds \"yes\", not true or false",
                "Error: relational-database values cannot be read: PORT holds \"65536\", not a port from 1 to 65535",
                "Error: relational-database values cannot be read: HOST is not set",
            ]),
            Vec::new()
        ),
        "each property read as its kind, a secret one read whole and printed hidden, ports 1 and 65535 and TLS `false` taken, \
         and ports 0 and 65536, TLS other than `true` or `false`, and a missing property each refused by its property, \
         every refusal of one read in one error"
    );
    Ok(())
}

// --- [NAMES]

#[rstest]
#[case::typescript(
    TYPESCRIPT,
    r#"
import { backend, files, responseCache } from "./generated/zirbana.ts";
export const document = [
    backend("node"), backend("node", { "on-failure": "retry", "retry-on": "timeout" }), responseCache("debug", { Class: "hot" }),
    files({ path: "dist" }, { from: "node", "on-failure": "retry", base: { name: "web" } }), backend("node", { record: <record> }),
];
"#
)]
#[case::python(
    PYTHON,
    r#"
import inspect
kinds = {name: parameter.kind for name, parameter in inspect.signature(g.backend).parameters.items()}
keyword = inspect.Parameter.KEYWORD_ONLY
assert kinds == {"from_": inspect.Parameter.POSITIONAL_ONLY, "on_failure": keyword, "record": keyword, "retry_on": keyword}, kinds
document = [
    g.backend("node"), g.backend("node", on_failure="retry", retry_on="timeout"), g.response_cache("debug", class_="hot"),
    g.files({"path": "dist"}, from_="node", on_failure="retry", base={"name": "web"}), g.backend("node", record=<record>),
]
"#
)]
fn names_follow_each_languages_spelling_and_every_key_stays_the_key_of_its_record(#[case] runner: Runner, #[case] calls: &str) -> Result<(), Unran> {
    let keys = "False None True and as assert async await break class continue def del elif else except finally for from global \
                if import in is lambda nonlocal not or pass raise return try while with yield"
        .split(' ')
        .chain(["", "1st", "__kept__", "__secret", "on-failure", "v2"])
        .collect::<Vec<_>>();
    let record = Value::Object(keys.iter().map(|key| ((*key).to_owned(), json!(key))).collect());
    let description = json!({
        "title": "Document",
        "type": "object",
        "properties": { "from": { "type": "string" }, "on-failure": { "type": "string" }, "record": { "$ref": "#/$defs/Record" }, "retry-on": { "type": "string" } },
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
            "Record": { "type": "object", "properties": keys.iter().map(|key| ((*key).to_owned(), json!({ "type": "string" }))).collect::<serde_json::Map<_, _>>(), "required": keys },
            "Source": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
        },
    });
    assert_eq!(
        ran(runner, &description, &calls.replace("<record>", &record.to_string()), "")?,
        (
            json!([
                { "from": "node" },
                { "from": "node", "on-failure": "retry", "retry-on": "timeout" },
                { "logLevel": "debug", "Class": "hot" },
                { "folder": { "path": "dist" }, "base": { "name": "web" }, "from": "node", "on-failure": "retry" },
                { "from": "node", "record": record },
            ]),
            Vec::new()
        ),
        "each builder and parameter named as its language names one, in Python snake case, an underscore after a keyword, a key no name spells taken as a \
         name, positional fields positional-only and options keyword-only, and every key, a keyword, an identifier, or none, typed and printed as written"
    );
    Ok(())
}

// --- [DOCS]

proptest! {
    #[test]
    fn doc_of_any_text_closes_only_the_comments_the_generator_writes(text in "[a-z */\\\\\n\r]{1,40}") {
        let description = rooted(&json!({ "backend": { "description": text, "type": "string" } }), &json!(["backend"]), &json!({}));
        let built = written(typescript::builders::modules, &description)?;
        prop_assert_eq!(built.iter().map(|(_, module)| module.matches("*/").count()).collect::<Vec<_>>(), [3], "one module, holding the root's comment, the field's, and the builder's");
    }
}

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
assert g.Document.__doc__ == 'Backend "tools", ending in \\', g.Document.__doc__
assert g.backend.__doc__ == 'Backend "tools", ending in \\\n\nArgs:\n    backend: Name, in """quotes""", ending in \\\n        Unique per account.\n', g.backend.__doc__
assert g.Empty.__doc__ == "No fields.", g.Empty.__doc__
assert g.Blank.__doc__ is None, g.Blank.__doc__
assert g.bare.__doc__ is None, g.bare.__doc__
document = g.backend("tools")
"#;
    assert_eq!(
        ran(PYTHON, &description, calls, "")?,
        (json!({ "backend": "tools" }), Vec::new()),
        "each quote and backslash of a doc kept in its docstring, of one line or of many, each line of a parameter's doc a line of its entry under `Args`,, a \
         record of no field holding its doc alone or nothing where its doc holds no text, and a builder of no doc holding no docstring"
    );
    Ok(())
}

// --- [REFUSALS]

#[rstest]
#[case::positional_field_the_shape_lacks(
    typescript::builders::modules,
    rooted(&json!({ "schema": { "type": "string", "x-zirbana": { "fill": "version" } } }), &json!(["backend"]), &json!({})),
    ("backend", "backend", Fault::Absent),
)]
#[case::positional_field_a_word_lacks(
    typescript::builders::modules,
    rooted(&json!({ "mode": { "$ref": "#/$defs/Mode" } }), &json!([]), &json!({
        "Mode": { "oneOf": [{ "const": "on", "type": "string", "x-zirbana": { "builder": { "name": "on", "module": "zirbana", "positional": ["missing"] } } }] },
    })),
    ("on", "missing", Fault::Absent),
)]
#[case::positional_field_the_kernel_fills(
    typescript::builders::modules,
    rooted(&json!({ "schema": { "type": "string", "x-zirbana": { "fill": "version" } } }), &json!(["schema"]), &json!({})),
    ("backend", "schema", Fault::Filled),
)]
#[case::positional_listed_twice(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend", "backend"]), &json!({})),
    ("backend", "backend", Fault::Duplicate),
)]
#[case::required_option_after_an_optional_positional(
    typescript::builders::modules,
    json!({
        "title": "Document",
        "type": "object",
        "properties": { "image": { "type": "string" }, "label": { "type": "string" } },
        "required": ["image"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["label"] } },
    }),
    ("backend", "image", Fault::Order),
)]
#[case::identity_the_builder_does_not_take_by_position(
    typescript::builders::modules,
    rooted(
        &json!({ "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" } }),
        &json!([]),
        &json!({ "Id_backend": { "type": "string", "x-zirbana": { "kind": { "word": "backend", "part": "name" } } } })
    ),
    ("backend", "id", Fault::Unnamed),
)]
#[case::identity_of_a_shape_holding_no_kind(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string", "x-zirbana": "identity" } }), &json!(["backend"]), &json!({})),
    ("backend", "backend", Fault::Kindless),
)]
#[case::key_naming_a_field_no_builder_holds(
    typescript::builders::modules,
    rooted(&json!({ "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } } }), &json!([]), &json!({})),
    ("backend", "env", Fault::Unkeyed),
)]
#[case::key_of_a_field_two_builders_hold_as_maps_of_different_values(
    typescript::builders::modules,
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
#[case::key_whose_values_hold_a_field_of_that_key_in_place(
    typescript::builders::modules,
    rooted(&json!({
        "settings": { "type": "object", "additionalProperties": {
            "type": "object",
            "properties": { "env": { "type": "object", "additionalProperties": { "type": "string" }, "x-zirbana": { "key": "settings" } } },
        } },
    }), &json!([]), &json!({})),
    ("backend", "settings", Fault::Recursive),
)]
#[case::attach_by_a_builder_that_tags_what_it_makes(
    typescript::builders::modules,
    rooted(&json!({ "store": { "$ref": "#/$defs/Store" } }), &json!([]), &json!({
        "Held": { "type": "object", "properties": { "backend": { "$ref": "#/$defs/Id_backend" }, "name": { "type": "string" } }, "required": ["backend", "name"] },
        "Id_backend": { "type": "string", "x-zirbana": { "kind": { "word": "backend", "part": "name" } } },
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
#[case::attach_by_a_builder_of_no_identity(
    typescript::builders::modules,
    rooted(&json!({ "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } } }), &json!([]), &json!({
        "Held": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
        "Row": { "type": "object", "properties": {} },
    })),
    ("backend", "rows", Fault::Unattached),
)]
#[case::attach_of_one_reference_to_rows_of_a_second_shape(
    typescript::builders::modules,
    rooted(&json!({ "machine": { "$ref": "#/$defs/Machine" } }), &json!([]), &json!({
        "First": { "type": "object", "properties": { "port": { "type": "integer" } } },
        "Held": { "type": "object", "properties": { "machine": { "$ref": "#/$defs/Id_machine" }, "name": { "type": "string" } }, "required": ["machine", "name"] },
        "Id_machine": { "type": "string", "x-zirbana": { "kind": { "word": "machine", "part": "name" } } },
        "Machine": {
            "oneOf": [
                {
                    "type": "object",
                    "properties": {
                        "id": { "$ref": "#/$defs/Id_machine", "x-zirbana": "identity" },
                        "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/First" }, "x-zirbana": { "attach": "Held" } },
                    },
                    "required": ["id"],
                    "x-zirbana": { "builder": { "name": "box", "module": "zirbana", "positional": ["id"] } },
                },
                {
                    "type": "object",
                    "properties": {
                        "id": { "$ref": "#/$defs/Id_machine", "x-zirbana": "identity" },
                        "rows": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Second" }, "x-zirbana": { "attach": "Held" } },
                    },
                    "required": ["id"],
                    "x-zirbana": { "builder": { "name": "rack", "module": "zirbana", "positional": ["id"] } },
                },
            ],
        },
        "Second": { "type": "object", "properties": { "entry": { "type": "string" } } },
    })),
    ("rack", "rows", Fault::Unattached),
)]
#[case::uncalled_word_no_builder_makes(
    typescript::builders::modules,
    rooted(&json!({ "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } } }), &json!([]), &json!({
        "Part": { "enum": ["cache", "valkey"], "type": "string" },
        "Request": { "oneOf": [{ "const": "cache", "type": "string", "x-zirbana": { "builder": { "name": "cache", "module": "zirbana", "positional": [] } } }] },
    })),
    ("backend", "part", Fault::Uncalled),
)]
#[case::uncalled_of_text(
    typescript::builders::modules,
    rooted(&json!({ "part": { "type": "string", "x-zirbana": { "uncalled": "Request" } } }), &json!([]), &json!({
        "Request": { "oneOf": [{ "const": "cache", "type": "string", "x-zirbana": { "builder": { "name": "cache", "module": "zirbana", "positional": [] } } }] },
    })),
    ("backend", "part", Fault::Uncalled),
)]
#[case::uncalled_items_of_a_list(
    typescript::builders::modules,
    rooted(&json!({ "parts": { "type": "array", "items": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } } } }), &json!([]), &json!({
        "Part": { "enum": ["cache"], "type": "string" },
        "Request": { "oneOf": [{ "const": "cache", "type": "string", "x-zirbana": { "builder": { "name": "cache", "module": "zirbana", "positional": [] } } }] },
    })),
    ("backend", "parts", Fault::Uncalled),
)]
#[case::positional_word_javascript_reserves(typescript::builders::modules, rooted(&json!({ "class": { "type": "string" } }), &json!(["class"]), &json!({})), ("backend", "class", Fault::Unspelled))]
#[case::positional_key_no_identifier(typescript::builders::modules, rooted(&json!({ "max-size": { "type": "string" } }), &json!(["max-size"]), &json!({})), ("backend", "max-size", Fault::Unspelled))]
#[case::positional_named_as_the_options(
    typescript::builders::modules,
    rooted(&json!({ "note": { "type": "string" }, "options": { "type": "string" } }), &json!(["options"]), &json!({})),
    ("backend", "options", Fault::Collides),
)]
#[case::option_python_spells_as_no_name(python::builders::modules, rooted(&json!({ "1st": { "type": "string" } }), &json!([]), &json!({})), ("backend", "1st", Fault::Unspelled))]
#[case::options_python_spells_alike(
    python::builders::modules,
    rooted(&json!({ "on-failure": { "type": "string" }, "on_failure": { "type": "string" } }), &json!([]), &json!({})),
    ("backend", "on_failure", Fault::Collides),
)]
#[case::option_python_spells_as_a_keyword_with_its_underscore(
    python::builders::modules,
    rooted(&json!({ "class": { "type": "string" }, "class_": { "type": "string" } }), &json!([]), &json!({})),
    ("backend", "class_", Fault::Collides),
)]
#[case::attached_map_left_out_under_a_key_no_class_field_spells(
    python::builders::modules,
    rooted(&json!({
        "id": { "$ref": "#/$defs/Id_backend", "x-zirbana": "identity" },
        "on-x": { "type": "object", "additionalProperties": { "$ref": "#/$defs/Row" }, "x-zirbana": { "attach": "Held" } },
    }), &json!(["id"]), &json!({
        "Held": { "type": "object", "properties": { "backend": { "$ref": "#/$defs/Id_backend" }, "name": { "type": "string" } }, "required": ["backend", "name"] },
        "Id_backend": { "type": "string", "x-zirbana": { "kind": { "word": "backend", "part": "name" } } },
        "Row": { "type": "object", "properties": {} },
    })),
    ("backend", "on-x", Fault::Unattached),
)]
fn misplaced_field_is_refused_naming_builder_and_field(#[case] generate: Generate, #[case] description: Value, #[case] refusal: (&str, &str, Fault)) {
    assert_matches!(
        written(generate, &description),
        Err(CodegenError::Field { builder, field, fault }) if (builder.as_str(), field.as_str(), fault) == refusal,
        "the builder, the field, and what is wrong with it"
    );
}

#[rstest]
#[case::word_and_a_record_of_no_field(typescript::builders::modules, "r2", json!({}), json!([]), &[])]
#[case::word_and_a_record_of_two_positionals(typescript::builders::modules, "r2", json!({ "bucket": { "type": "string" }, "region": { "type": "string" } }), json!(["bucket", "region"]), &[])]
#[case::word_and_a_record_taking_a_list_by_position(typescript::builders::modules, "r2", json!({ "buckets": { "type": "array", "items": { "type": "string" } } }), json!(["buckets"]), &[])]
#[case::word_and_a_record_of_a_required_option(
    typescript::builders::modules,
    "r2",
    json!({ "bucket": { "type": "string" }, "region": { "type": "string" } }),
    json!(["bucket"]),
    &["region"]
)]
#[case::word_and_a_record_of_a_required_positional_and_an_option(
    typescript::builders::modules,
    "r2",
    json!({ "bucket": { "type": "string" }, "region": { "type": "string" } }),
    json!(["bucket"]),
    &["bucket"]
)]
fn builder_of_a_word_and_a_record_holding_other_than_one_plain_argument_and_optional_options_is_refused(
    #[case] generate: Generate,
    #[case] builder: &str,
    #[case] properties: Value,
    #[case] positional: Value,
    #[case] required: &[&str],
) {
    let description = rooted(
        &json!({ "store": { "$ref": "#/$defs/Store" } }),
        &json!([]),
        &json!({
            "Store": {
                "oneOf": [
                    { "const": builder, "type": "string" },
                    {
                        "properties": { builder: { "type": "object", "properties": properties, "required": required } },
                        "required": [builder],
                        "type": "object",
                        "x-zirbana": { "builder": { "name": builder, "module": "zirbana", "positional": positional } },
                    },
                ],
            },
        }),
    );
    assert_matches!(
        written(generate, &description),
        Err(CodegenError::Builder { builder: refused, fault: Unbuilt::Word }) if refused == builder,
        "the builder whose word form leaves no one plain optional argument, or leaves a field required beside its options, and that fault"
    );
}

#[rstest]
#[case::shape_of_text(
    typescript::builders::modules,
    "restart",
    json!({ "type": "string", "x-zirbana": { "builder": { "name": "restart", "module": "zirbana", "positional": [] } } }),
    Unbuilt::Shape,
)]
#[case::name_no_identifier_spells(
    typescript::builders::modules,
    "web-box",
    json!({ "type": "object", "properties": {}, "x-zirbana": { "builder": { "name": "web-box", "module": "zirbana", "positional": [] } } }),
    Unbuilt::Unspelled,
)]
#[case::name_strict_javascript_reserves(
    typescript::builders::modules,
    "static",
    json!({ "type": "object", "properties": {}, "x-zirbana": { "builder": { "name": "static", "module": "zirbana", "positional": [] } } }),
    Unbuilt::Unspelled,
)]
#[case::name_python_spells_as_no_name(
    python::builders::modules,
    "_",
    json!({ "type": "object", "properties": {}, "x-zirbana": { "builder": { "name": "_", "module": "zirbana", "positional": [] } } }),
    Unbuilt::Unspelled,
)]
fn builder_no_language_can_make_or_name_is_refused_by_its_name(#[case] generate: Generate, #[case] builder: &str, #[case] shape: Value, #[case] fault: Unbuilt) {
    let description = rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({ "Made": shape }));
    assert_matches!(
        written(generate, &description),
        Err(CodegenError::Builder { builder: refused, fault: found }) if refused == builder && found == fault,
        "the builder, and why no language makes or names it"
    );
}

#[rstest]
#[case::no_builder(json!({ "Id_machine": { "type": "string", "x-zirbana": { "kind": { "word": "machine", "part": "name" } } } }), Unmade::Absent)]
#[case::builders_of_two_fields(
    json!({
        "Id_machine": { "type": "string", "x-zirbana": { "kind": { "word": "machine", "part": "name" } } },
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
        "Id_machine": { "type": "string", "x-zirbana": { "kind": { "word": "machine", "part": "name" } } },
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
    let description = rooted(&json!({ "on": { "$ref": "#/$defs/Id_machine" } }), &json!([]), &shapes);
    assert_matches!(
        written(typescript::builders::modules, &description),
        Err(CodegenError::Kind { kind, fault: refused }) if kind == "machine" && refused == fault,
        "the kind the description declares, which no builder makes or its builders make apart"
    );
}

#[rstest]
#[case::reference_to_no_shape(typescript::builders::modules, rooted(&json!({ "server": { "$ref": "#/$defs/Server" } }), &json!([]), &json!({})), ("Server", Named::Unknown))]
#[case::union_holding_itself(
    typescript::builders::modules,
    rooted(&json!({ "mode": { "$ref": "#/$defs/Mode" } }), &json!([]), &json!({
        "Mode": { "anyOf": [{ "const": "on", "type": "string" }, { "$ref": "#/$defs/State" }] },
        "State": { "anyOf": [{ "$ref": "#/$defs/Mode" }, { "const": "off", "type": "string" }] },
    })),
    ("Mode", Named::Cycle),
)]
#[case::root_named_again_under_defs(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({ "Document": { "type": "object", "properties": {} } })),
    ("Document", Named::Twice),
)]
#[case::builder_declared_twice_in_one_module(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({
        "Bucket": { "type": "object", "properties": { "name": { "type": "string" } }, "x-zirbana": { "builder": { "name": "bucket", "module": "zirbana", "positional": [] } } },
        "Store": { "type": "object", "properties": { "size": { "type": "string" } }, "x-zirbana": { "builder": { "name": "bucket", "module": "zirbana", "positional": [] } } },
    })),
    ("bucket", Named::Twice),
)]
#[case::vendor_builder_named_as_its_vendor(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({
        "Secrets": { "type": "object", "properties": {}, "x-zirbana": { "builder": { "name": "doppler", "module": "zirbana/doppler", "positional": [] } } },
    })),
    ("doppler", Named::Twice),
)]
#[case::vendor_builder_named_as_a_root_builder_it_takes_uncalled(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({
        "Part": { "enum": ["queue"], "type": "string" },
        "Request": { "oneOf": [{ "const": "queue", "type": "string", "x-zirbana": { "builder": { "name": "queue", "module": "zirbana", "positional": [] } } }] },
        "Stream": {
            "type": "object",
            "properties": { "part": { "$ref": "#/$defs/Part", "x-zirbana": { "uncalled": "Request" } } },
            "required": ["part"],
            "x-zirbana": { "builder": { "name": "queue", "module": "zirbana/aws", "positional": ["part"] } },
        },
    })),
    ("queue", Named::Twice),
)]
#[case::module_no_identifier_ends_in(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({
        "Server": { "type": "object", "properties": {}, "x-zirbana": { "builder": { "name": "server", "module": "zirbana/do-x", "positional": [] } } },
    })),
    ("do-x", Named::Unspelled),
)]
#[case::modules_of_one_last_segment(
    typescript::builders::modules,
    rooted(&json!({ "backend": { "type": "string" } }), &json!(["backend"]), &json!({
        "Map": { "type": "object", "properties": {}, "x-zirbana": { "builder": { "name": "map", "module": "zirbana/maps/google", "positional": [] } } },
        "Server": { "type": "object", "properties": {}, "x-zirbana": { "builder": { "name": "server", "module": "zirbana/cloud/google", "positional": [] } } },
    })),
    ("google", Named::Shared),
)]
#[case::narrowing_of_a_field_the_shape_holds_as_no_optional_one(
    typescript::builders::modules,
    rooted(&json!({ "queue": { "$ref": "#/$defs/Queue", "required": ["missing"] } }), &json!([]), &json!({
        "Queue": { "type": "object", "properties": { "name": { "type": "string" } } },
    })),
    ("Queue", Named::Narrowed),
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
#[case::keys_of_a_functional_record_python_names_alike(
    python::builders::modules,
    rooted(&json!({ "x": { "$ref": "#/$defs/X" } }), &json!([]), &json!({
        "X": { "type": "object", "properties": { "a-b": { "type": "string" }, "a_b": { "type": "string" } } },
    })),
    ("_XAB", Named::Twice),
)]
fn name_of_no_one_thing_a_module_declares_is_refused(#[case] generate: Generate, #[case] description: Value, #[case] refusal: (&str, Named)) {
    assert_matches!(written(generate, &description), Err(CodegenError::Name { name, fault }) if (name.as_str(), fault) == refusal, "the name, and what it names besides or fails to");
}

#[rstest]
#[case::key_of_a_builder(
    json!({
        "title": "Document",
        "type": "object",
        "properties": {},
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": [], "namespace": "zirbana" } },
    }),
    &["x-zirbana", "builder", "namespace"],
)]
#[case::reference_beside_a_keyword_no_generator_reads(
    rooted(&json!({ "server": { "$ref": "#/$defs/Server", "minProperties": 1 } }), &json!([]), &json!({ "Server": { "type": "object", "properties": {} } })),
    &["properties", "server"],
)]
#[case::list_of_at_least_two(
    rooted(&json!({ "pair": { "type": "array", "items": { "type": "string" }, "minItems": 2 } }), &json!([]), &json!({})),
    &["properties", "pair"],
)]
#[case::kind_holding_a_capital(rooted(&json!({}), &json!([]), &json!({ "Id_box": { "type": "string", "x-zirbana": { "kind": { "word": "Box", "part": "name" } } } })), &["$defs", "Id_box"])]
fn shape_no_generator_reads_is_refused_at_its_path(#[case] description: Value, #[case] path: &[&str]) {
    assert_matches!(
        written(typescript::builders::modules, &description),
        Err(CodegenError::Shape { source }) if source.path().iter().map(ToString::to_string).eq(path.iter().copied()),
        "the path of the key or shape no generator reads, key by key"
    );
}
