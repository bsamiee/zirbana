use core::fmt::Write as _;
use core::{assert_matches, fmt};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::string::FromUtf8Error;

use insta::Settings;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_codegen::typescript::tsconfig::Config;
use zirbana_codegen::{CodegenError, csharp, python, rust, typescript};
use zirbana_document::{App, DocumentError};

use crate::document::decode;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
enum Language {
    TypeScript,
    Python,
    Rust,
    CSharp,
}

// --- [CONSTANTS] -----------------------------------------------------------------------

const IDENTITY: &str = include_str!("../fixtures/definitions/identity/document.json");
const PORTFOLIO: &str = include_str!("../fixtures/definitions/portfolio/document.json");

const VARIABLES: [(&str, &str); 51] = [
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
    Document(#[from] DocumentError),
    #[error("the case holds no app `{app}`")]
    Absent { app: String },
    #[error("`{}` sits in no case folder", document.display())]
    Uncased { document: PathBuf },
    #[error(transparent)]
    Written(#[from] fmt::Error),
    #[error(transparent)]
    Placed(#[from] CodegenError),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("`{}` takes no app file", project.display())]
    Unplaced { project: PathBuf },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FIXTURES]

fn ran(language: Language, app: &App, values: &[(&str, &str)], read: &str) -> Result<String, Failure> {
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
    const RUST: &str = r#"
fn lookup(name: &str) -> Option<String> {
    VALUES.iter().find(|(property, _)| *property == name).map(|(_, value)| (*value).to_owned())
}

fn main() {
    match read() {
        Ok(text) => print!("{text}"),
        Err(unset) => {
            eprint!("{unset}");
            std::process::exit(3);
        }
    }
}
"#;
    const CSHARP: &str = "
catch (global::System.InvalidOperationException error)
{
    global::System.Console.Error.Write(error.Message);
    return 3;
}
return 0;
";
    let folder = TempDir::new()?;
    let mut command = match language {
        Language::TypeScript => {
            let file = folder.path().join("resources.ts");
            fs_err::write(&file, typescript::resources::written(app)?)?;
            let mut node = Command::new("node");
            node.args(["--input-type=module", "--eval", NODE]).arg(file).arg(read);
            node
        }
        Language::Python => {
            let file = folder.path().join("resources.py");
            fs_err::write(&file, python::app_file::written(app)?)?;
            let mut python = Command::new(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.venv/bin/python"));
            python.args(["-I", "-B", "-c", PYTHON]).arg(file).arg(read);
            python
        }
        Language::Rust => {
            let (main, program) = (folder.path().join("main.rs"), folder.path().join("main"));
            fs_err::create_dir_all(folder.path().join(rust::MODULE))?;
            fs_err::write(folder.path().join(rust::MODULE).join("mod.rs"), rust::written(app)?)?;
            fs_err::write(&main, format!("mod backend;\n\nconst VALUES: &[(&str, &str)] = &{values:?};\n{RUST}\nfn read() -> Result<String, backend::Unset> {{\n    Ok({read})\n}}\n"))?;
            passed(Command::new("rustc").args(["--edition", "2024", "-o"]).arg(&program).arg(main))?;
            Command::new(program)
        }
        Language::CSharp => {
            let project = folder.path().join("Check.csproj");
            let (file, namespace) = csharp::placed(&project).ok_or_else(|| Failure::Unplaced { project: project.clone() })?;
            passed(Command::new("dotnet").args(["new", "console", "--name", "Check", "--output"]).arg(folder.path()).env("DOTNET_NOLOGO", "1"))?;
            fs_err::create_dir_all(file.with_file_name(""))?;
            fs_err::write(&file, csharp::written(app, &namespace)?)?;
            fs_err::write(folder.path().join("Program.cs"), format!("try\n{{\n    global::System.Console.Write({read});\n}}{CSHARP}"))?;
            let mut dotnet = Command::new("dotnet");
            dotnet.args(["run", "--project"]).arg(project).env("DOTNET_NOLOGO", "1").env("DOTNET_CLI_TELEMETRY_OPTOUT", "1");
            dotnet
        }
    };
    let inherited = std::env::vars_os().filter(|(name, _)| !name.as_encoded_bytes().starts_with(b"ZIRBANA_"));
    let output = command.env_clear().envs(inherited).envs(values.iter().copied()).output()?;
    let (stdout, stderr) = (String::from_utf8(output.stdout)?, String::from_utf8(output.stderr)?);
    match output.status.code() {
        Some(0) => Ok(stdout),
        Some(3) => Err(Failure::Thrown { message: stderr }),
        _ => Err(Failure::Ended { program: PathBuf::from(command.get_program()), status: output.status, printed: stderr }),
    }
}

fn stated(document: &str, app: &str) -> Result<App, Failure> {
    decode(document)?.apps.into_iter().find(|stated| stated.id.name().as_ref() == app).ok_or_else(|| Failure::Absent { app: app.to_owned() })
}

fn passed(command: &mut Command) -> Result<(), Failure> {
    let output = command.output()?;
    let printed = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    output.status.success().ok_or_else(|| Failure::Ended { program: PathBuf::from(command.get_program()), status: output.status, printed })
}

fn tsc(project: &Path) -> Result<(), Failure> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let config = json!({ "extends": root.join("fixtures/tsconfig.json"), "compilerOptions": { "isolatedDeclarations": true, "declaration": true } });
    fs_err::write(project.join("tsconfig.json"), config.to_string())?;
    fs_err::write(project.join("package.json"), json!({ "type": "module" }).to_string())?;
    passed(Command::new(root.join("../node_modules/.bin/tsc")).arg("-p").arg(project))
}

fn typed(project: &Path, files: &[PathBuf]) -> Result<(), Failure> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    fs_err::write(project.join("pyrightconfig.json"), json!({ "extends": root.join("pyproject.toml") }).to_string())?;
    passed(Command::new(root.join(".venv/bin/pyright")).arg("--project").arg(project))?;
    passed(Command::new(root.join(".venv/bin/ty")).arg("check").arg("--project").arg(&root).arg("--extra-search-path").arg(project).args(files))
}

fn rustc(lib: &Path) -> Result<(), Failure> {
    let mut rustc = Command::new("rustc");
    rustc.args(["--edition", "2024", "--crate-type", "lib", "--crate-name", "check", "--emit", "metadata", "-D", "warnings", "--out-dir"]).arg(lib.with_file_name("")).arg(lib);
    passed(&mut rustc)
}

fn dotnet(folder: &Path, name: &str) -> Result<(), Failure> {
    passed(Command::new("dotnet").args(["new", "classlib", "--name", name, "--output"]).arg(folder).env("DOTNET_NOLOGO", "1"))?;
    passed(Command::new("dotnet").args(["build", "-warnaserror"]).arg(folder).env("DOTNET_NOLOGO", "1").env("DOTNET_CLI_TELEMETRY_OPTOUT", "1"))
}

#[expect(clippy::disallowed_methods, reason = "`insta::glob!` canonicalizes its base folder inside its own expansion")]
fn snapshotted(project: &Path, language: &str, written: impl Fn(&Path, &str, &App) -> Result<(PathBuf, String), Failure>) -> Result<Vec<PathBuf>, Failure> {
    fn cased(project: &Path, language: &str, document: &Path, written: &impl Fn(&Path, &str, &App) -> Result<(PathBuf, String), Failure>) -> Result<Vec<PathBuf>, Failure> {
        let case = document.parent().and_then(Path::file_name).and_then(OsStr::to_str).ok_or_else(|| Failure::Uncased { document: document.to_owned() })?;
        let stated = decode(&fs_err::read_to_string(document)?)?;
        let mut settings = Settings::clone_current();
        settings.remove_snapshot_suffix();
        settings.set_prepend_module_to_snapshot(false);
        stated
            .apps
            .iter()
            .map(|app| {
                let (file, text) = written(&project.join(case).join(app.id.name().as_ref()), case, app)?;
                settings.bind(|| insta::assert_snapshot!(format!("{case}-{}-{language}", app.id.name()), &text));
                fs_err::create_dir_all(file.with_file_name(""))?;
                fs_err::write(&file, text)?;
                Ok(file)
            })
            .collect()
    }
    let mut cases = Vec::new();
    insta::glob!("../fixtures/definitions", "*/document.json", |document| cases.push(cased(project, language, document, &written)));
    Ok(cases.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect())
}

fn placed(files: &[(&str, &str)]) -> Result<PathBuf, CodegenError> {
    let configs = files.iter().map(|(path, text)| Config::read(PathBuf::from(path), text).map(|config| (PathBuf::from(path), config))).collect::<Result<BTreeMap<_, _>, _>>()?;
    typescript::tsconfig::path(Path::new(FOLDER), &configs, &BTreeMap::new())
}

fn packaged(pyproject: &str, held: &[&str]) -> Result<PathBuf, CodegenError> {
    let held = held.iter().map(|package| Path::new(package).join("__init__.py")).collect::<BTreeSet<_>>();
    Ok(python::app_file::packages(Path::new(API), pyproject)?.path(&held))
}

// --- [READING]

#[rstest]
#[case::typescript(
    Language::TypeScript,
    concat!(
        "(() => { const found = resources(); process.env.ZIRBANA_CACHE_PORT = '1'; return [typeof found.cache.port, found.cache.port, resources().cache.port, ",
        "found.sessions.port, typeof found.media.tls, found.media.tls, found.db.tls, found.jobs.store, found.files.forcePathStyle].join(' '); })()",
    ),
    "number 6380 1 65535 boolean true false postgres true"
)]
#[case::python(
    Language::Python,
    concat!(
        "(lambda found: (os.environ.update(ZIRBANA_CACHE_PORT='1'), ' '.join(map(str, (type(found.cache.port).__name__, found.cache.port, ",
        "file.resources().cache.port, found.sessions.port, type(found.media.tls).__name__, found.media.tls, found.db.tls, found.jobs.store))))[1])(file.resources())",
    ),
    "int 6380 1 65535 bool True False postgres"
)]
fn record_types_each_value_as_the_variables_stand_at_each_call(#[case] language: Language, #[case] read: &str, #[case] want: &str) -> Result<(), Failure> {
    assert_eq!(ran(language, &stated(PORTFOLIO, "portfolio")?, &VARIABLES, read)?, want, "a port of 1 and of 65535 as a number, `true` and `false` as a boolean, a store as its word");
    Ok(())
}

