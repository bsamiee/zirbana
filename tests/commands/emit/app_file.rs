use std::collections::BTreeMap;
use std::fs::{FileTimes, Permissions};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};
use std::time::SystemTime;
use std::{env, io, iter};

use rstest::rstest;
use secrecy::SecretString;
use serde_json::{Value, json};
use sysexits::ExitCode;
use zirbana_deployment::application::public_configuration;
use zirbana_deployment::error::DeploymentError;
use zirbana_document::application::Setting;
use zirbana_document::definition::Document;
use zirbana_document::error::Refusal;
use zirbana_document::names::Key;

use super::{Failure, assert_failed, document, engine, folder, listed};

// --- [FIXTURES] ------------------------------------------------------------------------

macro_rules! cargo {
    ($more:literal) => {
        concat!("[workspace]\n\n[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n", $more)
    };
}

const NODE: &str = r#"{ node: { folder: "./apps/shop" } }"#;
const PYPROJECT: (&str, &str) = ("apps/ingest/pyproject.toml", "[project]\nname = \"ingest\"\nversion = \"0.1.0\"\n");
const RUST: &str = r#"{ rust: { folder: "./apps/tiler" } }"#;
const RUST_IMPORT: &str = r#"{ rust: { folder: "./apps/tiler", bin: "import" } }"#;
const MAIN: (&str, &str) = ("apps/tiler/src/main.rs", "fn main() {}\n");
const IMPORT: (&str, &str) = ("apps/tiler/src/bin/import.rs", "fn main() {}\n");
const OWN_MODULE: (&str, &str) = ("apps/tiler/src/main.rs", "mod backend;\nfn main() {}\n");
const RUST_CONSUMER: &str = r#"mod backend;
fn main() -> Result<(), backend::Unset> {
    print!("{}", backend::resources()?.log_level);
    Ok(())
}
"#;

fn app(source: &str) -> String {
    format!(r#"export default {{ schema: "<version>", backend: "tools", apps: [{{ id: "app:shop", source: {source}, settings: {{ logLevel: {{ setting: "info" }} }} }}] }};"#)
}

// --- [RESOURCES]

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
        ("apps/shop/lib/read.ts", r#"import { resources } from './zirbana/resources.ts'; console.log(resources({ ZIRBANA_LOG_LEVEL: 'quiet' }).logLevel);"#),
    ])?;
    let project = root.path().join("apps/shop");
    let emitted = engine(root.path(), &["emit"]).output()?;
    let _document = document(&emitted)?;
    let compiled = Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/node_modules/.bin/tsc")).args(["--project", "tsconfig.json"]).current_dir(&project).output()?;
    stdout(&compiled);
    let read = Command::new("node").arg("lib/read.ts").current_dir(&project).output()?;
    assert_eq!(stdout(&read), b"quiet\n");

    stdout(&Command::new("git").args(["init", "--quiet"]).current_dir(&project).output()?);
    let ignored = Command::new("git").args(["check-ignore", "-v", "--", "lib/zirbana/resources.ts"]).current_dir(&project).output()?;
    assert_eq!(stdout(&ignored), b"lib/zirbana/.gitignore:1:*\tlib/zirbana/resources.ts\n");
    Ok(())
}

