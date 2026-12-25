use std::ffi::OsString;
use std::fs::{FileTimes, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::process::{Command, Output};
use std::time::SystemTime;
use std::{env, io};

use rstest::rstest;
use serde_json::{Value, json};
use sysexits::ExitCode;
use zirbana::literal;
use zirbana_deployment::development::checkouts::Checkout;
use zirbana_deployment::ownership::checkout;

use super::super::registered;
use super::{Failure, assert_failed, document, engine, folder, listed};

// --- [FIXTURES] ------------------------------------------------------------------------

macro_rules! cargo {
    ($more:literal) => {
        concat!("[workspace]\n\n[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n", $more)
    };
}

const NODE: &str = r#"{ node: { path: "./apps/shop" } }"#;
const RUST: &str = r#"{ rust: { path: "./apps/tiler" } }"#;
const RUST_IMPORT: &str = r#"{ rust: { path: "./apps/tiler", bin: "import" } }"#;
const MAIN: (&str, &str) = ("apps/tiler/src/main.rs", "fn main() {}\n");
const IMPORT: (&str, &str) = ("apps/tiler/src/bin/import.rs", "fn main() {}\n");
const OWN_MODULE: (&str, &str) = ("apps/tiler/src/main.rs", "mod resources;\nfn main() {}\n");
const RUST_CONSUMER: &str = r#"mod resources;
fn main() -> Result<(), resources::Unset> {
    print!("{}", resources::LOG_LEVEL.read()?);
    Ok(())
}
"#;

fn app(source: &str) -> String { format!(r#"export default {{ schema: "<version>", backend: "tools", apps: [{{ id: "app:shop", source: {source}, settings: {{ logLevel: "info" }} }}] }};"#) }

#[track_caller]
fn stdout(output: &Output) -> &[u8] {
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    &output.stdout
}

#[test]
fn typescript_binding_is_imported_under_an_inherited_build_root_and_ignored_by_git() -> Result<(), Failure> {
    let root = folder(&[
        ("backend.ts", &app(NODE)),
        ("node_modules/@shop/base/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/lib" } }"#),
        ("apps/shop/tsconfig.json", r#"{ "extends": "@shop/base", "include": ["lib"], "compilerOptions": { "allowImportingTsExtensions": true, "noEmit": true, "module": "nodenext" } }"#),
        ("apps/shop/package.json", r#"{"type":"module"}"#),
        ("apps/shop/lib/read.ts", "import { resources } from './zirbana/resources.ts'; console.log(resources({ ZIRBANA_LOG_LEVEL: 'quiet' }).logLevel);"),
    ])?;
    let project = root.path().join("apps/shop");
    stdout(&engine(root.path(), &["generate"]).output()?);
    let compiled = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../node_modules/.bin/tsc")).args(["--project", "tsconfig.json"]).current_dir(&project).output()?;
    stdout(&compiled);
    let read = Command::new("node").arg("lib/read.ts").current_dir(&project).output()?;
    assert_eq!(stdout(&read), b"quiet\n");

    let git = || {
        let mut command = Command::new("git");
        command.current_dir(&project).env("GIT_CONFIG_NOSYSTEM", "1").env("GIT_CONFIG_GLOBAL", "/dev/null");
        command
    };
    stdout(&git().args(["init", "--quiet"]).output()?);
    let ignored = git().args(["check-ignore", "--", "lib/zirbana/resources.ts", "lib/read.ts"]).output()?;
    assert_eq!(stdout(&ignored), b"lib/zirbana/resources.ts\n");
    Ok(())
}

#[rstest]
#[case::sole_binary(RUST, cargo!(""), &[], "apps/tiler/src/main.rs")]
#[case::explicit_binary_over_library_and_default(
    RUST_IMPORT,
    cargo!("default-run = \"tiler\"\n\n[lib]\npath = \"src/core/lib.rs\"\n"),
    &[MAIN, ("apps/tiler/src/core/lib.rs", "")],
    "apps/tiler/src/bin/import.rs",
)]
#[case::default_binary(RUST, cargo!("default-run = \"import\"\n"), &[MAIN], "apps/tiler/src/bin/import.rs")]
#[case::library_without_explicit_binary(
    RUST,
    cargo!("\n[lib]\npath = \"src/core/lib.rs\"\n"),
    &[IMPORT],
    "apps/tiler/src/core/lib.rs",
)]
#[case::previously_generated_module(
    RUST,
    cargo!(""),
    &[("apps/tiler/src/resources/.gitignore", "*\n"), ("apps/tiler/src/resources/mod.rs", "retired binding\n")],
    "apps/tiler/src/main.rs",
)]
fn rust_binding_is_available_to_the_selected_crate_root(#[case] source: &str, #[case] manifest: &str, #[case] peers: &[(&str, &str)], #[case] target: &str) -> Result<(), Failure> {
    let definition = app(source);
    let root = folder(&[peers, &[("backend.ts", &definition), ("apps/tiler/Cargo.toml", manifest), (target, RUST_CONSUMER)]].concat())?;
    stdout(&engine(root.path(), &["generate"]).output()?);
    let executable = root.path().join("compiled");
    let target = root.path().join(target);
    let compiled = Command::new("rustc").arg(&target).args(["--edition=2024", "-o"]).arg(&executable).output()?;
    stdout(&compiled);
    let read = Command::new(executable).env("ZIRBANA_LOG_LEVEL", "warn").output()?;
    assert_eq!((stdout(&read), fs_err::read(target.with_file_name("resources/.gitignore"))?), (b"warn".as_slice(), b"*\n".to_vec()));
    Ok(())
}

