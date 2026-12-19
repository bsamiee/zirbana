use std::collections::BTreeMap;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use rstest::rstest;
use secrecy::SecretString;
use sysexits::ExitCode;
use zirbana_deployment::{DeploymentError, public_configuration};
use zirbana_document::{Key, Refusal, Setting, read};

use super::{engine, folder, listed, ordered};

// --- [FIXTURES] ------------------------------------------------------------------------

macro_rules! cargo {
    ($more:literal) => {
        concat!("[workspace]\n\n[package]\nname = \"tiler\"\nversion = \"0.1.0\"\nedition = \"2024\"\n", $more)
    };
}

const NODE: &str = r#"{ node: { folder: "./apps/shop" } }"#;
const DOTNET: &str = r#"{ dotnet: { project: "./apps/api/Api.csproj" } }"#;
const PYTHON_APP: &str = r#"{ python: { folder: "./apps/ingest" } }"#;
const PYPROJECT: (&str, &str) = ("apps/ingest/pyproject.toml", "[project]\nname = \"ingest\"\nversion = \"0.1.0\"\n");
const RUST: &str = r#"{ rust: { folder: "./apps/tiler" } }"#;
const RUST_IMPORT: &str = r#"{ rust: { folder: "./apps/tiler", bin: "import" } }"#;
const MAIN: (&str, &str) = ("apps/tiler/src/main.rs", "fn main() {}\n");
const IMPORT: (&str, &str) = ("apps/tiler/src/bin/import.rs", "fn main() {}\n");
const OWN_MODULE: (&str, &str) = ("apps/tiler/src/main.rs", "mod backend;\nfn main() {}\n");