#[rstest]
#[case::typescript(Language::TypeScript, "resources()")]
#[case::python(Language::Python, "file.resources()")]
fn resources_fail_once_naming_every_variable_unset_or_malformed(#[case] language: Language, #[case] read: &str) -> Result<(), Failure> {
    let changes = [
        ("ZIRBANA_CACHE_PORT", Some("+6380")),
        ("ZIRBANA_DB_PORT", Some("05432")),
        ("ZIRBANA_EVENTS_TLS", Some("True")),
        ("ZIRBANA_JOBS_STORE", Some("valkey")),
        ("ZIRBANA_MEDIA_SECRET_ACCESS_KEY", None),
        ("ZIRBANA_MEDIA_TLS", Some("yes")),
        ("ZIRBANA_SESSIONS_PORT", Some("65536")),
        ("ZIRBANA_LOG_LEVEL", None),
    ];
    let set = |name: &'static str, held: &'static str| changes.iter().find(|(changed, _)| *changed == name).map_or(Some(held), |(_, value)| *value).map(|value| (name, value));
    let variables = VARIABLES.iter().filter_map(|&(name, held)| set(name, held)).collect::<Vec<_>>();
    let want = concat!(
        r#"app portfolio cannot read its resources: ZIRBANA_CACHE_PORT holds "+6380", not a port from 1 to 65535, "#,
        r#"ZIRBANA_DB_PORT holds "05432", not a port from 1 to 65535, ZIRBANA_EVENTS_TLS holds "True", not true or false, "#,
        r#"ZIRBANA_JOBS_STORE holds "valkey", not "postgres", ZIRBANA_MEDIA_SECRET_ACCESS_KEY is not set, ZIRBANA_MEDIA_TLS holds "yes", not true or false, "#,
        r#"ZIRBANA_SESSIONS_PORT holds "65536", not a port from 1 to 65535, ZIRBANA_LOG_LEVEL is not set: "#,
        "start it with `zirbana exec portfolio -- <command>`",
    );
    let refused = ran(language, &stated(PORTFOLIO, "portfolio")?, &variables, read);
    assert_matches!(refused, Err(Failure::Thrown { message }) if message == want, "each fault of each record and setting, in declaration order, in one refusal");
    Ok(())
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    concat!(
        "(() => { const found = resources(); return [[found.db.password, found.db.url, found.db.poolUrl, found.db.readUrl, found.files.secretAccessKey, ",
        "found.stripeKey].join(' '), JSON.stringify(found), inspect(found, { depth: null })].join('\\n'); })()",
    )
)]
#[case::python(
    Language::Python,
    concat!(
        "(lambda found: '\\n'.join((' '.join((found.db.password, found.db.url, found.db.pool_url, found.db.read_url, found.files.secret_access_key, ",
        "found.stripe_key)), repr(found), str(found))))(file.resources())",
    )
)]
fn printed_record_hides_each_secret_that_app_code_reads_as_plain_text(#[case] language: Language, #[case] read: &str) -> Result<(), Failure> {
    let found = ran(language, &stated(PORTFOLIO, "portfolio")?, &VARIABLES, read)?;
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
    "JSON.stringify([fixtures.jobs, fixtures.uploads, fixtures.db])",
    json!([
        "queue",
        { "receive": { "queue": { "queue": { "name": "uploads" } } } },
        { "postgres": { "extensions": ["vector"], "structure": { "folder": "apps/portfolio/sql", "allow": ["<hazard>"] } } },
    ])
)]
#[case::python(
    Language::Python,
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
fn fixtures_hold_each_request_in_its_document_form(#[case] language: Language, #[case] read: &str, #[case] want: Value) -> Result<(), Failure> {
    let found = ran(language, &stated(PORTFOLIO, "portfolio")?, &[], read)?;
    let found = serde_path_to_error::deserialize::<_, Value>(&mut serde_json::Deserializer::from_str(&found))?;
    assert_eq!(found, want, "a word and a record request as `document.json` states them, a `structure` folder from the definition root, and the record class where the file names one");
    Ok(())
}