#[test]
fn built_files_app_reads_the_published_configuration_without_credentials() -> Result<(), Box<dyn core::error::Error>> {
    const DEFINITION: &str = r#"
import { app, backend, files, identity, node, postgres } from "zirbana";

export default backend("studio", app("docs", files("dist", node("./docs")), {
    resources: { auth: identity({ callback: "/login" }), db: postgres() },
    settings: { title: "public website" },
}));
"#;
    const READ: &str = r#"
import { readFileSync } from "node:fs";
import { resources } from "./zirbana/resources.ts";
const config = JSON.parse(readFileSync(new URL("./config.json", import.meta.url), "utf8"));
const found = resources(config);
process.stdout.write(JSON.stringify([found.auth.clientId, found.auth.callback, found.db.host, Object.hasOwn(found.db, "password"), found.title]));
"#;
    let root = folder(&[("backend.ts", DEFINITION), ("docs/read.ts", READ)])?;
    stdout(&engine(root.path(), &["generate"]).output()?);
    let content = json!({
        "ZIRBANA_AUTH_AUDIENCE": "docs",
        "ZIRBANA_AUTH_CALLBACK": "/login",
        "ZIRBANA_AUTH_CLIENT_ID": "public-docs",
        "ZIRBANA_AUTH_DISCOVERY_URL": "https://auth.example.com/.well-known/openid-configuration",
        "ZIRBANA_AUTH_ISSUER": "https://auth.example.com",
        "ZIRBANA_AUTH_JWKS_URL": "https://auth.example.com/keys",
        "ZIRBANA_AUTH_TLS": "true",
        "ZIRBANA_DB_DATABASE": "docs_db",
        "ZIRBANA_DB_HOST": "db.internal",
        "ZIRBANA_DB_PORT": "5432",
        "ZIRBANA_DB_TLS": "false",
        "ZIRBANA_DB_USER": "docs_db",
        "ZIRBANA_TITLE": "public website",
    });
    fs_err::write(root.path().join("docs/config.json"), content.to_string())?;
    let read = Command::new("node").arg("docs/read.ts").current_dir(root.path()).output()?;
    assert_eq!(stdout(&read), br#"["public-docs","/login","db.internal",false,"public website"]"#);
    Ok(())
}

#[test]
fn app_file_keeps_its_identity_until_a_change_requires_replacing_its_bytes() -> Result<(), Failure> {
    let root = folder(&[("backend.ts", &app(NODE)), ("apps/shop/package.json", "{}"), ("probe", "")])?;
    let within = root.path().join("apps/shop/zirbana/resources.ts");
    let emit = || engine(root.path(), &["generate"]).output().map(|output| stdout(&output).to_vec());
    let first = emit()?;
    let mode = fs_err::metadata(root.path().join("probe"))?.permissions().mode() & 0o777;
    fs_err::File::open(&within)?.set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))?;
    let before = fs_err::metadata(&within)?;
    let wanted = fs_err::read(&within)?;
    let again = emit()?;
    let held = fs_err::metadata(&within)?;
    fs_err::write(&within, "edited binding\n")?;
    fs_err::set_permissions(&within, Permissions::from_mode(0o700))?;
    let reader = fs_err::File::open(&within)?;
    let edited = emit()?;
    let restored = fs_err::metadata(&within)?;
    assert_eq!(
        (again, edited, before.permissions().mode() & 0o777, held.ino(), held.modified()?, restored.permissions().mode() & 0o777),
        (first.clone(), first, mode, before.ino(), before.modified()?, mode),
        "unchanged generation preserves file identity and repairs use the mode of a new file"
    );
    assert_eq!((io::read_to_string(reader)?, fs_err::read(&within)?), ("edited binding\n".to_owned(), wanted), "an open reader keeps the old file while the path names its replacement");
    Ok(())
}