#[test]
fn csharp_binding_uses_the_namespace_reported_by_its_project_evaluator() -> Result<(), Failure> {
    let root = folder(&[
        ("backend.ts", &app(r#"{ dotnet: { project: "./apps/api/Api.csproj" } }"#)),
        ("apps/api/Api.csproj", r#"<Project Sdk="Microsoft.NET.Sdk" />"#),
        (
            "host/dotnet",
            r#"#!/bin/sh
case "$1/${2##*/}" in msbuild/Api.csproj) shift 2 ;; *) exit 21 ;; esac
for argument do
    case "$argument" in -getProperty:RootNamespace) printf 'Studio.Shop\n'; exit 0 ;; esac
done
exit 22
"#,
        ),
    ])?;
    let own = root.path().join("host");
    fs_err::set_permissions(own.join("dotnet"), Permissions::from_mode(0o755))?;
    let inherited = env::var_os("PATH").unwrap_or_default();
    let path = env::join_paths(iter::once(own).chain(env::split_paths(&inherited))).map_err(io::Error::other)?;
    let output = engine(root.path(), &["emit"]).env("PATH", path).output()?;
    let _document = document(&output)?;
    let generated = fs_err::read_to_string(root.path().join("apps/api/zirbana/Zirbana.g.cs"))?;
    let namespaces = generated.lines().filter(|line| line.starts_with("global using ") || line.starts_with("namespace ")).collect::<Vec<_>>();
    assert_eq!(namespaces, ["global using @Studio.@Shop;", "namespace @Studio.@Shop;"]);
    Ok(())
}

#[rstest]
#[case::sole_binary(RUST, cargo!(""), &[], "apps/tiler/src/main.rs")]
#[case::explicit_binary(RUST_IMPORT, cargo!("default-run = \"tiler\"\n"), &[MAIN], "apps/tiler/src/bin/import.rs")]
#[case::default_binary(RUST, cargo!("default-run = \"import\"\n"), &[MAIN], "apps/tiler/src/bin/import.rs")]
#[case::library_over_explicit_binary(
    RUST_IMPORT,
    cargo!("\n[lib]\npath = \"src/core/lib.rs\"\n"),
    &[IMPORT],
    "apps/tiler/src/core/lib.rs",
)]
#[case::previously_generated_module(
    RUST,
    cargo!(""),
    &[("apps/tiler/src/backend/.gitignore", "*\n"), ("apps/tiler/src/backend/mod.rs", "retired binding\n")],
    "apps/tiler/src/main.rs",
)]
fn rust_binding_is_available_to_the_selected_crate_root(#[case] source: &str, #[case] manifest: &str, #[case] peers: &[(&str, &str)], #[case] target: &str) -> Result<(), Failure> {
    let definition = app(source);
    let root = folder(&[peers, &[("backend.ts", &definition), ("apps/tiler/Cargo.toml", manifest), (target, RUST_CONSUMER)]].concat())?;
    let output = engine(root.path(), &["emit"]).output()?;
    let _document = document(&output)?;
    let executable = root.path().join("compiled");
    let target = root.path().join(target);
    let compiled = Command::new("rustc").arg(&target).args(["--edition=2024", "-o"]).arg(&executable).output()?;
    stdout(&compiled);
    let read = Command::new(executable).env("ZIRBANA_LOG_LEVEL", "warn").output()?;
    assert_eq!((stdout(&read), fs_err::read(target.with_file_name("backend/.gitignore"))?), (b"warn".as_slice(), b"*\n".to_vec()));
    Ok(())
}