// --- [RECORDS]

#[test]
fn typescript_app_code_reads_each_field_typed_and_tsc_refuses_a_misspelt_field_and_a_write() -> Result<(), Failure> {
    const SERVER: &str = r#"import { fixtures, resources, type RelationalDatabase } from "./resources.ts";

const { db, events, files, jobs } = resources();
const port: number = db.port;
const pooled: string = db.poolUrl;
const replica: string = db.readUrl;
const encrypted: boolean = db.tls;
const store: "postgres" = jobs.store;
const streamed: "postgres" = events.store;
const reader: string = events.app;
const { endpoint, region, forcePathStyle, requestChecksumCalculation } = files;
const addressed: { readonly forcePathStyle: true; readonly requestChecksumCalculation: "WHEN_REQUIRED" } = { forcePathStyle, requestChecksumCalculation };
const reached = (database: RelationalDatabase): string => `${database.host}:${database.port}`;
const extension: "vector" = fixtures.db.postgres.extensions[0];
// @ts-expect-error
db.poolURL;
// @ts-expect-error
db.port = 1;

export const read: readonly unknown[] = [port, pooled, replica, encrypted, store, streamed, reader, endpoint, region, addressed, reached(db), extension];
"#;
    let project = TempDir::new()?;
    fs_err::write(project.path().join("resources.ts"), typescript::resources::written(&stated(PORTFOLIO, "portfolio")?)?)?;
    fs_err::write(project.path().join("server.ts"), SERVER)?;
    tsc(project.path())
}

