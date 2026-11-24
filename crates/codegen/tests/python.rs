//! The Python builder generator, read through what a writer meets: each module of the private `_generated` package passes `ty` with what a writer writes,
//! refuses what the shapes refuse, imports in Python, and builds the document each call states, each record no name holds a class named from where it sits
//! and each identity a `NewType` of its kind.

use core::error::Error;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::process::Command;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana_codegen::python::builders::modules;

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

/// Checks `check`, which reads the package as `g`, with `ty` beside the package the modules of this description make and a copy of the declaring package's
/// kernel, in the declaring package's environment and in a folder Python removes after, then runs it: nothing where it passes, or each line of `check` `ty`
/// refuses.
fn imported(description: &Value, check: &str) -> Result<Result<(), BTreeSet<u32>>, Box<dyn Error>> {
    const PACKAGE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/python/zirbana");
    const LOADER: &str = r#"
import json, pathlib, shutil, subprocess, sys, tempfile
with tempfile.TemporaryDirectory() as root:
    check = "import zirbana._generated as g" + sys.argv[2]
    settings = '[environment]\nroot = ["python"]\npython-version = "3.15"\n'
    for name, source in [*json.loads(sys.argv[1]), ("python/zirbana/__init__.py", ""), ("check.py", check), ("ty.toml", settings)]:
        path = pathlib.Path(root, name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(source)
    shutil.copy(pathlib.Path(sys.argv[3], "python/zirbana/_kernel.py"), pathlib.Path(root, "python/zirbana/_kernel.py"))
    python = str(pathlib.Path(root, "python"))
    command = (sys.executable, "-m", "ty", "check", "--error-on-warning", "--output-format", "concise", "python", "check.py")
    checked = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
    if checked.returncode:
        print(checked.stdout, end="")
        sys.exit(2)
    sys.path.insert(0, python)
    exec(compile(check, "check.py", "exec"), {})
"#;
    let generated = serde_json::to_string(&modules(description)?)?;
    let output = Command::new("uv").args(["run", "--directory", PACKAGE, "python", "-I", "-c", LOADER, &generated, check, PACKAGE]).output()?;
    let stdout = String::from_utf8(output.stdout)?;
    match output.status.code() {
        Some(0) => Ok(Ok(())),
        Some(2) => stdout
            .lines()
            .filter(|line| line.contains(": error["))
            .map(|line| line.split_once("check.py:").and_then(|(_, rest)| rest.split_once(':')?.0.parse().ok()).ok_or_else(|| format!("ty refuses a generated module: {stdout}")))
            .collect::<Result<BTreeSet<u32>, _>>()
            .map(Err)
            .map_err(Into::into),
        Some(_) | None => Err(format!("Python runs the check: {stdout}{}", String::from_utf8_lossy(&output.stderr)).into()),
    }
}

#[test]
fn each_module_holds_its_builders_and_takes_positional_fields_in_call_order() -> Result<(), Box<dyn Error>> {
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
            "Server": {
                "type": "object",
                "properties": {
                    "labels": { "type": "object", "additionalProperties": { "type": "string" } },
                    "region": { "type": "string" },
                    "release": { "type": "string", "x-zirbana": { "fill": "version" } },
                    "size": { "type": "string" },
                    "version": { "type": "string" },
                },
                "required": ["region", "release", "size"],
                "x-zirbana": { "builder": { "name": "server", "module": "zirbana/hetzner", "positional": ["size", "region"] } },
            },
        },
    });
    let paths = modules(&description)?.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    assert_eq!(paths, [PathBuf::from("python/zirbana/_generated/__init__.py"), PathBuf::from("python/zirbana/_generated/hetzner.py")], "a module per module, a vendor's below the root's");
    let check = format!(
        r#"
assert "hetzner" in g.__all__, g.__all__
server = g.hetzner.server("cx22", "fsn1", labels={{"tier": "web"}}, version="2")
assert server == {{"size": "cx22", "region": "fsn1", "labels": {{"tier": "web"}}, "release": "{RELEASE}", "version": "2"}}, server
assert g.backend("studio", machines=[server]) == {{"backend": "studio", "machines": [server], "schema": "{RELEASE}"}}
"#
    );
    assert_eq!(
        imported(&description, &check)?,
        Ok(()),
        "each positional field at its place in call order, each other a keyword, a vendor's module read through the root, and the kernel's release, which a parameter named \
         `version` hides not"
    );
    let wrong = "\ng.hetzner.server(\"cx22\", region=\"fsn1\")\ng.backend(backend=\"studio\")\n";
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([2, 3])), "a positional field as a keyword, each refused");
    Ok(())
}

