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
use crate::programs::{Failure, ROOT, assert_lines, output_text, read_evaluation, spellings};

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
    Ok(assert_lines(&sites, &folder, [("parts.rs", "pub fn shared"), ("backend.rs", "let live"), ("backend.rs", "backend(")])?)
}

#[test]
fn a_rust_compiler_refuses_each_misuse_and_nothing_else() -> Result<(), Failure> {
    let program = Program::moved()?;
    let text = fs_err::read_to_string(program.folder.join("misuse.rs"))?;
    let listed = text.lines().zip(1_usize..).skip_while(|(line, _)| line.trim() != "let refused = (").skip(1).take_while(|(line, _)| line.trim() != ");");
    let apart = text.lines().zip(1_usize..).filter(|(line, _)| line.starts_with("fn refused_"));
    let wanted = iter::chain(listed, apart).map(|(_, number)| number).collect::<BTreeSet<_>>();
    let printed = output_text(&program.cargo(["check", "--message-format", "short", "--manifest-path", "misuse.rs"].map(OsStr::new))?);
    let place = |line: &str| line.split_once(": error[").and_then(|(place, _)| place.rsplit_once("misuse.rs:")?.1.split(':').next()?.parse::<usize>().ok());
    assert_eq!(printed.lines().filter_map(place).collect::<BTreeSet<_>>(), wanted, "{printed}");
    Ok(())
}