#[test]
fn python_app_code_reads_each_field_typed_and_pyright_and_ty_refuse_a_misspelt_field_and_a_write() -> Result<(), Failure> {
    const SERVER: &str = r#"import typing

from resources import RelationalDatabase, fixtures, resources

r = resources()
port: int = r.db.port
pooled: str = r.db.pool_url
replica: str = r.db.read_url
encrypted: bool = r.db.tls
store: typing.Literal["postgres"] = r.jobs.store
streamed: typing.Literal["postgres"] = r.events.store
reader: str = r.events.app
prefix: str = r.cache.prefix
secret: str = r.files.secret_access_key
record: type[RelationalDatabase] = fixtures.db.record
request: str = fixtures.db.request
r.db.poolurl  # pyright: ignore[reportAttributeAccessIssue, reportUnknownMemberType]  # ty: ignore[missing-attribute]
r.db.port = 1  # pyright: ignore[reportAttributeAccessIssue]  # ty: ignore[invalid-assignment]
"#;
    let project = TempDir::new()?;
    let (file, server) = (project.path().join("resources.py"), project.path().join("server.py"));
    fs_err::write(&file, python::app_file::written(&stated(PORTFOLIO, "portfolio")?)?)?;
    fs_err::write(&server, SERVER)?;
    typed(project.path(), &[file, server])
}