#[test]
fn builder_takes_the_name_of_its_identity_and_a_reference_takes_the_thing_it_refers_to() -> Result<(), Box<dyn Error>> {
    let identity = |id: &str| json!({ "$ref": format!("#/$defs/Id_{id}"), "x-zirbana": "identity" });
    let made = |id: &str, properties: Value, required: Value| {
        let builder = json!({ "builder": { "name": id, "module": "zirbana", "positional": ["id"] } });
        json!({ "type": "object", "properties": properties, "required": required, "x-zirbana": builder })
    };
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Container": made("container", json!({ "id": identity("container"), "image": { "type": "string" } }), json!(["id", "image"])),
            "Daemon": made("daemon", json!({
                "id": identity("daemon"),
                "after": { "type": "array", "items": { "$ref": "#/$defs/Id_daemon" } },
                "command": { "type": "array", "items": { "type": "string" }, "minItems": 1 },
                "peers": { "type": "array", "items": { "$ref": "#/$defs/Id_container" }, "minItems": 1 },
                "watch": { "anyOf": [{ "$ref": "#/$defs/Id_container" }, { "type": "null" }] },
            }), json!(["command", "id", "peers"])),
            "Id_container": { "type": "string", "x-zirbana": { "kind": "container" } },
            "Id_daemon": { "type": "string", "x-zirbana": { "kind": "daemon" } },
        }),
    );
    let check = r#"
search = g.container("search", image="<image>")
first = g.daemon("first", command=["first"], peers=[search])
assert search == {"id": "container:search", "image": "<image>"}, search
assert first == {"id": "daemon:first", "command": ["first"], "peers": ["container:search"], "after": None, "watch": None}, first
assert g.daemon("sync", command=("sync",), peers=[search], after=[first], watch=search)["after"] == ["daemon:first"]
identity: g.ContainerId = search["id"]
"#;
    assert_eq!(
        imported(&description, check)?,
        Ok(()),
        "an identity a `NewType` of its kind printed `<kind>:<name>`, and each thing a field refers to, alone or in a list of at least one or not, printed as its identity"
    );
    let wrong = r#"
search = g.container("search", image="<image>")
g.daemon("text", command=["text"], peers=["container:search"])
g.daemon("kind", command=["kind"], peers=[search], watch=g.daemon("other", command=["o"], peers=[search]))
"#;
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([3, 4])), "an identity as text and a thing of another kind, each refused");
    Ok(())
}

#[test]
fn form_with_no_field_is_its_word_and_a_form_with_fields_is_a_class_named_for_its_union_and_tag() -> Result<(), Box<dyn Error>> {
    let built = |name: &str, positional: Value| json!({ "builder": { "name": name, "module": "zirbana", "positional": positional } });
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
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
            "Renew": { "oneOf": [{ "const": "activity", "type": "string", "x-zirbana": built("activity", json!([])) }] },
        }),
    );
    let check = r#"
assert [g.file("./bin/sync"), g.ephemeral(), g.activity()] == [{"file": "./bin/sync"}, "ephemeral", "activity"]
assert g.expiring("2d", renew=g.activity()) == {"expiring": {"time": "2d", "renew": "activity"}}
fields: g.LifetimeExpiringFields = {"time": "2d"}
form: g.LifetimeExpiring = {"expiring": fields}
binary: g.BinaryFile = {"file": "./bin/sync"}
stable: g.Lifetime = "stable"
"#;
    assert_eq!(
        imported(&description, check)?,
        Ok(()),
        "a form with no field its word, a form with fields a class named for its union and its key, the record under that key a class named for that form"
    );
    let wrong = "\ng.expiring(\"2d\", renew=\"traffic\")\nlifetime: g.Lifetime = \"forever\"\n";
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([2, 3])), "a word outside its set, each refused");
    Ok(())
}

#[test]
fn closed_words_counts_and_records_with_no_builder_are_checked_where_a_writer_states_them() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "backend": { "type": "string" }, "keep": { "anyOf": [{ "$ref": "#/$defs/Keep" }, { "type": "null" }] } }),
        &json!(["backend"]),
        &json!({
            "Attempts": { "anyOf": [{ "const": "unlimited", "type": "string" }, { "minimum": 1, "type": "integer" }] },
            "Keep": {
                "additionalProperties": false,
                "type": "object",
                "properties": {
                    "attempts": { "anyOf": [{ "$ref": "#/$defs/Attempts" }, { "type": "null" }] },
                    "cpus": { "type": ["integer", "null"] },
                    "signal": { "anyOf": [{ "$ref": "#/$defs/Signal" }, { "type": "null" }] },
                },
            },
            "Nothing": { "type": "null" },
            "Signal": { "enum": ["HUP", "TERM"], "type": "string" },
        }),
    );
    let check = r#"
