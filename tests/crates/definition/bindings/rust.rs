use core::iter;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::project::{Document, Version};
use zirbana_bindings::{Builders, Language};

use crate::ordered;
use crate::programs::{Failure, ROOT, output_text, read_evaluation};

// --- [VALUES] --------------------------------------------------------------------------

const MOVED: &str = "tests/fixtures/definitions/queue-homes/moved";
const DECLARATIONS: &str = "crates/definition/declarations";

// --- [TYPES] ---------------------------------------------------------------------------

struct Program {
    folder: PathBuf,
    written: TempDir,
}

impl Program {
    fn moved() -> io::Result<Self> { Self::within(Path::new(ROOT).join(MOVED), TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?) }

    fn new(declarations: &Path, statements: &str) -> io::Result<Self> {
        let written = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        let head = format!("---\n[package]\nedition = \"2024\"\n[dependencies]\nzirbana-declarations.path = {}\n---\n", json!(declarations));
        fs_err::write(written.path().join("backend.rs"), format!("{head}{statements}"))?;
        Self::within(written.path().to_owned(), written)
    }

    fn within(folder: PathBuf, written: TempDir) -> io::Result<Self> {
        fs_err::copy(Path::new(ROOT).join("Cargo.lock"), written.path().join("Cargo.lock"))?;
        Ok(Self { folder, written })
    }

