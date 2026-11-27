use core::{assert_matches, fmt};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::string::FromUtf8Error;

use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_catalog::{Member, Property};
use zirbana_codegen::typescript::resources::Config;
use zirbana_codegen::{App, ConfigError, Need, Unplaced, csharp, python, rust, typescript};
use zirbana_types::{Category, Key, Name, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Language {
    TypeScript,
    Python,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const PORTFOLIO: [(&str, &str); 51] = [
    ("ZIRBANA_API_URL", "https://api.example.com"),
    ("ZIRBANA_CACHE_HOST", "127.0.0.1"),
    ("ZIRBANA_CACHE_PASSWORD", "hush-cache"),
    ("ZIRBANA_CACHE_PORT", "6380"),
    ("ZIRBANA_CACHE_PREFIX", "portfolio.cache:"),
    ("ZIRBANA_CACHE_TLS", "false"),
    ("ZIRBANA_CACHE_URL", "redis://portfolio.cache:hush-cache@127.0.0.1:6380"),
    ("ZIRBANA_CACHE_USER", "portfolio.cache"),
    ("ZIRBANA_DB_DATABASE", "portfolio_db"),
    ("ZIRBANA_DB_HOST", "127.0.0.1"),
    ("ZIRBANA_DB_PASSWORD", "hush-db"),
    ("ZIRBANA_DB_POOL_URL", "postgresql://portfolio_db:hush-db@127.0.0.1:6432/portfolio_db"),
    ("ZIRBANA_DB_PORT", "5432"),
    ("ZIRBANA_DB_READ_URL", "postgresql://portfolio_db_read:hush-db-read@127.0.0.1:5432/portfolio_db"),
    ("ZIRBANA_DB_TLS", "false"),
    ("ZIRBANA_DB_URL", "postgresql://portfolio_db:hush-db@127.0.0.1:5432/portfolio_db"),
    ("ZIRBANA_DB_USER", "portfolio_db"),
    ("ZIRBANA_EVENTS_APP", "portfolio"),
    ("ZIRBANA_EVENTS_NAME", "portfolio.events"),
    ("ZIRBANA_EVENTS_STORE", "postgres"),
    ("ZIRBANA_EVENTS_TLS", "false"),
    ("ZIRBANA_EVENTS_URL", "postgresql://portfolio_events:hush-events@127.0.0.1:5432/portfolio_db"),
    ("ZIRBANA_FILES_ACCESS_KEY_ID", "fk"),
    ("ZIRBANA_FILES_BUCKET", "portfolio-files"),
    ("ZIRBANA_FILES_ENDPOINT", "http://127.0.0.1:8333"),
    ("ZIRBANA_FILES_REGION", "us-east-1"),
    ("ZIRBANA_FILES_SECRET_ACCESS_KEY", "hush-files"),
    ("ZIRBANA_FILES_TLS", "false"),
    ("ZIRBANA_JOBS_NAME", "portfolio_jobs"),
    ("ZIRBANA_JOBS_STORE", "postgres"),
    ("ZIRBANA_JOBS_TLS", "false"),
    ("ZIRBANA_JOBS_URL", "postgresql://portfolio_jobs:hush-jobs@127.0.0.1:5432/portfolio_db"),
    ("ZIRBANA_LOG_LEVEL", "warn"),
    ("ZIRBANA_MEDIA_ACCESS_KEY_ID", "mk"),
    ("ZIRBANA_MEDIA_BUCKET", "portfolio-media"),
    ("ZIRBANA_MEDIA_ENDPOINT", "https://127.0.0.1:8334"),
    ("ZIRBANA_MEDIA_REGION", "us-east-1"),
    ("ZIRBANA_MEDIA_SECRET_ACCESS_KEY", "hush-media"),
    ("ZIRBANA_MEDIA_TLS", "true"),
    ("ZIRBANA_SESSIONS_HOST", "127.0.0.1"),
    ("ZIRBANA_SESSIONS_PASSWORD", "hush-sessions"),
    ("ZIRBANA_SESSIONS_PORT", "65535"),
    ("ZIRBANA_SESSIONS_PREFIX", "portfolio.sessions:"),
    ("ZIRBANA_SESSIONS_TLS", "false"),
    ("ZIRBANA_SESSIONS_URL", "redis://portfolio.sessions:hush-sessions@127.0.0.1:65535"),
    ("ZIRBANA_SESSIONS_USER", "portfolio.sessions"),
    ("ZIRBANA_STRIPE_KEY", "sk_test_hush"),
    ("ZIRBANA_UPLOADS_NAME", "uploads"),
    ("ZIRBANA_UPLOADS_STORE", "postgres"),
    ("ZIRBANA_UPLOADS_TLS", "false"),
    ("ZIRBANA_UPLOADS_URL", "postgresql://portfolio_uploads:hush-uploads@127.0.0.1:5432/portfolio_db"),
];

const PROPERTIES: [(&str, &str); 19] = [
    ("ACCESS_KEY_ID", "fk"),
    ("APP", "portfolio"),
    ("BUCKET", "portfolio-files"),
    ("DATABASE", "portfolio_db"),
    ("ENDPOINT", "http://127.0.0.1:8333"),
    ("HOST", "127.0.0.1"),
    ("NAME", "portfolio_jobs"),
    ("PASSWORD", "hush-password"),
    ("POOL_URL", "postgresql://portfolio_db:hush-password@127.0.0.1:6432/portfolio_db"),
    ("PORT", "5432"),
    ("PREFIX", "portfolio.cache:"),
    ("READ_URL", "postgresql://portfolio_db_read:hush-read@127.0.0.1:5432/portfolio_db"),
    ("REGION", "us-east-1"),
    ("SECRET_ACCESS_KEY", "hush-secret"),
    ("STORE", "postgres"),
    ("TLS", "true"),
    ("URL", "postgresql://portfolio_db:hush-password@127.0.0.1:5432/portfolio_db"),
    ("USER", "portfolio_db"),
    ("ZIRBANA_DB_HOST", "10.0.0.9"),
];

const FOLDER: &str = "/repo/apps/portfolio";
const PROJECT: &str = "/repo/apps/portfolio/tsconfig.json";
const API: &str = "/repo/apps/api";

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Text(#[from] FromUtf8Error),
    #[error("`{}` ended {status}: {printed}", program.display())]
    Ended { program: PathBuf, status: ExitStatus, printed: String },
    #[error("the file threw: {message}")]
    Thrown { message: String },
    #[error(transparent)]
    Named(#[from] Refusal),
    #[error(transparent)]
    Written(#[from] fmt::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("`{}` takes no app file", project.display())]
    Unplaced { project: PathBuf },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn ran(language: Language, file: &Path, variables: &[(&str, &str)], read: &str) -> Result<String, Failure> {
    const NODE: &str = r#"
const [file, read] = process.argv.slice(1);
const [{ resources, fixtures }, { inspect }] = await Promise.all([import(file), import("node:util")]);
try {
    process.stdout.write(String(new Function("resources", "fixtures", "inspect", `return ${read}`)(resources, fixtures, inspect)));
} catch (error) {
    if (!(error instanceof Error) || error.constructor !== Error) throw error;
    process.stderr.write(error.message);
    process.exitCode = 3;
}
"#;
    const PYTHON: &str = r#"
import importlib.util, json, os, sys
path, read = sys.argv[1:]
spec = importlib.util.spec_from_file_location("resources", path)
file = sys.modules["resources"] = importlib.util.module_from_spec(spec)
spec.loader.exec_module(file)
try:
    sys.stdout.write(str(eval(read, {"file": file, "os": os, "json": json})))
except LookupError as error:
    if type(error) is not LookupError:
        raise
    sys.stderr.write(str(error))
    sys.exit(3)
"#;
    let (program, flags, script) = match language {
        Language::TypeScript => (PathBuf::from("node"), ["--input-type=module", "--eval"].as_slice(), NODE),
        Language::Python => (Path::new(env!("CARGO_MANIFEST_DIR")).join("../.venv/bin/python"), ["-I", "-B", "-c"].as_slice(), PYTHON),
    };
    let inherited = std::env::vars_os().filter(|(name, _)| !name.as_encoded_bytes().starts_with(b"ZIRBANA_"));
    let output = Command::new(&program).env_clear().envs(inherited).envs(variables.iter().copied()).args(flags).arg(script).arg(file).arg(read).output()?;
    let (stdout, stderr) = (String::from_utf8(output.stdout)?, String::from_utf8(output.stderr)?);
    match output.status.code() {
        Some(0) => Ok(stdout),
        Some(3) => Err(Failure::Thrown { message: stderr }),
        _ => Err(Failure::Ended { program, status: output.status, printed: stderr }),
    }
}

fn portfolio(file: &str) -> PathBuf { Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/resources/portfolio").join(file) }

fn identity() -> Result<App, Refusal> {
    let shared = [Property::Issuer, Property::DiscoveryUrl, Property::JwksUrl, Property::Audience, Property::Tls];
    let client = [shared.as_slice(), [Property::ClientId, Property::ClientSecret, Property::Callback, Property::Scopes].as_slice()].concat();
    let need = |key: &str, request: Value, properties: &[Property]| -> Result<(Key, Need), Refusal> {
        let variable = format!("ZIRBANA_{}", key.to_uppercase());
        let variables = properties.iter().map(|property| (*property, format!("{variable}_{property}"))).collect();
        Ok((Key::try_new(key)?, Need { category: Category::Identity, member: Member::Zitadel, request, variable, variables }))
    };
    let needs = BTreeMap::from_iter([need("auth", json!({ "identity": {} }), &shared)?, need("login", json!({ "identity": { "callback": "/auth/callback" } }), &client)?]);
    Ok(App { name: Name::try_new("web")?, needs, settings: BTreeMap::new() })
}

fn passed(command: &mut Command) -> Result<(), Failure> {
    let output = command.output()?;
    let printed = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    output.status.success().ok_or_else(|| Failure::Ended { program: PathBuf::from(command.get_program()), status: output.status, printed })
}

fn lookup<'values>(values: &'values [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'values { |name| values.iter().find(|(property, _)| *property == name).map(|(_, value)| (*value).to_owned()) }

fn placed(files: &[(&str, &str)]) -> Result<PathBuf, ConfigError> {
    let configs = files.iter().map(|(path, text)| Config::read(PathBuf::from(path), text).map(|config| (PathBuf::from(path), config))).collect::<Result<BTreeMap<_, _>, _>>()?;
    typescript::resources::path(Path::new(FOLDER), &configs)
}

fn packaged(pyproject: &str, held: &[&str]) -> Result<PathBuf, ConfigError> {
    let held = held.iter().map(|package| Path::new(package).join("__init__.py")).collect::<BTreeSet<_>>();
    Ok(python::resources::packages(Path::new(API), pyproject)?.path(&held))
}

// --- [READING]

#[rstest]
#[case::typescript(
    Language::TypeScript,
    "resources.ts",
    concat!(
        "(() => { const found = resources(); process.env.ZIRBANA_CACHE_PORT = '1'; return [typeof found.cache.port, found.cache.port, resources().cache.port, ",
        "found.sessions.port, typeof found.media.tls, found.media.tls, found.db.tls, found.jobs.store, found.files.forcePathStyle].join(' '); })()",
    ),
    "number 6380 1 65535 boolean true false postgres true"
)]
#[case::python(
    Language::Python,
    "resources.py",
    concat!(
        "(lambda found: (os.environ.update(ZIRBANA_CACHE_PORT='1'), ' '.join(map(str, (type(found.cache.port).__name__, found.cache.port, ",
        "file.resources().cache.port, found.sessions.port, type(found.media.tls).__name__, found.media.tls, found.db.tls, found.jobs.store))))[1])(file.resources())",
    ),
    "int 6380 1 65535 bool True False postgres"
)]
fn record_types_each_value_as_the_variables_stand_at_each_call(#[case] language: Language, #[case] file: &str, #[case] read: &str, #[case] want: &str) -> Result<(), Failure> {
    assert_eq!(ran(language, &portfolio(file), &PORTFOLIO, read)?, want, "a port of 1 and of 65535 as a number, `true` and `false` as a boolean, a store as its word");
    Ok(())
}

#[rstest]
#[case::typescript(Language::TypeScript, "resources.ts", "resources()")]
#[case::python(Language::Python, "resources.py", "file.resources()")]
fn resources_fail_once_naming_every_variable_unset_or_malformed(#[case] language: Language, #[case] file: &str, #[case] read: &str) {
    let changes = [
        ("ZIRBANA_CACHE_PORT", Some("+6380")),
        ("ZIRBANA_DB_PORT", Some("05432")),
        ("ZIRBANA_EVENTS_TLS", Some("True")),
        ("ZIRBANA_JOBS_STORE", Some("valkey")),
        ("ZIRBANA_MEDIA_SECRET_ACCESS_KEY", None),
        ("ZIRBANA_SESSIONS_PORT", Some("65536")),
        ("ZIRBANA_LOG_LEVEL", None),
    ];
    let set = |name: &'static str, held: &'static str| changes.iter().find(|(changed, _)| *changed == name).map_or(Some(held), |(_, value)| *value).map(|value| (name, value));
    let variables = PORTFOLIO.iter().filter_map(|&(name, held)| set(name, held)).collect::<Vec<_>>();
    let want = concat!(
        r#"app portfolio cannot read its resources: ZIRBANA_CACHE_PORT holds "+6380", not a port from 1 to 65535, "#,
        r#"ZIRBANA_DB_PORT holds "05432", not a port from 1 to 65535, ZIRBANA_EVENTS_TLS holds "True", not true or false, "#,
        r#"ZIRBANA_JOBS_STORE holds "valkey", not "postgres", ZIRBANA_MEDIA_SECRET_ACCESS_KEY is not set, "#,
        r#"ZIRBANA_SESSIONS_PORT holds "65536", not a port from 1 to 65535, ZIRBANA_LOG_LEVEL is not set: "#,
        "start it with `zirbana exec portfolio -- <command>`",
    );
    let refused = ran(language, &portfolio(file), &variables, read);
    assert_matches!(refused, Err(Failure::Thrown { message }) if message == want, "each fault of each record and setting, in declaration order, in one refusal");
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    "resources.ts",
    concat!(
        "(() => { const found = resources(); return [[found.db.password, found.db.url, found.db.poolUrl, found.db.readUrl, found.files.secretAccessKey, ",
        "found.stripeKey].join(' '), JSON.stringify(found), inspect(found, { depth: null })].join('\\n'); })()",
    )
)]
#[case::python(
    Language::Python,
    "resources.py",
    concat!(
        "(lambda found: '\\n'.join((' '.join((found.db.password, found.db.url, found.db.pool_url, found.db.read_url, found.files.secret_access_key, ",
        "found.stripe_key)), repr(found), str(found))))(file.resources())",
    )
)]
fn printed_record_hides_each_secret_that_app_code_reads_as_plain_text(#[case] language: Language, #[case] file: &str, #[case] read: &str) -> Result<(), Failure> {
    let found = ran(language, &portfolio(file), &PORTFOLIO, read)?;
    let (plain, printed) = found.split_once('\n').map_or((found.as_str(), None), |(plain, printed)| (plain, Some(printed)));
    let want = concat!(
        "hush-db postgresql://portfolio_db:hush-db@127.0.0.1:5432/portfolio_db postgresql://portfolio_db:hush-db@127.0.0.1:6432/portfolio_db ",
        "postgresql://portfolio_db_read:hush-db-read@127.0.0.1:5432/portfolio_db hush-files sk_test_hush",
    );
    assert_eq!(plain, want, "each password, URL, secret key, and secret setting read as the plain text it is");
    let counted = printed.map(|text| (text.matches("hush").count(), text.matches("portfolio-media").count()));
    assert_eq!(counted, Some((0, 2)), "both default printing forms hold no secret and print the record whole: {printed:?}");
    Ok(())
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    "resources.ts",
    "JSON.stringify([fixtures.jobs, fixtures.uploads, fixtures.db])",
    json!([
        "queue",
        { "receive": { "queue": { "queue": { "name": "uploads" } } } },
        { "postgres": { "extensions": ["vector"], "structure": { "folder": "apps/portfolio/sql", "allow": ["<hazard>"] } } },
    ])
)]
#[case::python(
    Language::Python,
    "resources.py",
    concat!(
        "json.dumps([json.loads(file.fixtures.jobs.request), json.loads(file.fixtures.uploads.request), json.loads(file.fixtures.db.request), ",
        "file.fixtures.uploads.record.__name__])",
    ),
    json!([
        "queue",
        { "receive": { "queue": { "queue": { "name": "uploads" } } } },
        { "postgres": { "extensions": ["vector"], "structure": { "folder": "apps/portfolio/sql", "allow": ["<hazard>"] } } },
        "Queue",
    ])
)]
fn fixtures_hold_each_request_in_its_document_form(#[case] language: Language, #[case] file: &str, #[case] read: &str, #[case] want: Value) -> Result<(), Failure> {
    let found = ran(language, &portfolio(file), &[], read)?;
    let found = serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_str(&found))?;
    assert_eq!(found, want, "a word and a record request as `document.json` states them, a `structure` folder from the definition root, and the record class where the file names one");
    Ok(())
}