assert g.backend("tools", keep={"attempts": "unlimited", "cpus": 2, "signal": "TERM"}) == {"backend": "tools", "keep": {"attempts": "unlimited", "cpus": 2, "signal": "TERM"}}
assert g.backend("tools", keep={"attempts": 3}) == {"backend": "tools", "keep": {"attempts": 3}}
nothing: g.Nothing = None
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "a record with no builder stated in place, each word and count it holds, and `null` its own shape");
    let wrong = "\ng.backend(\"tools\", keep={\"signal\": \"KILL\"})\ng.backend(\"tools\", keep={\"cpus\": \"2\"})\ng.backend(\"tools\", keep={\"restart\": \"never\"})\n";
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([2, 3, 4])), "a word outside its set, text for a count, and a key no field holds, each refused");
    Ok(())
}

#[test]
fn builder_of_the_one_form_of_a_shape_and_with_no_positional_field_takes_keywords_alone() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "renew": { "anyOf": [{ "$ref": "#/$defs/Renew" }, { "type": "null" }] } }),
        &json!([]),
        &json!({ "Renew": { "oneOf": [{ "const": "activity", "type": "string", "x-zirbana": { "builder": { "name": "activity", "module": "zirbana", "positional": [] } } }] } }),
    );
    assert_eq!(
        imported(&description, "\nassert [g.backend(renew=g.activity()), g.backend()] == [{\"renew\": \"activity\"}, {\"renew\": None}]\n")?,
        Ok(()),
        "the builder of the one form, and keywords alone"
    );
    assert_eq!(imported(&description, "\ng.backend(\"activity\")\n")?, Err(BTreeSet::from([2])), "a keyword by position, refused");
    Ok(())
}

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
    let check = r#"
assert g.Document.__doc__ == 'Backend "tools", ending in \\', g.Document.__doc__
assert g.backend.__doc__ == 'Backend "tools", ending in \\\n\nArgs:\n    backend: Name, in """quotes""", ending in \\\n        Unique per account.\n', g.backend.__doc__
assert g.Empty.__doc__ == "No fields.", g.Empty.__doc__
blank: g.Blank = {}
"#;
    assert_eq!(
        imported(&description, check)?,
        Ok(()),
        "each quote and backslash of a doc kept in its docstring, of one line or of many, each line of a parameter's doc a line of its entry under `Args`, \
         and a record of no field holding its doc alone, or nothing where its doc holds no text"
    );
    Ok(())
}

#[test]
fn record_with_a_key_no_python_name_spells_is_functional_and_reads_its_types_once_every_name_exists() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Dunder": { "type": "object", "properties": { "__kept__": { "type": "string" } }, "required": ["__kept__"] },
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
            "Mangled": { "type": "object", "properties": { "__secret": { "type": "string" } }, "required": ["__secret"] },
            "Source": { "type": "object", "properties": { "name": { "type": "string" } }, "required": ["name"] },
        }),
    );
    let check = r#"
from typing import get_type_hints
assert g.files({"path": "dist"}, from_="node", on_failure="retry", base={"name": "web"}) == {"folder": {"path": "dist"}, "base": {"name": "web"}, "from": "node", "on-failure": "retry"}
assert list(get_type_hints(g.Files)) == ["base", "folder", "from", "on-failure"]
assert [list(get_type_hints(g.Dunder)), list(get_type_hints(g.Mangled))] == [["__kept__"], ["__secret"]]
dunder: g.Dunder = {"__kept__": "k"}
folder: g.FilesFolder = {"path": "dist"}
"#;
    assert_eq!(
        imported(&description, check)?,
        Ok(()),
        "`from`, a keyword, and `on-failure`, no identifier, keys of a record in the functional form whose types resolve after every name exists, each taken as a \
         parameter Python spells, `__secret`, which Python renames in a class body, functional, and `__kept__` a class field"
    );
    Ok(())
}

#[test]
fn names_are_snake_case_with_an_underscore_after_a_keyword_while_keys_keep_their_spelling() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Cache": {
                "type": "object",
                "properties": { "Class": { "type": ["string", "null"] }, "logLevel": { "type": "string" } },
                "required": ["logLevel"],
                "x-zirbana": { "builder": { "name": "responseCache", "module": "zirbana", "positional": ["logLevel"] } },
            },
        }),
    );
    let check = "\nassert g.response_cache(\"debug\", class_=\"hot\") == {\"logLevel\": \"debug\", \"Class\": \"hot\"}\n";
    assert_eq!(imported(&description, check)?, Ok(()), "`responseCache` and `logLevel` snake-cased, `Class` taken as `class_`, and each key as written");
    Ok(())
}

#[test]
fn positional_reference_takes_the_thing_and_an_optional_positional_may_be_left_out() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Container": {
                "type": "object",
                "properties": { "id": { "$ref": "#/$defs/Id_container", "x-zirbana": "identity" } },
                "required": ["id"],
                "x-zirbana": { "builder": { "name": "container", "module": "zirbana", "positional": ["id"] } },
            },
            "Id_container": { "type": "string", "x-zirbana": { "kind": "container" } },
            "Route": {
                "type": "object",
                "properties": { "spare": { "anyOf": [{ "$ref": "#/$defs/Id_container" }, { "type": "null" }] }, "target": { "$ref": "#/$defs/Id_container" } },
                "required": ["target"],
                "x-zirbana": { "builder": { "name": "route", "module": "zirbana", "positional": ["target", "spare"] } },
            },
        }),
    );
    let check = r#"