#[test]
fn a_folder_without_its_ignore_rule_takes_the_file_an_interrupted_run_or_a_colleague_left() -> Result<(), Failure> {
    let root = folder(&[("backend.ts", &app(NODE)), ("apps/shop/package.json", "{}"), ("apps/shop/zirbana/..gitignore.a1b2c3", "")])?;
    let rule = root.path().join("apps/shop/zirbana/.gitignore");
    let emit = || engine(root.path(), &["generate"]).output().map(|output| stdout(&output).to_vec());
    let first = emit()?;
    assert_eq!(fs_err::read_to_string(&rule)?, "*\n", "a staged file of a stopped run is no file of the app");
    fs_err::remove_file(&rule)?;
    let file = rule.with_file_name("resources.ts");
    let current = fs_err::read_to_string(&file)?;
    fs_err::write(&file, current.replace("ZIRBANA_LOG_LEVEL", "ZIRBANA_FORMER"))?;
    assert_eq!((emit()?, fs_err::exists(&rule)?, fs_err::read_to_string(&file)?), (first, false, current), "a file checked in without the rule follows the definition");
    Ok(())
}

#[test]
fn fixture_can_resolve_its_app_relative_sql_from_the_registered_project_root() -> Result<(), Failure> {
    let root = folder(&[
        (
            "backend.ts",
            r#"export default { schema: "<version>", backend: "tools", apps: [{
                id: "app:shop", source: { node: { path: "./apps/shop" } },
                resources: { db: { postgres: { extensions: ["vector"], structure: "./sql" } } },
            }] };"#,
        ),
        ("apps/shop/read.ts", "import { fixtures } from './zirbana/resources.ts'; console.log(JSON.stringify(fixtures.db.request));"),
        ("apps/shop/sql/inventory.sql", "CREATE TABLE inventory (sku text PRIMARY KEY);\n"),
    ])?;
    let home = folder(&[])?;
    stdout(&engine(root.path(), &["generate"]).env("HOME", home.path()).output()?);
    let read = Command::new("node").arg("read.ts").current_dir(root.path().join("apps/shop")).output()?;
    let request: Value = zirbana::decoding::read(stdout(&read))?;
    assert_eq!(request, json!({"postgres": {"extensions": ["vector"], "structure": {"folder": "apps/shop/sql", "allow": []}}}));
    let checkouts = fs_err::read_dir(home.path().join(".zirbana/checkouts"))?.map(|entry| entry.map(|held| held.file_name())).collect::<io::Result<Vec<_>>>()?;
    let root = fs_err::canonicalize(root.path())?;
    assert_eq!(checkouts, [OsString::from(&checkout(&literal!(Name, "tools"), &root).name)]);
    let recorded = registered(home.path(), &root)?.ok_or_else(|| io::Error::other("the fixture's project root"))?;
    assert_eq!(recorded, Checkout { folder: root.clone().into(), docker: None });
    let sql = request.pointer("/postgres/structure/folder").and_then(Value::as_str).ok_or_else(|| io::Error::other("the fixture's SQL folder"))?;
    assert_eq!(fs_err::read_to_string(root.join(sql).join("inventory.sql"))?, "CREATE TABLE inventory (sku text PRIMARY KEY);\n");
    Ok(())
}