#[test]
fn built_files_app_reads_the_published_configuration_without_credentials() -> Result<(), Box<dyn core::error::Error>> {
    const DEFINITION: &str = r#"
import { app, backend, files, identity, node, postgres, setting } from "zirbana";

export default backend("studio", {
    apps: [app("docs", files("dist", node("./docs")), {
        needs: { auth: identity({ callback: "/login" }), db: postgres() },
        settings: { title: setting("public website") },
    })],
});
"#;
    const READ: &str = r#"
import { readFileSync } from "node:fs";
import { resources } from "./zirbana/resources.ts";
const config = JSON.parse(readFileSync(new URL("./config.json", import.meta.url), "utf8"));
const found = resources(config);
process.stdout.write(JSON.stringify([found.auth.clientId, found.auth.callback, found.db.host, Object.hasOwn(found.db, "password"), found.title]));
"#;
    let root = folder(&[("backend.ts", DEFINITION), ("docs/read.ts", READ)])?;
    let emitted = engine(root.path(), &["emit"]).output()?;
    assert_eq!(ExitCode::try_from(emitted.status), Ok(ExitCode::Ok), "{}", String::from_utf8_lossy(&emitted.stderr));
    let mut configuration = Document::validated(&emitted.stdout)?;
    let app = configuration.apps.first_mut().ok_or("the emitted files app")?;
    let supplied = [
        ("ZIRBANA_AUTH_AUDIENCE", "docs"),
        ("ZIRBANA_AUTH_CALLBACK", "/login"),
        ("ZIRBANA_AUTH_CLIENT_ID", "public-docs"),
        ("ZIRBANA_AUTH_DISCOVERY_URL", "https://auth.example.com/.well-known/openid-configuration"),
        ("ZIRBANA_AUTH_ISSUER", "https://auth.example.com"),
        ("ZIRBANA_AUTH_JWKS_URL", "https://auth.example.com/keys"),
        ("ZIRBANA_AUTH_TLS", "true"),
        ("ZIRBANA_DB_DATABASE", "docs_db"),
        ("ZIRBANA_DB_HOST", "db.internal"),
        ("ZIRBANA_DB_PORT", "5432"),
        ("ZIRBANA_DB_USER", "docs_db"),
        ("ZIRBANA_DB_TLS", "false"),
        ("ZIRBANA_DB_PASSWORD", "test-only"),
        ("ZIRBANA_DB_URL", "postgresql://docs_db:test-only@db.internal:5432/docs_db"),
        ("ZIRBANA_UNDECLARED", "test-only"),
    ];
    let supplied = supplied.into_iter().map(|(name, value)| Ok((name.parse()?, SecretString::from(value)))).collect::<Result<Vec<_>, Refusal>>()?;
    let content = public_configuration(app, supplied)?;
    let public: BTreeMap<&str, &str> = serde_json::from_slice(&content)?;
    assert_eq!(
        public,
        BTreeMap::from([
            ("ZIRBANA_AUTH_AUDIENCE", "docs"),
            ("ZIRBANA_AUTH_CALLBACK", "/login"),
            ("ZIRBANA_AUTH_CLIENT_ID", "public-docs"),
            ("ZIRBANA_AUTH_DISCOVERY_URL", "https://auth.example.com/.well-known/openid-configuration"),
            ("ZIRBANA_AUTH_ISSUER", "https://auth.example.com"),
            ("ZIRBANA_AUTH_JWKS_URL", "https://auth.example.com/keys"),
            ("ZIRBANA_AUTH_TLS", "true"),
            ("ZIRBANA_DB_DATABASE", "docs_db"),
            ("ZIRBANA_DB_HOST", "db.internal"),
            ("ZIRBANA_DB_PORT", "5432"),
            ("ZIRBANA_DB_TLS", "false"),
            ("ZIRBANA_DB_USER", "docs_db"),
            ("ZIRBANA_TITLE", "public website"),
        ])
    );
    fs_err::write(root.path().join("docs/config.json"), content)?;
    let read = Command::new("node").arg("docs/read.ts").current_dir(root.path()).output()?;
    assert_eq!(stdout(&read), br#"["public-docs","/login","db.internal",false,"public website"]"#);

    app.settings.insert(Key::try_new("privateKey")?, Setting::Secret);
    let refusal = "cannot publish the secret setting `privateKey` from a file server";
    core::assert_matches!(public_configuration(app, Vec::new()), Err(DeploymentError::AppOption { app, reason }) if app.as_ref() == "docs" && reason == refusal);
    Ok(())
}

#[test]
fn app_file_keeps_its_identity_until_a_change_requires_replacing_its_bytes() -> Result<(), Failure> {
    let root = folder(&[("backend.ts", &app(NODE)), ("apps/shop/package.json", "{}"), ("probe", "")])?;
    let within = root.path().join("apps/shop/zirbana/resources.ts");
    let emit = || document(&engine(root.path(), &["emit"]).output()?);
    let first = emit()?;
    let mode = fs_err::metadata(root.path().join("probe"))?.permissions().mode() & 0o777;
    fs_err::File::open(&within)?.set_times(FileTimes::new().set_modified(SystemTime::UNIX_EPOCH))?;
    let before = fs_err::metadata(&within)?;
    let wanted = fs_err::read(&within)?;
    let again = emit()?;
    let held = fs_err::metadata(&within)?;
    fs_err::write(&within, "edited binding\n")?;
    fs_err::set_permissions(&within, Permissions::from_mode(0o700))?;
    let edited = emit()?;
    let restored = fs_err::metadata(&within)?;
    assert_eq!(
        (again, edited, before.permissions().mode() & 0o777, held.ino(), held.modified()?, restored.permissions().mode() & 0o777, fs_err::read(&within)?),
        (first.clone(), first, mode, before.ino(), before.modified()?, mode, wanted),
        "unchanged generation preserves the existing inode and mtime, while repairs use the mode of a new file"
    );
    Ok(())
}

#[test]
fn fixture_can_resolve_its_app_relative_sql_from_the_registered_project_root() -> Result<(), Failure> {
    let root = folder(&[
        (
            "backend.ts",
            r#"export default { schema: "<version>", backend: "tools", apps: [{
                id: "app:shop", source: { node: { folder: "./apps/shop" } },
                needs: { db: { postgres: { extensions: ["vector"], structure: "./sql" } } },
            }] };"#,
        ),
        ("apps/shop/read.ts", "import { fixtures } from './zirbana/resources.ts'; console.log(JSON.stringify(fixtures.db));"),
        ("apps/shop/sql/inventory.sql", "CREATE TABLE inventory (sku text PRIMARY KEY);\n"),
    ])?;
    let home = folder(&[])?;
    let output = engine(root.path(), &["emit"]).env("HOME", home.path()).output()?;
    let wire = document(&output)?;
    assert_eq!(wire.pointer("/apps/0/needs/db/postgres/structure"), Some(&json!("./sql")));
    let read = Command::new("node").arg("read.ts").current_dir(root.path().join("apps/shop")).output()?;
    let request: Value = serde_json::from_slice(stdout(&read))?;
    assert_eq!(request, json!({"postgres": {"extensions": ["vector"], "structure": {"folder": "apps/shop/sql", "allow": []}}}));
    let records = fs_err::read_dir(home.path().join(".zirbana/roots"))?.map(|entry| entry.and_then(|held| fs_err::read_to_string(held.path()))).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(records.iter().map(Path::new).collect::<Vec<_>>(), [fs_err::canonicalize(root.path())?.as_path()]);
    let sql = request.pointer("/postgres/structure/folder").and_then(Value::as_str).ok_or_else(|| io::Error::other("the fixture's SQL folder"))?;
    let registered = records.first().ok_or_else(|| io::Error::other("the fixture's project root"))?;
    assert_eq!(fs_err::read_to_string(Path::new(registered).join(sql).join("inventory.sql"))?, "CREATE TABLE inventory (sku text PRIMARY KEY);\n");
    Ok(())
}