web, api = g.container("web"), g.container("api")
assert [g.route(web), g.route(web, api)] == [{"target": "container:web", "spare": None}, {"target": "container:web", "spare": "container:api"}]
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "a thing taken by position printed as its identity, and an optional one left out as `None`");
    Ok(())
}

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
    let check = r#"
backup: g.BackupBackblazeFields = {"bucket": "b"}
store: g.StoreBackblazeFields = {"region": "r"}
item: g.ItemsItem = {"key": "k"}
label: g.LabelsValue = {"text": "t"}
assert g.http("/health", options={"timeout": 3}) == {"http": "/health", "options": {"timeout": 3}}
assert [g.database(limits={"max": 2}), g.store(limits={"max": 3})] == [{"database": {"limits": {"max": 2}}}, {"store": {"limits": {"max": 3}}}]
"#;
    assert_eq!(
        imported(&description, check)?,
        Ok(()),
        "two unions tagging a record by one key each naming it for its own form, the record of a list or map named for its item or value, and each parameter typed by its class"
    );
    let wrong = "\nbackup: g.BackupBackblazeFields = {\"region\": \"r\"}\ng.store(limits={\"min\": 1})\n";
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([2, 3])), "each class holding its own fields alone");
    Ok(())
}

#[test]
fn vendor_module_is_re_exported_by_the_root_and_reads_the_root_through_its_module() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "capacity": { "$ref": "#/$defs/Capacity" }, "network": { "$ref": "#/$defs/Network" } }),
        &json!([]),
        &json!({
            "Capacity": {
                "oneOf": [{
                    "type": "object",
                    "properties": { "hetzner.server": { "$ref": "#/$defs/HetznerServer" } },
                    "required": ["hetzner.server"],
                    "x-zirbana": { "builder": { "name": "server", "module": "zirbana/hetzner", "positional": ["size"] } },
                }],
            },
            "HetznerServer": { "type": "object", "properties": { "region": { "type": "string" }, "size": { "type": "string" } }, "required": ["size"] },
            "Network": { "oneOf": [{ "const": "tailscale.tailnet", "type": "string", "x-zirbana": { "builder": { "name": "tailnet", "module": "zirbana/tailscale", "positional": [] } } }] },
        }),
    );
    let check = r#"
assert {"hetzner", "tailscale"} <= set(g.__all__), g.__all__
built = g.backend(capacity=g.hetzner.server("cx22", region="fsn1"), network=g.tailscale.tailnet())
assert built == {"capacity": {"hetzner.server": {"size": "cx22", "region": "fsn1"}}, "network": "tailscale.tailnet"}, built
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "each vendor module bound by the root and in its `__all__`, each value tagged by module and builder, and the root's shape read by a vendor");
    Ok(())
}

#[test]
fn vendor_modules_that_read_each_other_import_and_a_union_two_of_them_build_sits_in_the_root() -> Result<(), Box<dyn Error>> {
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
        &json!({ "backend": { "type": "string" } }),
        &json!(["backend"]),
        &json!({
            "Id_machine": { "type": "string", "x-zirbana": { "kind": "machine" } },
            "Machine": { "oneOf": [form("size", "Volume", "server", "zirbana/hetzner"), form("plan", "Disk", "droplet", "zirbana/digitalocean")] },
            "Disk": disk("size", "zirbana/hetzner"),
            "Volume": disk("gigabytes", "zirbana/digitalocean"),
        }),
    );
    let check = r#"
from typing import get_type_hints
assert g.hetzner.server("edge", size="cx22", disk=g.digitalocean.disk(10)) == {"id": "machine:edge", "size": "cx22", "disk": {"gigabytes": 10}}
assert g.digitalocean.droplet("jobs", plan="s-1vcpu", disk=g.hetzner.disk(20)) == {"id": "machine:jobs", "plan": "s-1vcpu", "disk": {"size": 20}}
assert [get_type_hints(g.hetzner.server)["disk"], get_type_hints(g.digitalocean.droplet)["disk"]] == [g.digitalocean.Volume | None, g.hetzner.Disk | None]
assert [get_type_hints(g.hetzner.server)["return"], get_type_hints(g.digitalocean.droplet)["return"]] == [g.MachineDiskIdSize, g.MachineDiskIdPlan]
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "two vendor modules that read each other import, and a union two vendors build, with the form each builder returns, read off the root");
    let wrong = "\nmachine: g.hetzner.Machine = g.hetzner.server(\"edge\", size=\"cx22\")\n";
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([2])), "row [139]: the union two vendors build, read off one vendor's module, refused");
    Ok(())
}