#[test]
fn what_no_document_can_say_is_refused_in_rust() -> Result<(), Failure> {
    let statements = r#"use zirbana_declarations::{Backend, Process, Unnamed, app, backend, container, environment, json, node, postgres, queue, route};
fn main() -> Backend {
    let (db, both, alone) = (postgres(), postgres(), postgres());
    let several = app("several", node("api")).processes("web", Process::new().port(1)).processes("admin", Process::new().port(2));
    let api = app("api", node("api"))
        .resources("db", &db)
        .resources("one", &both)
        .resources("two", &both)
        .resources("jobs", queue(Unnamed).database(&alone))
        .resources("mail", queue(Unnamed).database(&both))
        .env("NOWHERE", alone.url())
        .env("STRANGE", several.select(&db).url())
        .env("ENDLESS", json(f64::INFINITY));
    let web = app("web", node("web")).resources("db", &db);
    let search = container("search", "i").env("URL", db.url());
    let live = environment("live").containers(search).routes(route(&several));
    backend("studio").apps([api, web, several]).environments(live)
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
    let statements = r#"use zirbana_declarations::{Backend, Unnamed, app, backend, environment, join, json, node, postgres, queue, route, secret, tree};
fn main() -> Backend {
    let (version, db) = (3, postgres());
    let api = app("api", node("api").env("LABEL", join!(db.host(), ":", version)))
        .resources("db", &db)
        .resources("receipts", queue(Unnamed).message(json!({ "type": "object", "properties": { "order": { "type": "string" } } })))
        .settings("token", secret(format!("{}_{version}", "TOKEN")))
        .env("PATH", format!("/v{version:03}"))
        .env("PORT", join!(db.port()))
        .env("DATA", json(tree!({ "none": null, "half": 0.5, "hosts": [db.host(), "b", 2, join!(db.host(), "/", version)], "empty": {}, "list": [] })));
    backend("studio").apps(&api).environments(environment("live").routes(route(&api)))
}
"#;
    let (document, sites) = Program::new(&Path::new(ROOT).join(DECLARATIONS), statements)?.evaluate()?;
    let output = |field: &str| json!({ "output": { "from": "app:api/database:db", "field": field } });
    let hosts = json!({ "array": [output("host"), "b", 2, { "join": { "parts": [output("host"), "/", 3] } }] });
    let data = json!({ "none": null, "half": 0.5, "hosts": hosts, "empty": { "object": {} }, "list": { "array": [] } });
    let env = json!({ "PATH": "/v003", "PORT": { "join": { "parts": [output("port")] } }, "DATA": { "json": { "value": { "object": data } } } });
    let message = json!({ "type": "object", "properties": { "order": { "type": "string" } } });
    let label = json!({ "join": { "parts": [output("host"), ":", 3] } });
    let wanted = [env, label, json!({ "secret": { "name": "TOKEN_3" } }), message, json!("app:api/process:web")];
    let places = ["/apps/0/env", "/apps/0/source/node/env/LABEL", "/apps/0/settings/token", "/apps/0/resources/receipts/queue/message", "/environments/0/routes/0/target"];
    assert_eq!(places.map(|place| document.pointer(place).cloned()), wanted.map(Some));
    let lines = ["/apps/0", "/apps/0/settings/token", "/apps/0/env/DATA"].map(|place| sites.get(place).map(|(_, line)| *line));
    assert_eq!(lines, [Some(10), Some(13), Some(16)], "each builder stands at the line of its call");
    Ok(())
}

#[test]
fn a_resource_taken_from_an_app_stands_at_the_address_of_its_object_in_rust() -> Result<(), Failure> {
    let statements = r#"use zirbana_declarations::{Backend, app, backend, bucket, environment, grant, node, postgres};
fn main() -> Backend {
    let (db, media, to) = (postgres(), bucket("media"), "shop/production");
    let api = app("api", node("api")).resources("db", &db).resources("files", &media);
    let site = app("site", node("site")).resources("db", api.select(&db));
    let grants = [grant(&db, to), grant(api.select(&db), to), grant(&media, to), grant(api.select(&media), to)];
    backend("studio").apps([&api, &site]).environments(environment("live").grants(grants))
}
"#;
    let (document, _) = Program::new(&Path::new(ROOT).join(DECLARATIONS), statements)?.evaluate()?;
    let database = "app:api/database:db";
    let places = ["/apps/1/resources/db", "/environments/0/grants/0/from", "/environments/0/grants/1/from", "/environments/0/grants/2/from", "/environments/0/grants/3/from"];
    assert_eq!(places.map(|place| document.pointer(place).and_then(Value::as_str)), [database, database, database, "bucket:media", "bucket:media"].map(Some));
    Ok(())
}

#[test]
fn what_another_backend_grants_is_read_and_bound_by_its_address_in_rust() -> Result<(), Failure> {
    let statements = r#"use zirbana_declarations::{Backend, app, backend, environment, granted, node, override_, postgres};
fn main() -> Backend {
    let ledger = granted::database("studio/production/app:books/database:db");
    let shop = app("shop", node("shop")).resources("orders", postgres()).env("LEDGER", ledger.read_url());
    backend("shop").apps(&shop).environments(environment("production").overrides(override_(&shop).resources("orders", &ledger)))
}
"#;
    let (document, sites) = Program::new(&Path::new(ROOT).join(DECLARATIONS), statements)?.evaluate()?;
    let read = json!({ "output": { "from": "studio/production/app:books/database:db", "field": "readUrl" } });
    let found = ["/apps/0/env/LEDGER", "/environments/0/overrides/0/resources/orders"].map(|place| document.pointer(place).cloned());
    assert_eq!(found, [Some(read), Some(json!({ "granted": "studio/production/app:books/database:db" }))]);
    assert_eq!(sites.get("/environments/0/overrides/0/resources/orders/granted").map(|(_, line)| *line), Some(9), "the call that states the address");
    Ok(())
}

#[test]
fn a_field_reaches_the_record_under_any_name_in_rust() -> Result<(), Failure> {
    let (schema, wanted) = spellings()?;
    let package = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let rendered = Builders::compile(&schema).map_err(|errors| errors.first().to_string())?.render(Language::Rust, "zirbana-declarations", "1.0.0");
    let runtime = ["declaration.rs", "evaluation.rs"].map(|file| fs_err::read_to_string(Path::new(ROOT).join(DECLARATIONS).join(file)).map(|text| (file.into(), text)));
    let manifest = "[package]\nname = \"zirbana-declarations\"\nversion = \"1.0.0\"\nedition = \"2024\"\n[lib]\npath = \"lib.rs\"\n[dependencies]\nserde_json = \"1\"\n[workspace]\n";
    let runtime = runtime.into_iter().collect::<io::Result<Vec<_>>>()?;
    iter::chain(rendered, runtime).chain([("Cargo.toml".into(), manifest.to_owned())]).try_for_each(|(path, text)| fs_err::write(package.path().join(path), text))?;
    let statements = r#"use zirbana_declarations::{Backend, Partition, Rest, Window, WindowFrom, backend, delete, github, none};
fn main() -> Backend {
    let window = Window::new(WindowFrom::A).max_age(1);
    backend(5)._2fa(true).read_only(true).window(window).rest(Rest::new()).rules((delete("a"), none("b")))
        .partitions([Partition::time("1d"), Partition::count(7)]).ports(("http", 7)).labels("a", ("http", 7)).labels("b", "http").delivery(github("c"))
}
"#;
    let (document, _) = Program::new(package.path(), statements)?.evaluate()?;
    assert_eq!(document, wanted);
    Ok(())
}