#[rstest]
#[case::typescript_config_extending_a_package_no_folder_holds(
    NODE,
    &[("apps/shop/tsconfig.json", r#"{ "extends": "@tsconfig/node26/tsconfig.json" }"#)],
    &["app `shop`", "TypeScript could not evaluate", "tsconfig.json", "@tsconfig/node26/tsconfig.json"],
)]
#[case::rust_library_named_backend(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("\n[lib]\nname = \"backend\"\n")), ("apps/tiler/src/lib.rs", ""), MAIN],
    &["app `shop`", "its library takes the name `backend`"],
)]
#[case::rust_dependency_renamed_backend(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("\n[dependencies]\nbackend = { package = \"tiles\", version = \"1\" }\n")), MAIN],
    &["app `shop`", "its dependency `tiles` takes the name `backend`"],
)]
#[case::rust_user_module_file(
    RUST, &[("apps/tiler/Cargo.toml", cargo!("")), OWN_MODULE, ("apps/tiler/src/backend.rs", "pub const OWNED: u32 = 7;\n")],
    &["app `shop`", "its own module", "src/backend.rs` takes the name `backend`"],
)]
#[case::rust_user_module_directory(
    RUST, &[("apps/tiler/Cargo.toml", cargo!("")), OWN_MODULE, ("apps/tiler/src/backend/mod.rs", "pub const OWNED: u32 = 9;\n")],
    &["app `shop`", "its own module", "src/backend` takes the name `backend`"],
)]
#[case::rust_module_name_held_by_a_file(
    RUST, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, ("apps/tiler/src/backend", "user data")],
    &["app `shop`", "its own module", "src/backend` takes the name `backend`"],
)]
#[case::rust_ambiguous_binary(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, IMPORT], &["app `shop`", "no one binary, which `bin` must name"])]
#[case::rust_missing_explicit_binary(
    r#"{ rust: { folder: "./apps/tiler", bin: "tiles" } }"#,
    &[("apps/tiler/Cargo.toml", cargo!("default-run = \"tiler\"\n")), MAIN],
    &["app `shop`", "no binary `tiles`"],
)]
fn app_layout_refusal_preserves_every_existing_file_and_prints_no_document(#[case] source: &str, #[case] files: &[(&str, &str)], #[case] parts: &[&str]) -> io::Result<()> {
    let definition = app(source);
    let root = folder(&[files, &[("backend.ts", definition.as_str())]].concat())?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_failed(&output, ExitCode::DataErr, parts);
    assert_eq!(listed(root.path())?, before);
    let contents = files.iter().map(|(path, _)| fs_err::read_to_string(root.path().join(path))).collect::<io::Result<Vec<_>>>()?;
    assert_eq!(contents, files.iter().map(|(_, contents)| *contents).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn non_csharp_project_emits_a_document_without_creating_a_csharp_binding() -> Result<(), Failure> {
    let root = folder(&[("backend.ts", &app(r#"{ dotnet: { project: "./apps/api/Api.fsproj" } }"#)), ("apps/api/Api.fsproj", r#"<Project Sdk="Microsoft.NET.Sdk" />"#)])?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_eq!((document(&output)?.pointer("/apps/0/source/dotnet/project"), listed(root.path())?), (Some(&json!("./apps/api/Api.fsproj")), before));
    Ok(())
}

#[test]
fn two_apps_cannot_claim_the_same_binding_through_a_directory_alias() -> io::Result<()> {
    let root = folder(&[
        (
            "backend.ts",
            r#"export default { schema: "<version>", backend: "tools", apps: [
            { id: "app:shop", source: { node: { folder: "./shared" } }, settings: { shopLabel: { setting: "north" } } },
            { id: "app:admin", source: { node: { folder: "./alias" } }, settings: { adminLabel: { setting: "south" } } },
        ] };"#,
        ),
        ("shared/package.json", "{}"),
    ])?;
    symlink("shared", root.path().join("alias"))?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_failed(&output, ExitCode::CantCreat, &["apps `shop` and `admin` both write", "alias/zirbana/resources.ts"]);
    assert_eq!(listed(root.path())?, before);
    Ok(())
}

#[rstest]
#[case::unmarked_file("apps/admin/zirbana/resources.ts", "export const userOwned = 7;\n")]
#[case::different_ignore_rule("apps/admin/zirbana/.gitignore", "*.tmp\n")]
fn a_user_owned_binding_target_prevents_all_publication(#[case] path: &str, #[case] user_contents: &str) -> io::Result<()> {
    let root = folder(&[
        (
            "backend.ts",
            r#"export default { schema: "<version>", backend: "tools", apps: [
            { id: "app:shop", source: { node: { folder: "./apps/shop" } } },
            { id: "app:admin", source: { node: { folder: "./apps/admin" } } },
        ] };"#,
        ),
        ("apps/shop/package.json", "{}"),
        (path, user_contents),
    ])?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["emit"]).output()?;
    assert_failed(&output, ExitCode::CantCreat, &["app `admin` needs its own directory at", "apps/admin/zirbana/.gitignore"]);
    assert_eq!((listed(root.path())?, fs_err::read_to_string(root.path().join(path))?), (before, user_contents.to_owned()));
    Ok(())
}

#[rstest]
#[case::source_layout(&[PYPROJECT, ("apps/ingest/src/ingest/__init__.py", "")], "apps/ingest/src")]
#[case::flat_layout(&[PYPROJECT], "apps/ingest")]
fn python_app_imports_its_resources_and_fixtures_from_inside_its_package(#[case] project: &[(&str, &str)], #[case] from: &str) -> Result<(), Failure> {
    let definition = concat!(
        r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:ingest", source: { python: { folder: "./apps/ingest" } }, "#,
        r#"needs: { db: { postgres: { extensions: ["vector"] } }, jobs: "queue" }, settings: { logLevel: { setting: "info" }, stripeKey: "secret" } }] };"#,
    );
    let root = folder(&[project, &[("backend.ts", definition)]].concat())?;
    let emitted = engine(root.path(), &["emit"]).output()?;
    let variables = [
        ("ZIRBANA_DB_HOST", "127.0.0.1"),
        ("ZIRBANA_DB_PORT", "5432"),
        ("ZIRBANA_DB_USER", "ingest_db"),
        ("ZIRBANA_DB_PASSWORD", "hush-db"),
        ("ZIRBANA_DB_DATABASE", "ingest_db"),
        ("ZIRBANA_DB_URL", "postgresql://ingest_db:hush-db@127.0.0.1:5432/ingest_db"),
        ("ZIRBANA_DB_POOL_URL", "postgresql://ingest_db:hush-db@127.0.0.1:6432/ingest_db"),
        ("ZIRBANA_DB_READ_URL", "postgresql://ingest_db_read:hush-db-read@127.0.0.1:5432/ingest_db"),
        ("ZIRBANA_DB_TLS", "false"),
        ("ZIRBANA_JOBS_STORE", "postgres"),
        ("ZIRBANA_JOBS_URL", "postgresql://ingest_jobs:hush-jobs@127.0.0.1:5432/ingest_db"),
        ("ZIRBANA_JOBS_NAME", "ingest_jobs"),
        ("ZIRBANA_JOBS_TLS", "true"),
        ("ZIRBANA_LOG_LEVEL", "info"),
        ("ZIRBANA_STRIPE_KEY", "sk_test_hush"),
    ];
    let read = r#"from dataclasses import fields
from json import dumps, loads
from ingest.zirbana import fixtures, resources
r = resources()
print(dumps({
    "fields": sorted(field.name for field in fields(r)),
    "db": [r.db.host, r.db.port, r.db.tls, r.db.pool_url, r.db.read_url],
    "jobs": [r.jobs.store, r.jobs.name, r.jobs.tls],
    "settings": [r.log_level, r.stripe_key],
    "fixture": loads(fixtures.db.request),
    "fixture_matches": isinstance(r.db, fixtures.db.record),
    "hidden": all(text not in repr(r) for text in (r.db.password, r.db.pool_url, r.stripe_key)),
}))"#;
    let _document = document(&emitted)?;
    let ran =
        Command::new("python3").args(["-B", "-c", read]).current_dir(root.path().join(from)).env_remove("PYTHONPATH").env_remove("PYTHONHOME").env_remove("PYTHONSAFEPATH").envs(variables).output()?;
    let resources: Value = serde_json::from_slice(stdout(&ran))?;
    assert_eq!(
        resources,
        json!({
            "fields": ["db", "jobs", "log_level", "stripe_key"],
            "db": ["127.0.0.1", 5432, false, "postgresql://ingest_db:hush-db@127.0.0.1:6432/ingest_db", "postgresql://ingest_db_read:hush-db-read@127.0.0.1:5432/ingest_db"],
            "jobs": ["postgres", "ingest_jobs", true],
            "settings": ["info", "sk_test_hush"],
            "fixture": {"postgres": {"extensions": ["vector"]}},
            "fixture_matches": true,
            "hidden": true,
        })
    );
    Ok(())
}