fn app(source: &str) -> String {
    let fields = r#"needs: { db: { postgres: { extensions: ["vector"] } } }, settings: { logLevel: { setting: "info" }, stripeKey: "secret" }"#;
    format!(r#"export default {{ schema: "<version>", backend: "tools", apps: [{{ id: "app:shop", source: {source}, {fields} }}] }};"#)
}

// --- [RESOURCES]

#[rstest]
#[case::typescript_in_the_root_its_config_states(NODE, &[("apps/shop/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "src" } } // the app's own"#)], "apps/shop/src/zirbana/resources.ts")]
#[case::typescript_in_the_root_a_package_in_node_modules_states(
    NODE,
    &[("node_modules/@shop/base/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/lib" } }"#), ("apps/shop/tsconfig.json", r#"{ "extends": "@shop/base" }"#)],
    "apps/shop/lib/zirbana/resources.ts",
)]
#[case::dotnet_beside_its_project_file(DOTNET, &[("apps/api/Api.csproj", r#"<Project Sdk="Microsoft.NET.Sdk.Web" />"#)], "apps/api/zirbana/Zirbana.g.cs")]
#[case::python_inside_its_package_under_src(PYTHON_APP, &[PYPROJECT, ("apps/ingest/src/ingest/__init__.py", "")], "apps/ingest/src/ingest/zirbana/__init__.py")]
#[case::python_inside_the_package_it_has_yet_to_hold(PYTHON_APP, &[PYPROJECT], "apps/ingest/ingest/zirbana/__init__.py")]
#[case::rust_beside_its_binary_root(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN], "apps/tiler/src/backend/mod.rs")]
#[case::rust_beside_the_binary_bin_names(RUST_IMPORT, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, IMPORT], "apps/tiler/src/bin/backend/mod.rs")]
#[case::rust_beside_the_binary_default_run_names(RUST, &[("apps/tiler/Cargo.toml", cargo!("default-run = \"import\"\n")), MAIN, IMPORT], "apps/tiler/src/bin/backend/mod.rs")]
#[case::rust_beside_its_library_over_the_binary_bin_names(
    RUST_IMPORT,
    &[("apps/tiler/Cargo.toml", cargo!("\n[lib]\npath = \"src/core/lib.rs\"\n")), ("apps/tiler/src/core/lib.rs", ""), IMPORT],
    "apps/tiler/src/core/backend/mod.rs",
)]
#[case::rust_over_a_folder_the_engine_wrote(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, ("apps/tiler/src/backend/.gitignore", "*\n"), ("apps/tiler/src/backend/mod.rs", "// stale\n")],
    "apps/tiler/src/backend/mod.rs",
)]
fn app_file_sits_where_its_project_reads_it_in_a_folder_ignoring_itself(#[case] source: &str, #[case] files: &[(&str, &str)], #[case] file: &str) -> io::Result<()> {
    let definition = app(source);
    let root = folder(&[files, &[("backend.ts", definition.as_str())]].concat())?;
    let output = engine(root.path(), &["emit"]).output()?;
    let within = root.path().join(file);
    let ignored = within.parent().map(|parent| fs_err::read_to_string(parent.join(".gitignore"))).transpose()?;
    let written = fs_err::read_to_string(&within)?;
    assert_eq!(
        (ExitCode::try_from(output.status), ignored.as_deref(), written.contains("Resources")),
        (Ok(ExitCode::Ok), Some("*\n"), true),
        "status, a `.gitignore` of `*` beside the file, and the file the engine wrote at `{file}`: {}",
        String::from_utf8_lossy(&output.stderr)
    );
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
    let mut configuration = zirbana_document::decoded(&emitted.stdout)?;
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
    let public = read::<BTreeMap<&str, &str>>(&content)?;
    assert_eq!(
        public.into_keys().collect::<Vec<_>>(),
        [
            "ZIRBANA_AUTH_AUDIENCE",
            "ZIRBANA_AUTH_CALLBACK",
            "ZIRBANA_AUTH_CLIENT_ID",
            "ZIRBANA_AUTH_DISCOVERY_URL",
            "ZIRBANA_AUTH_ISSUER",
            "ZIRBANA_AUTH_JWKS_URL",
            "ZIRBANA_AUTH_TLS",
            "ZIRBANA_DB_DATABASE",
            "ZIRBANA_DB_HOST",
            "ZIRBANA_DB_PORT",
            "ZIRBANA_DB_TLS",
            "ZIRBANA_DB_USER",
            "ZIRBANA_TITLE",
        ]
    );
    fs_err::write(root.path().join("docs/config.json"), content)?;
    let read = Command::new("node").arg("docs/read.ts").current_dir(root.path()).output()?;
    assert!(read.status.success(), "{}", String::from_utf8_lossy(&read.stderr));
    assert_eq!(read.stdout, br#"["public-docs","/login","db.internal",false,"public website"]"#);

    app.settings.insert(Key::try_new("privateKey")?, Setting::Secret);
    assert!(matches!(public_configuration(app, Vec::new()), Err(DeploymentError::AppOption { app, reason }) if app.as_ref() == "docs" && reason.contains("`privateKey`")));
    Ok(())
}

#[test]
fn app_file_takes_a_new_files_mode_and_is_written_again_only_when_its_bytes_differ() -> io::Result<()> {
    let root = folder(&[("backend.ts", &app(NODE)), ("apps/shop/package.json", "{}"), ("probe", "")])?;
    let within = root.path().join("apps/shop/zirbana/resources.ts");
    let ran = |at: &Path| engine(at, &["emit"]).output().map(|output| ExitCode::try_from(output.status));
    let first = ran(root.path())?;
    let (mode, stamped) = (fs_err::metadata(&within)?.permissions().mode(), fs_err::metadata(&within)?.modified()?);
    let wanted = fs_err::read(&within)?;
    let again = ran(root.path())?;
    let held = fs_err::metadata(&within)?.modified()?;
    fs_err::write(&within, "// edited\n")?;
    let edited = ran(root.path())?;
    assert_eq!(
        ([first, again, edited], mode & 0o777, held, fs_err::read(&within)?),
        ([Ok(ExitCode::Ok), Ok(ExitCode::Ok), Ok(ExitCode::Ok)], fs_err::metadata(root.path().join("probe"))?.permissions().mode() & 0o777, stamped, wanted),
        "three runs, the mode a file `fs::write` makes, no write over bytes that hold, and a write over an edit"
    );
    Ok(())
}

#[test]
fn run_writing_app_files_records_its_root_and_gives_each_fixture_its_structure_from_it() -> io::Result<()> {
    let definition = app(NODE).replace(r#"extensions: ["vector"]"#, r#"extensions: ["vector"], structure: "./sql""#);
    let root = folder(&[("backend.ts", &definition), ("apps/shop/package.json", "{}")])?;
    let output = engine(root.path(), &["emit"]).output()?;
    let file = fs_err::read_to_string(root.path().join("apps/shop/zirbana/resources.ts"))?;
    let roots = fs_err::read_dir(root.path().join(".zirbana/roots"))?.map(|entry| entry.and_then(|held| fs_err::read(held.path()).map(|bytes| (held.file_name(), bytes))));
    let roots = roots.collect::<io::Result<Vec<_>>>()?;
    let named = roots.iter().map(|(name, bytes)| (name.len(), name.to_str().is_some_and(|text| text.bytes().all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())), bytes.clone()));
    let canonical = fs_err::canonicalize(&root)?.into_os_string().into_encoded_bytes();
    assert_eq!(
        (ExitCode::try_from(output.status), file.contains(r#"{"postgres":{"extensions":["vector"],"structure":{"folder":"apps/shop/sql","allow":[]}}}"#), named.collect::<Vec<_>>()),
        (Ok(ExitCode::Ok), true, vec![(12, true, canonical)]),
        "status, the request of `db` holding its `structure` as a path from the root, and one entry of 12 lowercase hex digits holding the root's canonical path: {file}"
    );
    Ok(())
}

#[rstest]
#[case::typescript_config_extending_a_package_no_folder_holds(
    NODE,
    &[("apps/shop/tsconfig.json", r#"{ "extends": "@tsconfig/node26/tsconfig.json" }"#)],
    ExitCode::DataErr,
    &["app `shop`", "@tsconfig/node26/tsconfig.json"],
)]
#[case::dotnet_app_of_an_fsharp_project(r#"{ dotnet: { project: "./apps/api/Api.fsproj" } }"#, &[("apps/api/Api.fsproj", r#"<Project Sdk="Microsoft.NET.Sdk" />"#)], ExitCode::Ok, &[])]
#[case::rust_library_named_backend(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("\n[lib]\nname = \"backend\"\n")), ("apps/tiler/src/lib.rs", ""), MAIN],
    ExitCode::DataErr,
    &["app `shop`", "its library takes the name `backend`"],
)]
#[case::rust_dependency_renamed_backend(
    RUST,
    &[("apps/tiler/Cargo.toml", cargo!("\n[dependencies]\nbackend = { package = \"tiles\", version = \"1\" }\n")), MAIN],
    ExitCode::DataErr,
    &["app `shop`", "its dependency `tiles`"],
)]
#[case::rust_module_file_of_its_own(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), OWN_MODULE, ("apps/tiler/src/backend.rs", "")], ExitCode::DataErr, &["app `shop`", "src/backend.rs`"])]
#[case::rust_module_name_held_by_a_file(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, ("apps/tiler/src/backend", "")], ExitCode::DataErr, &["app `shop`", "its own module", "src/backend`"])]
#[case::rust_binaries_and_none_named(RUST, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN, IMPORT], ExitCode::DataErr, &["app `shop`", "no one binary, which `bin` must name"])]
#[case::rust_bin_naming_no_binary(r#"{ rust: { folder: "./apps/tiler", bin: "tiles" } }"#, &[("apps/tiler/Cargo.toml", cargo!("")), MAIN], ExitCode::DataErr, &["app `shop`", "no binary `tiles`"])]
fn app_file_refused_or_left_out_writes_nothing(#[case] source: &str, #[case] files: &[(&str, &str)], #[case] status: ExitCode, #[case] parts: &[&str]) -> io::Result<()> {
    let definition = app(source);
    let root = folder(&[files, &[("backend.ts", definition.as_str())]].concat())?;
    let before = listed(root.path())?;
    let output = engine(root.path(), &["emit"]).output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        (ExitCode::try_from(output.status), ordered(&stderr, parts), listed(root.path())?),
        (Ok(status), parts, before),
        "status, the parts stderr names in order, and the definition's folder as it was: {stderr}"
    );
    Ok(())
}