#[test]
fn builder_of_a_word_and_a_record_of_one_tag_returns_the_word_where_its_one_argument_is_absent() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "store": { "$ref": "#/$defs/Store" } }),
        &json!([]),
        &json!({
            "R2": { "type": "object", "properties": { "bucket": { "type": "string" } }, "required": ["bucket"] },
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
        }),
    );
    let check = r#"
r2 = g.cloudflare.r2
assert [r2(), r2("state"), r2("")] == ["cloudflare.r2", {"cloudflare.r2": {"bucket": "state"}}, {"cloudflare.r2": {"bucket": ""}}]
assert g.backend(store="cloudflare.d1") == {"store": "cloudflare.d1"}
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "the word with no bucket, the tag holding any bucket given, an empty one included, and another word of the union as text");
    Ok(())
}

#[test]
fn known_names_beside_any_text_are_their_literals_or_text() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({
            "location": { "anyOf": [{ "$ref": "#/$defs/Location" }, { "type": "string" }] },
            "region": { "anyOf": [{ "enum": ["fsn1", "nbg1"], "type": "string" }, { "type": "string" }] },
            "size": { "anyOf": [{ "const": "cx22", "type": "string" }, { "const": "cx32", "type": "string" }, { "type": "string" }] },
        }),
        &json!([]),
        &json!({ "Location": { "enum": ["weur", "wnam"], "type": "string" } }),
    );
    let check = r#"
from typing import Literal, NotRequired, get_type_hints
hints, held = get_type_hints(g.backend), get_type_hints(g.Document, include_extras=True)
assert g.Location.__value__ == Literal["weur", "wnam"], g.Location.__value__
assert [hints["location"], held["location"]] == [g.Location | str | None, NotRequired[g.Location | str | None]], (hints, held)
assert [hints["region"], hints["size"]] == [Literal["fsn1", "nbg1"] | str | None, Literal["cx22", "cx32"] | str | None], hints
assert g.backend(location="hel1", region="fsn1", size="cx43") == {"location": "hel1", "region": "fsn1", "size": "cx43"}
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "known words beside text their `Literal` or named alias beside `str`, in each builder and each record, and any text accepted");
    Ok(())
}

#[test]
fn key_no_parameter_spells_is_taken_by_position_or_keyword_and_printed_as_written() -> Result<(), Box<dyn Error>> {
    let description = json!({
        "title": "Document",
        "type": "object",
        "properties": { "from": { "type": "string" }, "on-failure": { "type": "string" }, "retry-on": { "type": "string" } },
        "required": ["on-failure"],
        "x-zirbana": { "builder": { "name": "backend", "module": "zirbana", "positional": ["on-failure", "from"] } },
    });
    let check = r#"
import inspect
kinds = {name: parameter.kind for name, parameter in inspect.signature(g.backend).parameters.items()}
assert kinds == {"on_failure": inspect.Parameter.POSITIONAL_ONLY, "from_": inspect.Parameter.POSITIONAL_ONLY, "retry_on": inspect.Parameter.KEYWORD_ONLY}, kinds
assert g.backend("retry") == {"on-failure": "retry", "from": None, "retry-on": None}
assert g.backend("retry", "./apps/docs", retry_on="timeout") == {"on-failure": "retry", "from": "./apps/docs", "retry-on": "timeout"}
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "a key no name spells taken by position or as a keyword Python spells, and printed under its key as written");
    Ok(())
}

#[test]
fn reference_in_a_union_takes_the_thing_and_prints_its_identity_beside_other_values_printed_whole() -> Result<(), Box<dyn Error>> {
    let mixed = |members: Value| json!({ "anyOf": members });
    let either = json!([{ "$ref": "#/$defs/Id_app" }, { "$ref": "#/$defs/Request" }]);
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
                    "peers": { "type": "array", "items": mixed(either.clone()) },
                    "serves": { "type": "array", "items": mixed(either), "minItems": 1 },
                    "spare": mixed(json!([{ "$ref": "#/$defs/Id_app" }, { "$ref": "#/$defs/Request" }, { "type": "null" }])),
                    "target": mixed(json!([{ "$ref": "#/$defs/Request" }, { "$ref": "#/$defs/Id_app" }])),
                },
                "required": ["serves", "target"],
                "x-zirbana": { "builder": { "name": "instance", "module": "zirbana", "positional": ["serves"] } },
            },
            "Request": { "oneOf": [{ "const": "bucket", "type": "string" }, { "type": "object", "properties": { "queue": { "type": "string" } }, "required": ["queue"] }] },
        }),
    );
    let check = r#"