// --- [RECORDS]

#[test]
fn typescript_identity_and_its_client_form_are_two_interfaces_tsc_passes() -> Result<(), Failure> {
    const CHECK: &str = "import type { Identity, IdentityClient, Resources } from './resources.ts';

export const auth = (found: Resources): Identity => found.auth;
export const login = (found: Resources): IdentityClient => found.login;
export const callback = (client: IdentityClient): string => client.callback;
";
    const TSCONFIG: &str = r#"{
    "compilerOptions": {
        "strict": true,
        "exactOptionalPropertyTypes": true,
        "isolatedDeclarations": true,
        "declaration": true,
        "emitDeclarationOnly": true,
        "outDir": "out",
        "module": "nodenext",
        "allowImportingTsExtensions": true,
        "noUnusedLocals": true,
        "types": []
    }
}
"#;
    let project = TempDir::new()?;
    fs_err::write(project.path().join("resources.ts"), typescript::resources::written(&identity()?)?)?;
    fs_err::write(project.path().join("check.ts"), CHECK)?;
    fs_err::write(project.path().join("tsconfig.json"), TSCONFIG)?;
    passed(Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("../node_modules/.bin/tsc")).arg("-p").arg(project.path()))
}

#[test]
fn python_identity_and_its_client_form_are_two_record_classes() -> Result<(), Failure> {
    const IDENTITY: [(&str, &str); 14] = [
        ("ZIRBANA_AUTH_AUDIENCE", "301"),
        ("ZIRBANA_AUTH_DISCOVERY_URL", "https://auth.example.com/.well-known/openid-configuration"),
        ("ZIRBANA_AUTH_ISSUER", "https://auth.example.com"),
        ("ZIRBANA_AUTH_JWKS_URL", "https://auth.example.com/oauth/v2/keys"),
        ("ZIRBANA_AUTH_TLS", "true"),
        ("ZIRBANA_LOGIN_AUDIENCE", "302"),
        ("ZIRBANA_LOGIN_CALLBACK", "https://web.example.com/auth/callback"),
        ("ZIRBANA_LOGIN_CLIENT_ID", "web-client"),
        ("ZIRBANA_LOGIN_CLIENT_SECRET", "hush-client"),
        ("ZIRBANA_LOGIN_DISCOVERY_URL", "https://auth.example.com/.well-known/openid-configuration"),
        ("ZIRBANA_LOGIN_ISSUER", "https://auth.example.com"),
        ("ZIRBANA_LOGIN_JWKS_URL", "https://auth.example.com/oauth/v2/keys"),
        ("ZIRBANA_LOGIN_SCOPES", "openid profile"),
        ("ZIRBANA_LOGIN_TLS", "true"),
    ];
    let folder = TempDir::new()?;
    let file = folder.path().join("resources.py");
    fs_err::write(&file, python::resources::written(&identity()?)?)?;
    let read = "(lambda found: ' '.join((type(found.auth).__name__, type(found.login).__name__, found.login.callback)))(file.resources())";
    assert_eq!(ran(Language::Python, &file, &IDENTITY, read)?, "Identity IdentityClient https://web.example.com/auth/callback", "the record class of each form, each built");
    Ok(())
}