#[test]
fn typescript_identity_and_its_client_form_are_two_interfaces_tsc_passes() -> Result<(), Failure> {
    const CHECK: &str = "import type { Identity, Resources as Api } from './api.ts';
import type { IdentityConfidentialClient, Resources as Web } from './web.ts';

export const auth = (found: Api): Identity => found.auth;
export const login = (found: Web): IdentityConfidentialClient => found.auth;
export const callback = (client: IdentityConfidentialClient): string => client.callback;
";
    let project = TempDir::new()?;
    fs_err::write(project.path().join("api.ts"), typescript::resources::written(&stated(IDENTITY, "api")?)?)?;
    fs_err::write(project.path().join("web.ts"), typescript::resources::written(&stated(IDENTITY, "web")?)?)?;
    fs_err::write(project.path().join("check.ts"), CHECK)?;
    tsc(project.path())
}

#[test]
fn python_identity_and_its_client_form_are_two_record_classes() -> Result<(), Failure> {
    const IDENTITY_VARIABLES: [(&str, &str); 9] = [
        ("ZIRBANA_AUTH_AUDIENCE", "301"),
        ("ZIRBANA_AUTH_CALLBACK", "https://web.example.com/auth/callback"),
        ("ZIRBANA_AUTH_CLIENT_ID", "web-client"),
        ("ZIRBANA_AUTH_CLIENT_SECRET", "hush-client"),
        ("ZIRBANA_AUTH_DISCOVERY_URL", "https://auth.example.com/.well-known/openid-configuration"),
        ("ZIRBANA_AUTH_ISSUER", "https://auth.example.com"),
        ("ZIRBANA_AUTH_JWKS_URL", "https://auth.example.com/oauth/v2/keys"),
        ("ZIRBANA_AUTH_SCOPES", "openid profile"),
        ("ZIRBANA_AUTH_TLS", "true"),
    ];
    let read = "(lambda found: ' '.join((type(found.auth).__name__, getattr(found.auth, 'callback', '-'))))(file.resources())";
    let found = (ran(Language::Python, &stated(IDENTITY, "api")?, &IDENTITY_VARIABLES, read)?, ran(Language::Python, &stated(IDENTITY, "web")?, &IDENTITY_VARIABLES, read)?);
    assert_eq!(found, ("Identity -".to_owned(), "IdentityConfidentialClient https://web.example.com/auth/callback".to_owned()), "the record class of each form, each built");
    Ok(())
}