from types import MappingProxyType
from typing import cast
request: g.Request = {"queue": "jobs"}
built = g.instance([g.app("web"), "bucket", request], target=request, spare=request)
assert built == {"serves": ["app:web", "bucket", request], "peers": None, "spare": request, "target": request}, built
built = g.instance([], peers=[request, g.app("cron")], spare=g.app("batch"), target=g.app("api"))
assert built == {"serves": [], "peers": [request, "app:cron"], "spare": "app:batch", "target": "app:api"}, built
assert g.instance([cast(g.App, MappingProxyType(g.app("ro")))], target="bucket")["serves"] == ["app:ro"]
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "each app printed as its identity field, whatever it is named and whatever mapping holds it, and each request as given, in every placement");
    Ok(())
}

#[test]
fn every_key_stays_the_key_of_its_record_whether_or_not_python_spells_it_as_a_name() -> Result<(), Box<dyn Error>> {
    let keys = "False None True and as assert async await break class continue def del elif else except finally for from global \
                if import in is lambda nonlocal not or pass raise return try while with yield"
        .split(' ')
        .chain(["on-failure", "1st", "", "__secret", "__a_", "___", "__kept__", "v2"])
        .collect::<Vec<_>>();
    let shapes = keys.iter().enumerate().map(|(index, key)| (format!("Key{index}"), json!({ "type": "object", "properties": { (*key): { "type": "string" } }, "required": [key] }))).collect();
    let check = format!(
        r#"
import keyword
from typing import get_type_hints
keys = {}
assert set(keyword.kwlist) <= set(keys), set(keyword.kwlist) - set(keys)
for index, key in enumerate(keys):
    assert list(get_type_hints(getattr(g, f"Key{{index}}"))) == [key], key
"#,
        json!(keys)
    );
    assert_eq!(imported(&rooted(&json!({}), &json!([]), &Value::Object(shapes)), &check)?, Ok(()), "every keyword, name Python renames or not, and text no name spells, the key of its record");
    Ok(())
}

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
    let check = r#"
assert g.digitalocean.droplet("s-1vcpu", backup={"days": 7}) == {"plan": "s-1vcpu", "backup": {"days": 7}}
assert g.digitalocean.vm("s-1vcpu", backup={"days": 7}) == {"digitalocean.vm": {"plan": "s-1vcpu", "backup": {"days": 7}}}
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "the class of the record `backup` holds read off the module that defines it, under a form with fields or a tagged one");
    Ok(())
}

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
    let check = "\nimport inspect\nassert inspect.getdoc(g.backend) == \"Args:\\n    backend: Name.\", g.backend.__doc__\n";
    assert_eq!(imported(&description, check)?, Ok(()), "each argument indented under `Args:` as Python reads the docstring, with no line of doc above it");
    Ok(())
}

#[test]
fn identity_of_a_vendor_two_levels_down_is_read_by_the_root_and_named_from_its_kind() -> Result<(), Box<dyn Error>> {
    let description = rooted(
        &json!({ "app": { "$ref": "#/$defs/Id_web_app" } }),
        &json!(["app"]),
        &json!({
            "Id_web_app": { "type": "string", "x-zirbana": { "kind": "web-app" } },
            "WebApp": {
                "type": "object",
                "properties": { "id": { "$ref": "#/$defs/Id_web_app", "x-zirbana": "identity" } },
                "required": ["id"],
                "x-zirbana": { "builder": { "name": "webApp", "module": "zirbana/cloud/hetzner", "positional": ["id"] } },
            },
        }),
    );
    let paths = modules(&description)?.into_iter().map(|(path, _)| path).collect::<Vec<_>>();
    assert_eq!(paths, [PathBuf::from("python/zirbana/_generated/__init__.py"), PathBuf::from("python/zirbana/_generated/cloud/hetzner.py")], "a vendor two levels down, two folders down");
    let check =
        "\nfrom zirbana._generated.cloud import hetzner\nidentity: hetzner.WebAppId = hetzner.web_app(\"docs\")[\"id\"]\nassert g.backend(hetzner.web_app(\"docs\")) == {\"app\": \"web-app:docs\"}\n";
    assert_eq!(imported(&description, check)?, Ok(()), "the root taking the app of a vendor two levels down, its identity a `NewType` named in upper camel case from its kind");
    Ok(())
}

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
    let check = r#"
from typing import Literal
inner: g.PairInner = {"host": "db"}
assert g.pair(inner=inner) == {"inner": {"host": "db"}}
assert g.Choice.__value__ == Literal["a", "b"] | int | Literal["c"], g.Choice.__value__
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "the record a plain record holds named for its key, and words side by side one `Literal` beside each other member");
    assert_eq!(imported(&description, "\nchoice: g.Choice = \"d\"\n")?, Err(BTreeSet::from([2])), "a word outside its set, refused");
    Ok(())
}