#[test]
fn rust_identity_and_its_client_form_are_two_structs_rustc_passes() -> Result<(), Failure> {
    const CHECK: &str = "pub mod backend;

pub fn auth(found: backend::Resources) -> backend::Identity { found.auth }
pub fn login(found: backend::Resources) -> backend::IdentityClient { found.login }
pub fn callback(client: &backend::IdentityClient) -> &str { &client.callback }
";
    let root = TempDir::new()?;
    fs_err::create_dir_all(root.path().join("backend"))?;
    fs_err::write(root.path().join("backend/mod.rs"), rust::written(&identity()?)?)?;
    fs_err::write(root.path().join("lib.rs"), CHECK)?;
    let mut rustc = Command::new("rustc");
    rustc.args(["--edition", "2024", "--crate-type", "lib", "--crate-name", "check", "--emit", "metadata", "-D", "warnings", "--out-dir"]).arg(root.path()).arg(root.path().join("lib.rs"));
    passed(&mut rustc)
}

#[test]
fn csharp_identity_and_its_client_form_are_two_records_dotnet_builds() -> Result<(), Failure> {
    const CHECK: &str = "namespace Web;

public static class Check
{
    public static Resources.IdentityValues Auth(Resources found) => found.Auth;
    public static Resources.IdentityClientValues Login(Resources found) => found.Login;
    public static string Callback(Resources.IdentityClientValues client) => client.Callback;
}
";
    let folder = TempDir::new()?;
    passed(Command::new("dotnet").args(["new", "classlib", "--name", "Web", "--output"]).arg(folder.path()).env("DOTNET_NOLOGO", "1"))?;
    let project = folder.path().join("Web.csproj");
    let (file, namespace) = csharp::placed(&project).ok_or(Failure::Unplaced { project })?;
    fs_err::create_dir_all(file.with_file_name(""))?;
    fs_err::write(&file, csharp::written(&identity()?, &namespace)?)?;
    fs_err::write(folder.path().join("Check.cs"), CHECK)?;
    passed(Command::new("dotnet").args(["build", "-warnaserror"]).arg(folder.path()).env("DOTNET_NOLOGO", "1").env("DOTNET_CLI_TELEMETRY_OPTOUT", "1"))
}