#[test]
fn rust_identity_and_its_client_form_are_two_structs_rustc_passes() -> Result<(), Failure> {
    const CHECK: &str = "pub mod api;
pub mod web;

pub fn auth(found: api::Resources) -> api::Identity { found.auth }
pub fn login(found: web::Resources) -> web::IdentityConfidentialClient { found.auth }
pub fn callback(client: &web::IdentityConfidentialClient) -> &str { &client.callback }
";
    let root = TempDir::new()?;
    for app in ["api", "web"] {
        fs_err::create_dir_all(root.path().join(app))?;
        fs_err::write(root.path().join(app).join("mod.rs"), rust::written(&stated(IDENTITY, app)?)?)?;
    }
    fs_err::write(root.path().join("lib.rs"), CHECK)?;
    rustc(&root.path().join("lib.rs"))
}

#[test]
fn csharp_identity_and_its_client_form_are_two_records_dotnet_builds() -> Result<(), Failure> {
    const CHECK: &str = "namespace Web;

public static class Check
{
    public static Api.Resources.IdentityValues Auth(Api.Resources found) => found.Auth;
    public static Resources.IdentityConfidentialClientValues Login(Resources found) => found.Auth;
    public static string Callback(Resources.IdentityConfidentialClientValues client) => client.Callback;
}
";
    let folder = TempDir::new()?;
    let project = folder.path().join("Web.csproj");
    let (file, namespace) = csharp::placed(&project).ok_or(Failure::Unplaced { project })?;
    fs_err::create_dir_all(file.with_file_name(""))?;
    fs_err::write(&file, csharp::written(&stated(IDENTITY, "web")?, &namespace)?)?;
    fs_err::write(file.with_file_name("Api.g.cs"), csharp::written(&stated(IDENTITY, "api")?, &csharp::namespace("Api"))?)?;
    fs_err::write(folder.path().join("Check.cs"), CHECK)?;
    dotnet(folder.path(), "Web")
}

#[test]
fn rust_records_read_from_a_lookup_type_each_value_and_hide_each_secret_from_debug() -> Result<(), Failure> {
    const READ: &str = concat!(
        "{ let (db, jobs, files) = (backend::RelationalDatabase::read(&lookup)?, backend::Queue::read(&lookup)?, backend::ObjectStorage::read(&lookup)?); ",
        "let (port, tls): (std::num::NonZero<u16>, bool) = (db.port, db.tls); ",
        r#"let plain = format!("{} {port} {tls} {} {} {} {}", db.host, db.password, db.pool_url, jobs.store, files.force_path_style); "#,
        "let resources = backend::Resources { cache: backend::Cache::read(&lookup)?, db, events: backend::Stream::read(&lookup)?, files, jobs, ",
        "media: backend::ObjectStorage::read(&lookup)?, sessions: backend::KeyValue::read(&lookup)?, uploads: backend::Queue::read(&lookup)?, ",
        r#"api_url: "https://api.example.com".to_owned(), log_level: "warn".to_owned(), stripe_key: "sk_test_hush".to_owned() }; "#,
        r#"format!("{plain}\n{resources:?}") }"#,
    );
    let found = ran(Language::Rust, &stated(PORTFOLIO, "portfolio")?, &PROPERTIES, READ)?;
    let (plain, printed) = found.split_once('\n').map_or((found.as_str(), None), |(plain, printed)| (plain, Some(printed)));
    assert_eq!(
        plain, "127.0.0.1 5432 true hush-password postgresql://portfolio_db:hush-password@127.0.0.1:6432/portfolio_db postgres true",
        "each value by its property's name, a port as `NonZero<u16>`, `TLS` as a `bool`, a store as its word, each secret as the plain text it is"
    );
    let counted = printed.map(|text| (text.matches("hush").count(), text.matches("portfolio-files").count(), text.contains("warn")));
    assert_eq!(counted, Some((0, 2, true)), "`Debug` holds no secret: {printed:?}");
    Ok(())
}