#[test]
fn builder_prints_the_key_of_the_one_setting_holding_each_value_of_a_map_below_its_record() -> Result<(), Box<dyn Error>> {
    let package = json!({ "$ref": "#/$defs/Package" });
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
    let check = r#"
api_url, twice = g.setting("https://api.example.com"), g.setting("info")
shared = g.node("./apps/portfolio", env={"API_URL": api_url, "LEVEL": twice, "LOOSE": g.setting("loose")})
env = lambda key: {"API_URL": key, "LEVEL": {"setting": "info"}, "LOOSE": {"setting": "loose"}}
assert g.app("portfolio", shared, settings={"apiUrl": api_url, "debug": twice, "info": twice})["source"] == {"node": {"folder": "./apps/portfolio", "env": env("apiUrl")}}
assert g.app("mirror", shared, settings={"url": api_url})["source"] == {"node": {"folder": "./apps/portfolio", "env": env("url")}}
ingest = g.app("ingest", {"python": {"folder": "./apps/ingest", "env": {"API_URL": api_url}}})
assert ingest == {"id": "app:ingest", "source": {"python": {"folder": "./apps/ingest", "env": {"API_URL": {"setting": "https://api.example.com"}}}}, "settings": None}, ingest
"#;
    assert_eq!(
        imported(&description, check)?,
        Ok(()),
        "the key of the one setting holding the same object, the value as passed where two keys or none hold it, each app keying its own copy of one source"
    );
    assert_eq!(imported(&description, "\ng.node(\"./apps/docs\", env={\"API_URL\": \"apiUrl\"})\n")?, Err(BTreeSet::from([2])), "a setting's key as text, where its value is wanted, refused");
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
    let check = r#"
import json
portfolio = g.app("portfolio", processes={"web": {"port": 3000}, "work": {"entry": "w.js"}})
apps: list[g.App] = [portfolio, g.app("bare")]
assert json.loads(json.dumps(portfolio)) == {"id": "app:portfolio", "processes": {"web": {"port": 3000}, "work": {"entry": "w.js"}}}, portfolio
assert g.place(portfolio["processes"]["work"], "box") == {"process": {"app": "app:portfolio", "process": "work"}, "machine": "box"}
row: g.Process = {"port": 1}
both = [g.app("first", processes={"web": row}), g.app("second", processes={"web": row})]
assert [g.place(app["processes"]["web"], "one")["process"] for app in both] == [{"app": "app:first", "process": "web"}, {"app": "app:second", "process": "web"}]
assert [g.route(portfolio["processes"]["web"]), g.route(g.container("search"))] == [{"target": {"app": "app:portfolio", "process": "web"}}, {"target": "container:search"}]
try:
    g.place({"port": 1}, "box")
except AttributeError:
    pass
else:
    raise AssertionError("a row no app returned is refused where it is read")
"#;
    assert_eq!(
        imported(&description, check)?,
        Ok(()),
        "the app printed by `json` with no reference, each place and route printing the reference of its row named off the app that states it, as SHAPE.md \
         section 03.5 draws `place(portfolio.processes.work, box)`, one row passed to two apps carrying each app's, and a row no app returned refused as it is read"
    );
    let wrong = "\ng.place(g.app(\"bare\")[\"processes\"][\"web\"], \"box\")\n";
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([2])), "a process of an app stating none, refused");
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
    let check = r#"
r2 = g.cloudflare.r2
assert g.backend(forms=[r2(), "backblaze.b2"], store=r2("state")) == {"forms": ["cloudflare.r2", "backblaze.b2"], "store": {"cloudflare.r2": {"bucket": "state"}}}
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "one builder `r2` returning the word of `Form` with no bucket and the record of `Bucket` with one");
    let wrong = "\nr2 = g.cloudflare.r2\ng.backend(store=r2())\ng.backend(forms=[r2(\"state\")])\n";
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([3, 4])), "the word where a bucket is wanted and the record where a form is wanted, each refused");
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
    let check = r#"
zone = g.cloudflare.zone
assert g.route(zone("example.com"), mirrors=[zone("example.org")]) == {"zone": "zone:example.com", "fallback": None, "mirrors": ["zone:example.org"]}
assert g.route(zone("example.net"), fallback=zone("example.io"))["fallback"] == "zone:example.io"
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "a zone taken as the value its vendor's builder tags, and its identity read under whichever tag it holds, alone, left out, or in a list");
    assert_eq!(imported(&description, "\ng.route(\"zone:example.com\")\n")?, Err(BTreeSet::from([2])), "a zone's identity as text, refused");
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
    ]);
    rooted(&json!({ "needs": { "type": ["object", "null"], "additionalProperties": { "$ref": "#/$defs/Request" } } }), &json!([]), &Value::Object(shapes))
}