#[test]
fn python_app_imports_its_resources_and_fixtures_from_inside_its_package() -> io::Result<()> {
    let definition = concat!(
        r#"export default { schema: "<version>", backend: "tools", apps: [{ id: "app:ingest", source: { python: { folder: "./apps/ingest" } }, "#,
        r#"needs: { db: { postgres: { extensions: ["vector"] } }, jobs: "queue" }, settings: { logLevel: { setting: "info" }, stripeKey: "secret" } }] };"#,
    );
    let root = folder(&[("backend.ts", definition), ("apps/ingest/pyproject.toml", "[project]\nname = \"ingest\"\nversion = \"0.1.0\"\n"), ("apps/ingest/src/ingest/__init__.py", "")])?;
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
    let read = "from ingest.zirbana import fixtures, resources\nr = resources()\nprint(r, r.db.pool_url, r.stripe_key, fixtures.db.request)";
    let ran = Command::new("python3").args(["-B", "-c", read]).current_dir(root.path().join("apps/ingest/src")).env_remove("PYTHONPATH").env_remove("PYTHONHOME").envs(variables).output()?;
    let want = concat!(
        "Resources(db=RelationalDatabase(host='127.0.0.1', port=5432, user='ingest_db', database='ingest_db', tls=False), ",
        "jobs=Queue(store='postgres', name='ingest_jobs', tls=True), log_level='info') ",
        "postgresql://ingest_db:hush-db@127.0.0.1:6432/ingest_db sk_test_hush {\"postgres\":{\"extensions\":[\"vector\"]}}\n",
    );
    assert_eq!(
        (ExitCode::try_from(emitted.status), ran.status.code(), String::from_utf8_lossy(&ran.stdout), String::from_utf8_lossy(&ran.stderr)),
        (Ok(ExitCode::Ok), Some(0), want.into(), "".into()),
        "emit's status, then `from ingest.zirbana import resources` with its queue homed in the database of the app receiving it: {}",
        String::from_utf8_lossy(&emitted.stderr)
    );
    Ok(())
}