#[test]
#[expect(clippy::literal_string_with_formatting_args, reason = "The literal is Rust source the compiled program reads, whose own `format!` takes its arguments")]
fn rust_record_read_names_every_property_unset_or_malformed_once() -> Result<(), Failure> {
    let read = r#"match backend::Cache::read(&lookup) { Ok(_) => String::new(), Err(unset) => format!("{unset}\n{unset:?}") }"#;
    let found = ran(Language::Rust, &stated(PORTFOLIO, "portfolio")?, &[("PORT", "0"), ("USER", "u"), ("PASSWORD", "p"), ("PREFIX", "c:"), ("URL", "redis://u:p@127.0.0.1:6380"), ("TLS", "1")], read)?;
    let want = concat!(
        r#"app portfolio cannot read its resources: HOST is not set, PORT holds "0", not a port from 1 to 65535, TLS holds "1", not true or false: "#,
        "start it with `zirbana exec portfolio -- <command>`",
    );
    assert_eq!(found, format!("{want}\n{want}"), "`Display` and the `Debug` a `main` prints");
    Ok(())
}

#[test]
fn rust_fixture_pairs_its_request_with_the_reading_of_its_record() -> Result<(), Failure> {
    let read = r#"{ let (request, built): backend::Fixture<backend::Queue> = backend::fixtures::UPLOADS; format!("{request}\n{}", built(&lookup)?.name) }"#;
    let found = ran(Language::Rust, &stated(PORTFOLIO, "portfolio")?, &PROPERTIES, read)?;
    assert_eq!(found, "{\"receive\":{\"queue\":{\"queue\":{\"name\":\"uploads\"}}}}\nportfolio_jobs", "the request as `document.json` states it, and the queue record read from a fixture's answer");
    Ok(())
}

#[rstest]
#[case::with_a_password("postgresql://portfolio_db:hush%3Adb@127.0.0.1:5432/portfolio_db", "Host=127.0.0.1;Port=5432;Username=portfolio_db;Password=hush:db;Database=portfolio_db;SSL Mode=Disable")]
#[case::without_a_password("postgresql://portfolio_db@127.0.0.1:5432/portfolio_db", "Host=127.0.0.1;Port=5432;Username=portfolio_db;Database=portfolio_db;SSL Mode=Disable")]
fn csharp_connection_string_holds_each_keyword_its_url_states(#[case] url: &str, #[case] want: &str) -> Result<(), Failure> {
    let variables = VARIABLES.iter().map(|&(name, value)| (name, if name == "ZIRBANA_DB_URL" { url } else { value })).collect::<Vec<_>>();
    assert_eq!(ran(Language::CSharp, &stated(PORTFOLIO, "portfolio")?, &variables, "Resources.Load().Db.ConnectionString")?, want, "{url}: a password only where the URL holds one, unescaped");
    Ok(())
}

// --- [COMPILERS]

#[test]
fn typescript_app_file_of_every_definition_passes_tsc() -> Result<(), Failure> {
    let project = TempDir::new()?;
    snapshotted(project.path(), "typescript", |folder, _, app| Ok((typescript::tsconfig::path(folder, &BTreeMap::new(), &BTreeMap::new())?, typescript::resources::written(app)?)))?;
    tsc(project.path())
}

#[test]
fn python_app_file_of_every_definition_passes_pyright_and_ty() -> Result<(), Failure> {
    let project = TempDir::new()?;
    let files = snapshotted(project.path(), "python", |folder, _, app| {
        let packages = python::app_file::packages(folder, &format!("[project]\nname = \"{}\"", app.id.name()))?;
        Ok((packages.path(&BTreeSet::new()), python::app_file::written(app)?))
    })?;
    typed(project.path(), &files)
}

#[test]
fn rust_app_file_of_every_definition_passes_rustc() -> Result<(), Failure> {
    let project = TempDir::new()?;
    let files = snapshotted(project.path(), "rust", |folder, _, app| Ok((folder.join(rust::MODULE).join("mod.rs"), rust::written(app)?)))?;
    let lib = project.path().join("lib.rs");
    fs_err::write(&lib, files.iter().enumerate().try_fold(String::new(), |mut modules, (index, file)| writeln!(modules, "#[path = \"{}\"]\npub mod app{index};", file.display()).map(|()| modules))?)?;
    rustc(&lib)
}