#[test]
#[cfg_attr(dylint_lib = "rasm_lints", expect(stringified_error, reason = "The printed text is the behavior under test: it holds no secret"))]
fn rust_records_read_from_a_lookup_type_each_value_and_hide_each_secret_from_debug() -> Result<(), backend::Unset> {
    let read = lookup(&PROPERTIES);
    let (db, jobs, files) = (backend::RelationalDatabase::read(&read)?, backend::Queue::read(&read)?, backend::ObjectStorage::read(&read)?);
    assert_eq!(
        (db.host.as_str(), db.port.get(), db.tls, db.password.as_str(), db.pool_url.as_str(), jobs.store.to_string(), files.force_path_style),
        ("127.0.0.1", 5432, true, "hush-password", "postgresql://portfolio_db:hush-password@127.0.0.1:6432/portfolio_db", "postgres".to_owned(), true),
        "each value by its property's name, a port as `NonZero<u16>`, `TLS` as a `bool`, a store as its word, each secret as the plain text it is"
    );
    let resources = backend::Resources {
        cache: backend::Cache::read(&read)?,
        db,
        events: backend::Stream::read(&read)?,
        files,
        jobs,
        media: backend::ObjectStorage::read(&read)?,
        sessions: backend::KeyValue::read(&read)?,
        uploads: backend::Queue::read(&read)?,
        api_url: "https://api.example.com".to_owned(),
        log_level: "warn".to_owned(),
        stripe_key: "sk_test_hush".to_owned(),
    };
    let printed = format!("{resources:?}");
    assert_eq!((printed.matches("hush").count(), printed.matches("portfolio-files").count(), printed.contains("warn")), (0, 2, true), "`Debug` holds no secret: {printed}");
    Ok(())
}