#[test]
fn builder_of_a_word_and_a_record_of_one_tag_takes_options_after_its_one_argument_or_alone_each_overload_with_its_doc() -> Result<(), Box<dyn Error>> {
    let check = r#"
from typing import get_overloads
uploads = g.queue("uploads", retention="7d")
assert [g.queue(), g.queue(retention="1d"), g.queue("thumbs"), uploads] == [
    "queue",
    {"queue": {"name": None, "retention": "1d"}},
    {"queue": {"name": "thumbs", "retention": None}},
    {"queue": {"name": "uploads", "retention": "7d"}},
]
assert [overload.__doc__ for overload in get_overloads(g.queue)][:2] == ["A queue its app alone holds.", "A queue."], get_overloads(g.queue)
"#;
    assert_eq!(
        imported(&requests(&json!({})), check)?,
        Ok(()),
        "decisions [182] and [340]: the word with neither, the record holding the name, the options, or both, and each overload with its form's doc"
    );
    let wrong = "\ng.queue(name=\"uploads\")\ng.queue(\"uploads\", \"7d\")\ng.queue(retention=7)\n";
    assert_eq!(imported(&requests(&json!({})), wrong)?, Err(BTreeSet::from([2, 3, 4])), "the argument as a keyword, an option by position, and an option of another type, each refused");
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
    let check = r#"
built = [g.instance(g.postgres, "main"), g.instance(g.cache, "sessions", spare=g.postgres), g.instance(g.bucket, "files"), g.hetzner.rack(g.cache)]
assert built == [
    {"part": "postgres", "id": "instance:main", "spare": None},
    {"part": "cache", "id": "instance:sessions", "spare": "postgres"},
    {"part": "bucket", "id": "instance:files", "spare": None},
    {"part": "cache"},
], built
"#;
    assert_eq!(
        imported(&description, check)?,
        Ok(()),
        "decision [173]: each request builder passed uncalled, printed as the word its form is tagged by, an optional one `None` where absent, and a vendor's builder \
         taking the root's builders"
    );
    let wrong = "\ng.instance(g.queue, \"jobs\")\ng.instance(\"postgres\", \"main\")\ng.instance(g.postgres(), \"main\")\n";
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([2, 3, 4])), "a builder of a word the field does not hold, the word as text, and the builder called, each refused");
    Ok(())
}

#[test]
fn list_takes_an_app_and_a_named_request_by_value_and_names_its_inline_item_as_it_declares_it() -> Result<(), Box<dyn Error>> {
    let description = requests(&json!({
        "Instance": {
            "type": "object",
            "properties": {
                "serves": {
                    "type": ["array", "null"],
                    "items": { "anyOf": [{ "type": "object", "properties": { "queue": { "$ref": "#/$defs/Queue" } }, "required": ["queue"] }, { "$ref": "#/$defs/Id_app" }] },
                    "minItems": 1,
                },
            },
            "x-zirbana": { "builder": { "name": "instance", "module": "zirbana", "positional": [] } },
        },
    }));
    let check = r#"
resize, uploads = g.app("resize"), g.queue("uploads", retention="7d")
assert g.instance(serves=[resize, uploads]) == {"serves": ["app:resize", {"queue": {"name": "uploads", "retention": "7d"}}]}
item: g.InstanceServesItemQueue = uploads
"#;
    assert_eq!(imported(&description, check)?, Ok(()), "decision [153] and row [140]: an app printed as its identity and a named queue as `needs` prints it, under the class the module declares");
    let wrong = "\ng.instance(serves=[g.postgres()])\ng.instance(serves=[\"app:resize\"])\n";
    assert_eq!(imported(&description, wrong)?, Err(BTreeSet::from([2, 3])), "a request of another form and an app's identity as text, each refused");
    Ok(())
}

#[test]
fn map_a_builder_prints_as_keys_is_typed_in_a_document_as_a_key_or_the_value_its_writer_passed() -> Result<(), Box<dyn Error>> {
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
                "oneOf": [{
                    "type": "object",
                    "properties": { "setting": { "type": "string" } },
                    "required": ["setting"],
                    "x-zirbana": { "builder": { "name": "setting", "module": "zirbana", "positional": ["setting"] } },
                }],
            },
            "Source": { "oneOf": [{ "type": "object", "properties": { "python": { "$ref": "#/$defs/Package" } }, "required": ["python"] }] },
        }),
    );
    let check = r#"
docs = g.app("docs", {"python": {"folder": "./apps/docs", "env": {"API_URL": "apiUrl"}}})
assert docs["source"] == {"python": {"folder": "./apps/docs", "env": {"API_URL": "apiUrl"}}}, docs
unkeyed: g.Package = {"folder": "./apps/docs", "env": {"API_URL": g.setting("https://api.example.com")}}
"#;
    assert_eq!(
        imported(&description, check)?,
        Ok(()),
        "row [139]: an app's `env` typed as the key it holds after keying, or the value as passed where no key holds it, so a source a writer states whole may hold either"
    );
    Ok(())
}