#[test]
fn csharp_app_file_of_every_definition_passes_dotnet_build() -> Result<(), Failure> {
    let folder = TempDir::new()?;
    snapshotted(folder.path(), "csharp", |within, case, app| {
        let project = within.join(format!("{case}.{}.csproj", app.id.name()));
        let (file, namespace) = csharp::placed(&project).ok_or(Failure::Unplaced { project })?;
        Ok((file, csharp::written(app, &namespace)?))
    })?;
    dotnet(folder.path(), "Apps")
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
fn typescript_file_sits_in_the_deepest_root_of_the_projects_holding_it(#[case] files: &[(&str, &str)], #[case] root: &str) -> Result<(), CodegenError> {
    assert_eq!(placed(files)?, Path::new(root).join("zirbana/resources.ts"), "each root as `tsc --showConfig` of TypeScript 7.1 gives it");
    Ok(())
}

#[rstest]
#[case::no_json_with_comments(
    &[(PROJECT, r#"{ "compilerOptions": { "rootDir": "src" "strict": true } }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Text { config, source: _ } if config == Path::new(PROJECT))
)]
#[case::root_of_a_number(
    &[(PROJECT, r#"{ "compilerOptions": { "rootDir": 3 } }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Options { config, source: _ } if config == Path::new(PROJECT))
)]
#[case::extends_naming_no_config_read(
    &[(PROJECT, r#"{ "extends": "./absent" }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Unresolved { config, extends } if config == Path::new(PROJECT) && extends == "./absent")
)]
#[case::configs_extending_each_other(
    &[(PROJECT, r#"{ "extends": "./a.json" }"#), ("/repo/apps/portfolio/a.json", r#"{ "extends": "./tsconfig.json" }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Circular { config } if config == Path::new(PROJECT))
)]
#[case::root_above_the_tree(
    &[(PROJECT, r#"{ "compilerOptions": { "rootDir": "../../../../out" } }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Above { config, path: _, source: _ } if config == Path::new(PROJECT))
)]
#[case::root_a_base_states_from_its_own_folder(
    &[(PROJECT, r#"{ "extends": "../../tsconfig.base.json" }"#), ("/repo/tsconfig.base.json", r#"{ "compilerOptions": { "rootDir": "src" } }"#)],
    |error: &CodegenError| matches!(error, CodegenError::Roots { config, root, place } if config == Path::new(PROJECT) && root == Path::new("/repo/src") && place == Path::new(FOLDER))
)]
fn typescript_config_tsc_refuses_is_refused_naming_it(#[case] files: &[(&str, &str)], #[case] refused: fn(&CodegenError) -> bool) {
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
fn python_file_sits_inside_the_package_its_build_backend_builds(#[case] pyproject: &str, #[case] held: &[&str], #[case] package: &str) -> Result<(), CodegenError> {
    assert_eq!(packaged(pyproject, held)?, Path::new(package).join("zirbana/__init__.py"), "DESIGN's package of the backend, with these `__init__.py` held");
    Ok(())
}

#[rstest]
#[case::no_project_table("[tool.uv]\npackage = false")]
#[case::modules_listed("[project]\nname = \"api\"\n\n[tool.uv.build-backend]\nmodule-name = [\"api\", \"worker\"]")]
fn python_project_naming_no_one_package_is_refused_at_its_path(#[case] pyproject: &str) {
    assert_matches!(packaged(pyproject, &[]), Err(CodegenError::Pyproject { config, source: _ }) if config == Path::new(API).join("pyproject.toml"));
}

#[rstest]
#[case::hyphen("apps/api/my-api.csproj", Some(("apps/api/zirbana/Zirbana.g.cs", "@my_api")))]
#[case::leading_digit("apps/api/3d.Api.csproj", Some(("apps/api/zirbana/Zirbana.g.cs", "@_3d.@Api")))]
#[case::fsharp("apps/api/Api.fsproj", None)]
fn csharp_file_sits_beside_a_csharp_project_in_the_namespace_dotnet_new_writes(#[case] project: &str, #[case] want: Option<(&str, &str)>) {
    assert_eq!(csharp::placed(Path::new(project)), want.map(|(file, namespace)| (PathBuf::from(file), namespace.to_owned())), "project `{project}`");
}