    fn cargo<'argument>(&self, arguments: impl IntoIterator<Item = &'argument OsStr>) -> io::Result<Output> {
        Command::new("cargo")
            .arg("-Zscript")
            .args(arguments)
            .current_dir(&self.folder)
            .env("CARGO_BUILD_BUILD_DIR", self.written.path().join("build"))
            .env("CARGO_TARGET_DIR", self.written.path().join("target"))
            .env("CARGO_RESOLVER_LOCKFILE_PATH", self.written.path().join("Cargo.lock"))
            .env("CARGO_BUILD_WARNINGS", "warn")
            .output()
    }

    fn evaluate(&self) -> Result<(Value, BTreeMap<String, (String, usize)>), Failure> {
        let output = self.cargo([OsStr::new("backend.rs"), self.written.path().as_os_str()])?;
        output.status.success().then(|| read_evaluation(self.written.path())).ok_or_else(|| output_text(&output))?
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_rust_definition_keeps_its_names_in_another_file_and_order() -> Result<(), Failure> {
    let folder = Path::new(ROOT).join(MOVED);
    let wanted = fs_err::read_to_string(folder.with_file_name("document.json"))?.replace("<version>", Version::VERSION);
    let (moved, sites) = Program::moved()?.evaluate()?;
    let read = |document: Value| zirbana::decoding::read::<Document>(ordered(document).to_string().as_bytes());
    assert_eq!(read(moved)?, read(zirbana::decoding::read(wanted.as_bytes())?)?);
    let written = ["/local/instances/0", "/environments/0", ""].map(|place| sites.get(place).cloned());
    let line = |file: &str, start: &str| -> Result<_, Failure> {
        let text = fs_err::read_to_string(folder.join(file))?;
        Ok(text.lines().position(|line| line.trim_start().starts_with(start)).map(|index| (file.to_owned(), index + 1)))
    };
    let wanted = [line("parts.rs", "pub fn shared")?, line("backend.rs", "let live")?, line("backend.rs", "backend(")?];
    assert_eq!(written, wanted, "a record stands where its builder was called, inside a function as well");
    Ok(())
}

#[test]
fn a_rust_compiler_refuses_each_misuse_and_nothing_else() -> Result<(), Failure> {
    let program = Program::moved()?;
    let text = fs_err::read_to_string(program.folder.join("misuse.rs"))?;
    let misuses = text.lines().zip(1_usize..).skip_while(|(line, _)| line.trim() != "let refused = (").skip(1).take_while(|(line, _)| line.trim() != ");");
    let wanted = misuses.map(|(_, number)| number).collect::<BTreeSet<_>>();
    let printed = output_text(&program.cargo(["check", "--message-format", "short", "--manifest-path", "misuse.rs"].map(OsStr::new))?);
    let place = |line: &str| line.split_once(": error[").and_then(|(place, _)| place.rsplit_once("misuse.rs:")?.1.split(':').next()?.parse::<usize>().ok());
    assert_eq!(printed.lines().filter_map(place).collect::<BTreeSet<_>>(), wanted, "{printed}");
    Ok(())
}

#[test]
fn what_no_document_can_say_is_refused_in_rust() -> Result<(), Failure> {
    let statements = r#"use zirbana_declarations::{Backend, Process, app, backend, container, environment, json, node, postgres, queue, route};
fn main() -> Backend {
    let (db, both, alone) = (postgres(), postgres(), postgres());
    let several = app("several", node("api")).process("web", Process::new().port(1)).process("admin", Process::new().port(2));
    let api = app("api", node("api"))
        .resource("db", &db)
        .resource("one", &both)
        .resource("two", &both)
        .resource("jobs", queue().database(&alone))
        .resource("mail", queue().database(&both))
        .env("NOWHERE", alone.url())
        .env("STRANGE", several.select(&db).url())
        .env("ENDLESS", json(f64::INFINITY));
    let web = app("web", node("web")).resource("db", &db);
    let search = container("search").image("i").env("URL", db.url());
    let live = environment("live").containers([search]).routes([route(&several)]);
    backend("studio").apps([api, web, several]).environments([live])
}
"#;
    let printed = Program::new(&Path::new(ROOT).join(DECLARATIONS), statements)?.evaluate().err().map_or_default(|error| error.to_string());
    let refusals = printed.lines().filter(|line| line.starts_with("backend.rs:")).collect::<BTreeSet<_>>();
    let wanted = [
        "backend.rs:11: the value at `apps[0].env.NOWHERE` holds postgres(...).url, which no app declares",
        "backend.rs:11: the value at `apps[0].env.STRANGE` holds postgres(...).url, which app:several declares under no key",
        "backend.rs:15: the value at `apps[0].resources.jobs.queue.database` holds postgres(...), which app:api declares under no key",
        "backend.rs:16: the value at `apps[0].resources.mail.queue.database` holds postgres(...), which app:api declares as one and two. State one of these keys",
        "backend.rs:19: the value at `apps[0].env.ENDLESS.json.value` holds inf",
        concat!(
            "backend.rs:21: the value at `environments[0].containers[0].env.URL` holds postgres(...).url, ",
            "which is app:api/database:db and app:web/database:db. Take it from one app, as `api.select(&db)` does"
        ),
        "backend.rs:22: the value at `environments[0].routes[0].target` holds app:several, which has several processes. Choose admin or web",
    ];
    assert_eq!(refusals, BTreeSet::from(wanted), "{printed}");
    Ok(())
}

#[test]
fn rust_text_and_data_reach_the_document_as_they_are_stated() -> Result<(), Failure> {
    let statements = r#"use zirbana_declarations::{Backend, app, backend, environment, join, json, node, postgres, queue, route, secret, tree};
fn main() -> Backend {
    let (version, db) = (3, postgres());
    let api = app("api", node("api"))
        .resource("db", &db)
        .resource("receipts", queue().message(json!({ "type": "object", "properties": { "order": { "type": "string" } } })))
        .setting("token", secret("TOKEN"))
        .env("PATH", format!("/v{version:03}"))
        .env("PORT", join!(db.port()))
        .env("DATA", json(tree!({ "none": null, "half": 0.5, "hosts": [db.host(), "b", 2, join!(db.host(), "/", version)], "empty": {}, "list": [] })));
    backend("studio").apps([&api]).environments([environment("live").routes([route(&api)])])
}
"#;
    let (document, sites) = Program::new(&Path::new(ROOT).join(DECLARATIONS), statements)?.evaluate()?;
    let output = |field: &str| json!({ "output": { "from": "app:api/database:db", "field": field } });
    let hosts = json!({ "array": [output("host"), "b", 2, { "join": { "parts": [output("host"), "/", 3] } }] });
    let data = json!({ "none": null, "half": 0.5, "hosts": hosts, "empty": { "object": {} }, "list": { "array": [] } });
    let env = json!({ "PATH": "/v003", "PORT": { "join": { "parts": [output("port")] } }, "DATA": { "json": { "value": { "object": data } } } });
    let message = json!({ "type": "object", "properties": { "order": { "type": "string" } } });
    let wanted = [env, json!({ "secret": { "name": "TOKEN" } }), message, json!("app:api/process:web")];
    let places = ["/apps/0/env", "/apps/0/settings/token", "/apps/0/resources/receipts/queue/message", "/environments/0/routes/0/target"];
    assert_eq!(places.map(|place| document.pointer(place).cloned()), wanted.map(Some));
    let lines = ["/apps/0", "/apps/0/settings/token", "/apps/0/env/DATA"].map(|place| sites.get(place).map(|(_, line)| *line));
    assert_eq!(lines, [Some(10), Some(13), Some(16)], "each builder stands at the line of its call");
    Ok(())
}

#[test]
fn a_resource_taken_from_an_app_stands_at_the_address_of_its_object_in_rust() -> Result<(), Failure> {
    let statements = r#"use zirbana_declarations::{Backend, app, backend, bucket, environment, grant, node, postgres};
fn main() -> Backend {
    let (db, media) = (postgres(), bucket().name("media"));
    let api = app("api", node("api")).resource("db", &db).resource("files", &media);
    let site = app("site", node("site")).resource("db", api.select(&db));
    let grants = [grant(&db), grant(api.select(&db)), grant(&media), grant(api.select(&media))].map(|grant| grant.to(["shop/production"]));
    backend("studio").apps([&api, &site]).environments([environment("live").grants(grants)])
}
"#;
    let (document, _) = Program::new(&Path::new(ROOT).join(DECLARATIONS), statements)?.evaluate()?;
    let database = "app:api/database:db";
    let places = ["/apps/1/resources/db", "/environments/0/grants/0/from", "/environments/0/grants/1/from", "/environments/0/grants/2/from", "/environments/0/grants/3/from"];
    assert_eq!(places.map(|place| document.pointer(place).and_then(Value::as_str)), [database, database, database, "bucket:media", "bucket:media"].map(Some));
    Ok(())
}

#[test]
fn a_field_reaches_the_record_under_any_name_in_rust() -> Result<(), Failure> {
    let rule = |tag: &str| {
        let payload = json!({ "properties": { "in": { "type": "string" } }, "required": ["in"] });
        json!({ "x-builder": { "builder": ["in"] }, "properties": { tag: payload }, "required": [tag] })
    };
    let schema = schemars::Schema::try_from(json!({
        "title": "Backend",
        "x-builder": { "builder": ["max-size"] },
        "properties": {
            "2fa": { "type": "boolean" }, "max-size": { "type": "integer" }, "type": { "type": "string" }, "rest": { "$ref": "#/$defs/Rest" },
            "rules": { "items": { "$ref": "#/$defs/Rule" } }, "window": { "$ref": "#/$defs/Window" }
        },
        "required": ["max-size"],
        "$defs": {
            "Rest": { "type": "object" }, "Rule": { "anyOf": [rule("delete"), rule("none")] },
            "Window": { "properties": { "from": { "enum": ["a", "b"] }, "max-age": { "type": "integer" } }, "required": ["from"] }
        }
    }))?;
    let package = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let rendered = Builders::compile(&schema).map_err(|errors| errors.first().to_string())?.render(Language::Rust, "zirbana-declarations", "1.0.0");
    let runtime = ["declaration.rs", "evaluation.rs"].map(|file| fs_err::read_to_string(Path::new(ROOT).join(DECLARATIONS).join(file)).map(|text| (file.into(), text)));
    let manifest = "[package]\nname = \"zirbana-declarations\"\nversion = \"1.0.0\"\nedition = \"2024\"\n[lib]\npath = \"lib.rs\"\n[dependencies]\nserde_json = \"1\"\n[workspace]\n";
    let runtime = runtime.into_iter().collect::<io::Result<Vec<_>>>()?;
    iter::chain(rendered, runtime).chain([("Cargo.toml".into(), manifest.to_owned())]).try_for_each(|(path, text)| fs_err::write(package.path().join(path), text))?;
    let statements = r#"use zirbana_declarations::{Backend, Rest, Window, WindowFrom, backend, delete, none};
fn main() -> Backend {
    let window = Window::new().from(WindowFrom::A).max_age(1);
    backend(5)._2fa(true).type_("t").window(window).rest(Rest::new()).rules([delete("a")]).rules([none("b")])
}
"#;
    let (document, _) = Program::new(package.path(), statements)?.evaluate()?;
    let rules = json!([{ "delete": { "in": "a" } }, { "none": { "in": "b" } }]);
    assert_eq!(document, json!({ "2fa": true, "max-size": 5, "type": "t", "window": { "from": "a", "max-age": 1 }, "rest": {}, "rules": rules }));
    Ok(())
}