#[test]
#[cfg_attr(dylint_lib = "rasm_lints", expect(stringified_error, reason = "The printed text is the behavior under test: each fault named once"))]
fn rust_record_read_names_every_property_unset_or_malformed_once() {
    let read = backend::Cache::read(&lookup(&[("PORT", "0"), ("USER", "u"), ("PASSWORD", "p"), ("PREFIX", "c:"), ("URL", "redis://u:p@127.0.0.1:6380"), ("TLS", "1")]));
    let want = concat!(
        r#"app portfolio cannot read its resources: HOST is not set, PORT holds "0", not a port from 1 to 65535, TLS holds "1", not true or false: "#,
        "start it with `zirbana exec portfolio -- <command>`",
    );
    assert_matches!(read, Err(unset) if [unset.to_string(), format!("{unset:?}")] == [want, want], "`Display` and the `Debug` a `main` prints");
}

#[test]
fn rust_fixture_pairs_its_request_with_the_reading_of_its_record() -> Result<(), backend::Unset> {
    let (request, read): backend::Fixture<backend::Queue> = backend::fixtures::UPLOADS;
    assert_eq!(request, r#"{"receive":{"queue":{"queue":{"name":"uploads"}}}}"#, "the request as `document.json` states it");
    assert_eq!(read(&lookup(&PROPERTIES))?.name, "portfolio_jobs", "the queue record read from a fixture's answer");
    Ok(())
}

// --- [PLACEMENT]

#[rstest]
#[case::no_config(&[], FOLDER)]
#[case::root_a_base_states_through_config_dir(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("/repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/src" } }"#)],
    "/repo/apps/portfolio/src"
)]
#[case::deepest_root_of_the_projects(&[(PROJECT, "{}"), ("/repo/apps/portfolio/tsconfig.build.json", r#"{ "compilerOptions": { "rootDir": "src", }, }"#)], "/repo/apps/portfolio/src")]
#[case::tooling_project_whose_files_hold_no_app_file(
    &[
        ("/repo/apps/portfolio/tsconfig.app.json", r#"{ "compilerOptions": { "rootDir": "src" }, "include": ["src"] }"#),
        ("/repo/apps/portfolio/tsconfig.node.json", r#"{ "compilerOptions": { "rootDir": "config" }, "include": ["config/*.ts"] }"#),
    ],
    "/repo/apps/portfolio/src"
)]
#[case::project_listing_a_file_of_its_root(
    &[("/repo/apps/portfolio/tsconfig.worker.json", r#"{ "compilerOptions": { "rootDir": "worker" }, "files": ["worker/main.ts"] }"#)],
    "/repo/apps/portfolio/worker"
)]
#[case::base_of_a_package_up_the_tree(
    &[(PROJECT, r#"{ "extends": "@acme/tsconfig" }"#), ("/repo/node_modules/@acme/tsconfig/tsconfig.json", r#"{ "compilerOptions": { "rootDir": "${configDir}/lib" } }"#)],
    "/repo/apps/portfolio/lib"
)]
fn typescript_file_sits_in_the_deepest_root_of_the_projects_holding_it(#[case] files: &[(&str, &str)], #[case] root: &str) -> Result<(), ConfigError> {
    assert_eq!(placed(files)?, Path::new(root).join("zirbana/resources.ts"), "each root as `tsc --showConfig` of TypeScript 7.1 gives it");
    Ok(())
}