#[rstest]
#[case::rust_library_named_resources(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("\n[lib]\nname = \"resources\"\n")), ("apps/tiler/src/lib.rs", ""), MAIN],
    ExitCode::DataErr,
    &["app:shop", "its library takes its name"],
)]
#[case::rust_dependency_renamed_resources(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("\n[dependencies]\nresources = { package = \"tiles\", version = \"1\" }\n")), MAIN],
    ExitCode::DataErr,
    &["app:shop", "its dependency `tiles` takes its name"],
)]
#[case::rust_user_module_file(
    RUST, &[("apps/tiler/Cargo.toml", cargo!("")), OWN_MODULE, ("apps/tiler/src/resources.rs", "pub const OWNED: u32 = 7;\n")],
    ExitCode::DataErr,
    &["app:shop", "its own module", "src/resources.rs` takes its name"],
)]
#[case::rust_user_module_directory(
    RUST, &[("apps/tiler/Cargo.toml", cargo!("")), OWN_MODULE, ("apps/tiler/src/resources/mod.rs", "pub const OWNED: u32 = 9;\n")],
    ExitCode::DataErr, &["app:shop", "src/resources` cannot be written", "a folder with the app's own `mod.rs`"],
)]
#[case::rust_ambiguous_binary(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, IMPORT], ExitCode::DataErr, &["app:shop", "no unique binary", "import, tiler"])]
#[case::rust_missing_explicit_binary(
    r#"{ rust: { path: "./apps/tiler", bin: "tiles" } }"#,
    &[("apps/tiler/Cargo.toml", cargo!("default-run = \"tiler\"\n")), MAIN],
    ExitCode::DataErr,
    &["app:shop", "no binary `tiles`"],
)]
fn app_layout_refusal_preserves_every_existing_file(#[case] source: &str, #[case] files: &[(&str, &str)], #[case] status: ExitCode, #[case] parts: &[&str]) -> io::Result<()> {
    let definition = app(source);
    let root = folder(&[files, &[("backend.ts", definition.as_str())]].concat())?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["generate"]).output()?;
    assert_failed(&output, status, parts);
    assert_eq!(listed(root.path())?, before);
    let contents = files.iter().map(|(path, _)| fs_err::read_to_string(root.path().join(path))).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(contents, files.iter().map(|(_, expected)| *expected).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn a_non_csharp_project_gets_no_csharp_binding() -> Result<(), Failure> {
    let root = folder(&[("backend.ts", &app(r#"{ dotnet: { path: "./apps/api/Api.fsproj" } }"#)), ("apps/api/Api.fsproj", r#"<Project Sdk="Microsoft.NET.Sdk" />"#)])?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["generate"]).output()?;
    assert_eq!((stdout(&output), listed(root.path())?), (b"".as_slice(), before));
    Ok(())
}

#[test]
fn two_apps_cannot_claim_the_same_binding_through_a_directory_alias() -> io::Result<()> {
    let root = folder(&[
        (
            "backend.ts",
            r#"export default { schema: "<version>", backend: "tools", apps: [
            { id: "app:shop", source: { node: { path: "./shared" } }, settings: { shopLabel: "north" } },
            { id: "app:admin", source: { node: { path: "./alias" } }, settings: { adminLabel: "south" } },
        ] };"#,
        ),
        ("shared/package.json", "{}"),
    ])?;
    fs_err::os::unix::fs::symlink("shared", root.path().join("alias"))?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["generate"]).output()?;
    assert_failed(&output, ExitCode::DataErr, &["app:admin", "shared/zirbana/resources.ts", "app `shop` takes its name"]);
    assert_eq!(listed(root.path())?, before);
    Ok(())
}

#[rstest]
#[case::unmarked_file("resources.ts", "export const userOwned = 7;\n")]
#[case::different_ignore_rule(".gitignore", "*.tmp\n")]
fn a_user_owned_target_allows_reading_and_prevents_publication(#[case] name: &str, #[case] user_contents: &str) -> Result<(), Failure> {
    let path = format!("apps/admin/zirbana/{name}");
    let root = folder(&[
        (
            "backend.ts",
            r#"export default { schema: "<version>", backend: "tools", apps: [
            { id: "app:shop", source: { node: { path: "./apps/shop" } } },
            { id: "app:admin", source: { node: { path: "./apps/admin" } } },
        ] };"#,
        ),
        ("apps/shop/package.json", "{}"),
        (&path, user_contents),
    ])?;
    let before = listed(root.path())?;
    let checked = engine(root.path(), &["config"]).output()?;
    let inspected = document(&checked)?;
    assert_eq!(
        inspected,
        json!({"schema": super::VERSION, "backend": "tools", "apps": [
            {"id": "app:shop", "source": {"node": {"path": "./apps/shop"}}},
            {"id": "app:admin", "source": {"node": {"path": "./apps/admin"}}},
        ]}),
        "reading returns the declaration despite the binding conflict"
    );
    assert_eq!((listed(root.path())?, fs_err::read_to_string(root.path().join(&path))?), (before.clone(), user_contents.to_owned()));
    let output = engine(root.path(), &["generate"]).output()?;
    assert_failed(&output, ExitCode::DataErr, &["app:admin", "apps/admin/zirbana` cannot be written", &format!("the app's own `{name}`")]);
    assert_eq!((listed(root.path())?, fs_err::read_to_string(root.path().join(&path))?), (before, user_contents.to_owned()));
    Ok(())
}