#[rstest]
#[case::no_json_with_comments(
    &[(PROJECT, r#"{ "compilerOptions": { "rootDir": "src" "strict": true } }"#)],
    |error: &ConfigError| matches!(error, ConfigError::Text { config, source: _ } if config == Path::new(PROJECT))
)]
#[case::root_of_a_number(&[(PROJECT, r#"{ "compilerOptions": { "rootDir": 3 } }"#)], |error: &ConfigError| matches!(error, ConfigError::Options { config, source: _ } if config == Path::new(PROJECT)))]
#[case::extends_naming_no_config_read(
    &[(PROJECT, r#"{ "extends": "./absent" }"#)],
    |error: &ConfigError| matches!(error, ConfigError::Unresolved { config, extends } if config == Path::new(PROJECT) && extends == "./absent")
)]
#[case::configs_extending_each_other(
    &[(PROJECT, r#"{ "extends": "./a.json" }"#), ("/repo/apps/portfolio/a.json", r#"{ "extends": "./tsconfig.json" }"#)],
    |error: &ConfigError| matches!(error, ConfigError::Unplaced { config, fault: Unplaced::Circular } if config == Path::new(PROJECT))
)]
#[case::root_above_the_tree(
    &[(PROJECT, r#"{ "compilerOptions": { "rootDir": "../../../../out" } }"#)],
    |error: &ConfigError| matches!(error, ConfigError::Above { config, path: _, source: _ } if config == Path::new(PROJECT))
)]
#[case::root_a_base_states_from_its_own_folder(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("/repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#)],
    |error: &ConfigError| matches!(error, ConfigError::Roots { config, root, place } if config == Path::new(PROJECT) && root == Path::new("/repo/src") && place == Path::new(FOLDER))
)]
fn typescript_config_tsc_refuses_is_refused_naming_it(#[case] files: &[(&str, &str)], #[case] refused: fn(&ConfigError) -> bool) {
    assert_matches!(placed(files), Err(error) if refused(&error), "the refusal and the config it names");
}

#[rstest]
#[case::uv_package_under_src("[project]\nname = \"api\"", &["/repo/apps/api/src/api"], "/repo/apps/api/src/api")]
#[case::uv_name_spelled("[project]\nname = \"My.App--Name\"", &["/repo/apps/api/src/my_app_name"], "/repo/apps/api/src/my_app_name")]
#[case::uv_module_root_before_its_package("[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-root = \"lib\"", &[], "/repo/apps/api/lib/api")]
#[case::hatchling_root_before_src(
    "[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"",
    &["/repo/apps/api/my_api", "/repo/apps/api/src/my_api"],
    "/repo/apps/api/my_api"
)]
#[case::hatchling_with_no_package_yet("[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"my-api\"", &[], "/repo/apps/api/src/my_api")]
#[case::hatchling_packages_of_its_wheel_over_its_build(
    concat!(
        "[build-system]\nbuild-backend = \"hatchling.build\"\n\n[project]\nname = \"api\"\n\n",
        "[tool.hatch.build]\npackages = [\"lib/core\"]\n\n[tool.hatch.build.targets.wheel]\npackages = [\"src/service\"]",
    ),
    &["/repo/apps/api/src/api"],
    "/repo/apps/api/src/service"
)]
#[case::maturin_python_source(
    "[build-system]\nbuild-backend = \"maturin\"\n\n[project]\nname = \"my-api\"\n\n[tool.maturin]\npython-source = \"python\"\nmodule-name = \"geo._native\"",
    &[],
    "/repo/apps/api/python/geo"
)]
fn python_file_sits_inside_the_package_its_build_backend_builds(#[case] pyproject: &str, #[case] held: &[&str], #[case] package: &str) -> Result<(), ConfigError> {
    assert_eq!(packaged(pyproject, held)?, Path::new(package).join("zirbana/__init__.py"), "DESIGN's package of the backend, with these `__init__.py` held");
    Ok(())
}

#[rstest]
#[case::no_project_table("[tool.uv]\npackage = false")]
#[case::modules_listed("[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-name = [\"api\", \"worker\"]")]
fn python_project_naming_no_one_package_is_refused_at_its_path(#[case] pyproject: &str) {
    assert_matches!(packaged(pyproject, &[]), Err(ConfigError::Pyproject { config, source: _ }) if config == Path::new(API).join("pyproject.toml"));
}

#[rstest]
#[case::hyphen("apps/api/my-api.csproj", Some(("apps/api/zirbana/Zirbana.g.cs", "@my_api")))]
#[case::leading_digit("apps/api/3d.Api.csproj", Some(("apps/api/zirbana/Zirbana.g.cs", "@_3d.@Api")))]
#[case::fsharp("apps/api/Api.fsproj", None)]
fn csharp_file_sits_beside_a_csharp_project_in_the_namespace_dotnet_new_writes(#[case] project: &str, #[case] want: Option<(&str, &str)>) {
    assert_eq!(csharp::placed(Path::new(project)), want.map(|(file, namespace)| (PathBuf::from(file), namespace.to_owned())), "project `{project}`");
}

// --- [COMPOSITION] ---------------------------------------------------------------------

#[rustfmt::skip]
#[expect(clippy::disallowed_methods, clippy::inline_trait_bounds, clippy::std_instead_of_core, unreachable_pub, reason = "Lints of this repository alone, which an app does not run")]
#[cfg_attr(
    dylint_lib = "rasm_lints",
    expect(discarded_error, empty_string_default, manual_error_impl, single_reader, stringified_error, reason = "Rasm's lints, which an app's `std` alone does not meet, its fixtures an app's to read")
)]
#[path = "../fixtures/resources/portfolio/backend/mod.rs"]
mod backend;
