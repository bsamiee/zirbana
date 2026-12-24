mod placement;

use core::net::{Ipv6Addr, SocketAddr};
use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};
use std::string::FromUtf8Error;

use itertools::Itertools;
use nonempty_collections::NEVec;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::App;
use zirbana::errors::{InvalidValue, Refusal};
use zirbana::hosting::ServiceKind;
use zirbana::names::Name;
use zirbana::project::{DocumentError, Project, Version};
use zirbana::reference::ProcessReference;
use zirbana::resource::connection::properties;
use zirbana::resource::identity::ClientType;
use zirbana_configuration::{Library, ProjectError, Target};
use zirbana_placement::PlanError;
use zirbana_placement::connection::{Access, Bindings};
use zirbana_placement::resources::{Os, resolved};
use zirbana_resources::Resource;

use crate::Language::{CSharp, Python, Rust, TypeScript};

#[derive(Debug, Clone, Copy)]
enum Language {
    TypeScript,
    Python,
    Rust,
    CSharp,
}

impl Language {
    const fn of<T: Copy>(self, [typescript, python, rust, csharp]: [T; 4]) -> T {
        match self {
            TypeScript => typescript,
            Python => python,
            Rust => rust,
            CSharp => csharp,
        }
    }
}

// --- [VALUES] --------------------------------------------------------------------------

const IDENTITY: &str = include_str!("../../../fixtures/definitions/identity/document.json");
const PORTFOLIO: &str = include_str!("../../../fixtures/definitions/portfolio/document.json");
const QUEUE_HOMES: &str = include_str!("../../../fixtures/definitions/queue-homes/document.json");
const STOREFRONT: &str = r#"{
    "schema": "<version>", "backend": "studio",
    "apps": [
        { "id": "app:catalog", "source": { "node": { "folder": "./apps/catalog" } }, "processes": { "http": { "port": 8188 }, "health": { "port": 8299 } } },
        { "id": "app:storefront", "source": { "node": { "folder": "./apps/storefront" } }, "resources": {
            "catalog": { "app": "app:catalog", "process": "http" },
            "status": { "app": "app:catalog", "process": "health" }
        } }
    ]
}"#;
const CSHARP_IDENTITY: &str = "namespace Web;

public static class Check
{
    public static Api.Connections.IdentityConnection Auth(Api.ResourceValues found) => found.Auth;
    public static Connections.IdentityConfidentialClientConnection Login(ResourceValues found) => found.Auth;
    public static string Callback(Connections.IdentityConfidentialClientConnection client) => client.Callback;
}
";
const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");

const VARIABLES: [(&str, &str); 58] = [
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
    ("ZIRBANA_EVENTS_POOL_URL", "postgresql://portfolio_events:hush-events@127.0.0.1:6432/portfolio_db"),
    ("ZIRBANA_EVENTS_STORE", "postgres"),
    ("ZIRBANA_EVENTS_TLS", "false"),
    ("ZIRBANA_EVENTS_URL", "postgresql://portfolio_events:hush-events@127.0.0.1:5432/portfolio_db"),
    ("ZIRBANA_FILES_ACCESS_KEY_ID", "fk"),
    ("ZIRBANA_FILES_BUCKET", "portfolio-files"),
    ("ZIRBANA_FILES_ENDPOINT", "http://127.0.0.1:8333"),
    ("ZIRBANA_FILES_FORCE_PATH_STYLE", "true"),
    ("ZIRBANA_FILES_REGION", "us-east-1"),
    ("ZIRBANA_FILES_REQUEST_CHECKSUM_CALCULATION", "WHEN_REQUIRED"),
    ("ZIRBANA_FILES_SECRET_ACCESS_KEY", "hush-files"),
    ("ZIRBANA_FILES_TLS", "false"),
    ("ZIRBANA_JOBS_NAME", "portfolio_jobs"),
    ("ZIRBANA_JOBS_POOL_URL", "postgresql://portfolio_jobs:hush-jobs@127.0.0.1:6432/portfolio_db"),
    ("ZIRBANA_JOBS_STORE", "postgres"),
    ("ZIRBANA_JOBS_TLS", "false"),
    ("ZIRBANA_JOBS_URL", "postgresql://portfolio_jobs:hush-jobs@127.0.0.1:5432/portfolio_db"),
    ("ZIRBANA_LOG_LEVEL", "warn"),
    ("ZIRBANA_MEDIA_ACCESS_KEY_ID", "mk"),
    ("ZIRBANA_MEDIA_BUCKET", "portfolio-media"),
    ("ZIRBANA_MEDIA_ENDPOINT", "https://127.0.0.1:8334"),
    ("ZIRBANA_MEDIA_FORCE_PATH_STYLE", "false"),
    ("ZIRBANA_MEDIA_REGION", "us-east-1"),
    ("ZIRBANA_MEDIA_REQUEST_CHECKSUM_CALCULATION", "WHEN_SUPPORTED"),
    ("ZIRBANA_MEDIA_SECRET_ACCESS_KEY", "hush-media"),
    ("ZIRBANA_MEDIA_TLS", "true"),
    ("ZIRBANA_SESSIONS_HOST", "127.0.0.1"),
    ("ZIRBANA_SESSIONS_PASSWORD", "hush-sessions"),
    ("ZIRBANA_SESSIONS_PORT", "65535"),
    ("ZIRBANA_SESSIONS_PREFIX", "portfolio.sessions:"),
    ("ZIRBANA_SESSIONS_TLS", "false"),
    ("ZIRBANA_SESSIONS_URL", "redis://portfolio.sessions:hush-sessions@127.0.0.1:65535"),
    ("ZIRBANA_SESSIONS_USER", "portfolio.sessions"),
    ("ZIRBANA_STRIPE_KEY", "hush stripe setting"),
    ("ZIRBANA_UPLOADS_NAME", "uploads"),
    ("ZIRBANA_UPLOADS_POOL_URL", "postgresql://portfolio_uploads:hush-uploads@127.0.0.1:6432/portfolio_db"),
    ("ZIRBANA_UPLOADS_STORE", "postgres"),
    ("ZIRBANA_UPLOADS_TLS", "false"),
    ("ZIRBANA_UPLOADS_URL", "postgresql://portfolio_uploads:hush-uploads@127.0.0.1:5432/portfolio_db"),
];

// --- [TYPES] ---------------------------------------------------------------------------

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
    #[error(transparent)]
    Name(#[from] InvalidValue),
    #[error("resource planning refused the fixture: {0:?}")]
    Resources(NEVec<Refusal>),
    #[error("application connections failed: {0:?}")]
    Connections(NEVec<PlanError>),
    #[error("the case holds no app `{app}`")]
    Absent { app: String },
    #[error(transparent)]
    Placed(#[from] ProjectError),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error("`{}` takes no app file", project.display())]
    Unplaced { project: PathBuf },
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn write_generated(path: impl AsRef<Path>, app: &App, target: &Target) -> Result<(), Failure> {
    fs_err::write(path, target.render(app))?;
    Ok(())
}

fn ran<'value>(language: Language, app: &App, values: impl IntoIterator<Item = (&'value str, &'value str)>, read: &str) -> Result<String, Failure> {
    const NODE: &str = r#"
const [file, read] = process.argv.slice(1);
const [bindings, { inspect }] = await Promise.all([import(file), import("node:util")]);
try {
    process.stdout.write(String(new Function("bindings", "inspect", `const { resources, fixtures } = bindings; return ${read}`)(bindings, inspect)));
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
    let folder = TempDir::new()?;
    let (_compiled, mut command) = match language {
        TypeScript => {
            let file = folder.path().join("resources.ts");
            write_generated(&file, app, &Target::TypeScript)?;
            let mut node = Command::new("node");
            node.args(["--input-type=module", "--eval", NODE]).arg(file).arg(read);
            (None, node)
        }
        Python => {
            let file = folder.path().join("resources.py");
            write_generated(&file, app, &Target::Python)?;
            let mut python = Command::new("python3");
            python.args(["-I", "-B", "-c", PYTHON]).arg(file).arg(read);
            (None, python)
        }
        Rust | CSharp => {
            let (held, mut program) = compiled(language)?;
            program.arg(reads(language).position(|text| text == read).unwrap_or(usize::MAX).to_string());
            (Some(held), program)
        }
    };
    let inherited = std::env::vars_os().filter(|(name, _)| !name.as_encoded_bytes().starts_with(b"ZIRBANA_"));
    let output = command.env_clear().envs(inherited).envs(values).output()?;
    let (stdout, stderr) = (String::from_utf8(output.stdout)?, String::from_utf8(output.stderr)?);
    match output.status.code() {
        Some(0) => Ok(stdout),
        Some(3) => Err(Failure::Thrown { message: stderr }),
        _ => Err(Failure::Ended { program: PathBuf::from(command.get_program()), status: output.status, printed: stderr }),
    }
}

fn definition(text: &str) -> Result<Project, Failure> { Ok(Project::from_json(text.replace("<version>", Version::VERSION).as_bytes())?) }

fn named<'project>(project: &'project Project, app: &str) -> Result<&'project App, Failure> { project.document().app(&Name::try_new(app)?).ok_or_else(|| Failure::Absent { app: app.to_owned() }) }

fn stated(document: &str, app: &str) -> Result<App, Failure> { named(&definition(document)?, app).cloned() }

fn passed(command: &mut Command) -> Result<(), Failure> {
    let output = command.output()?;
    let printed = format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    output.status.success().ok_or_else(|| Failure::Ended { program: PathBuf::from(command.get_program()), status: output.status, printed })
}

fn variables<'value>(changes: &[(&str, Option<&'value str>)]) -> impl Iterator<Item = (&'static str, &'value str)> {
    VARIABLES.into_iter().filter_map(move |(name, value)| changes.iter().find(|(key, _)| *key == name).map_or(Some(value), |(_, replacement)| *replacement).map(|replacement| (name, replacement)))
}

fn tsc(project: &Path) -> Result<(), Failure> {
    let root = Path::new(ROOT);
    let config = json!({
        "extends": root.join("tests/fixtures/tsconfig.json"),
        "compilerOptions": { "isolatedDeclarations": true, "declaration": true, "tsBuildInfoFile": project.join("resources.tsbuildinfo") }
    });
    fs_err::write(project.join("tsconfig.json"), config.to_string())?;
    fs_err::write(project.join("package.json"), json!({ "type": "module" }).to_string())?;
    passed(Command::new(root.join("node_modules/.bin/tsc")).arg("-p").arg(project))
}

fn typed(project: &Path, files: &[impl AsRef<OsStr>]) -> Result<(), Failure> { passed(Command::new("ty").args(["check", "--project", ROOT, "--extra-search-path"]).arg(project).args(files)) }

fn rustc(lib: &Path) -> Result<(), Failure> {
    let mut rustc = Command::new("rustc");
    rustc.args(["--edition", "2024", "--crate-type", "lib", "--crate-name", "check", "--emit", "metadata", "-D", "warnings", "--out-dir"]).arg(lib.with_file_name("")).arg(lib);
    passed(&mut rustc)
}

const DOTNET_FRAMEWORK: &str = "net11.0";

fn write_csproj(project: &Path, output: &str, configuration: &str) -> Result<(), Failure> {
    fs_err::write(
        project,
        format!(
            r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>{DOTNET_FRAMEWORK}</TargetFramework><OutputType>{output}</OutputType>
        <Nullable>enable</Nullable><NuGetAudit>false</NuGetAudit></PropertyGroup>{configuration}</Project>"#,
        ),
    )?;
    Ok(())
}

fn dotnet(project: &Path) -> Result<PathBuf, Failure> {
    let folder = project.with_file_name("");
    let assembly = project.file_stem().ok_or_else(|| Failure::Unplaced { project: project.to_owned() })?;
    let binary = folder.join("bin/Debug").join(DOTNET_FRAMEWORK).join(assembly).with_added_extension("dll");
    passed(
        Command::new("dotnet")
            .args(["build", "--disable-build-servers", "--nologo", "-warnaserror"])
            .arg(project)
            .env("DOTNET_CLI_HOME", &folder)
            .env("DOTNET_NOLOGO", "1")
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .env("NUGET_PACKAGES", folder.join(".nuget/packages"))
            .env("NUGET_HTTP_CACHE_PATH", folder.join(".nuget/http")),
    )?;
    Ok(binary)
}

fn compiled(language: Language) -> Result<(fs_err::File, Command), Failure> {
    const RUST: &str = r#"mod resources;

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
catch (System.InvalidOperationException error)
{
    System.Console.Error.Write(error.Message);
    return 3;
}
return 0;
";
    let arms = reads(language).enumerate().filter(|(_, read)| !read.is_empty()).format_with("", |(index, read), out| out(&format_args!("\"{index}\" => {read},\n"))).to_string();
    let portfolio = stated(PORTFOLIO, "portfolio")?;
    let namespaced = |document: &str, app: &str, name: &str| Ok::<_, Failure>(Target::CSharp { namespace: name.to_owned(), library: Library::Embedded }.render(&stated(document, app)?));
    let files = match language {
        Rust => {
            let main = format!("{RUST}\nfn read() -> Result<String, resources::Unset> {{\n    Ok(match std::env::args().nth(1).unwrap_or_default().as_str() {{\n{arms}_ => String::new() }})\n}}\n");
            vec![("main.rs", main), ("resources/mod.rs", Target::Rust { library: Library::Embedded }.render(&portfolio))]
        }
        _ => vec![
            ("Program.cs", format!("try\n{{\n    System.Console.Write(args[0] switch {{\n{arms}_ => \"\" }});\n}}{CSHARP}")),
            ("Resources.g.cs", Target::CSharp { namespace: String::new(), library: Library::Embedded }.render(&portfolio)),
            ("Storefront.g.cs", namespaced(STOREFRONT, "storefront", "Storefront")?),
            ("Api.g.cs", namespaced(IDENTITY, "api", "Api")?),
            ("Web.g.cs", namespaced(IDENTITY, "web", "Web")?),
            ("Check.cs", CSHARP_IDENTITY.to_owned()),
        ],
    };
    reader(&format!("{language:?}"), language, &files)
}

fn reader(name: &str, language: Language, files: &[(impl AsRef<str> + serde::Serialize, String)]) -> Result<(fs_err::File, Command), Failure> {
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("readers.{name}"));
    fs_err::create_dir_all(folder.join("resources"))?;
    let held = fs_err::File::create(folder.join("lock"))?;
    held.lock()?;
    let (compiler, program) = match language {
        Rust => ("rustc", Command::new(folder.join("main"))),
        _ => {
            let mut program = Command::new("dotnet");
            program.arg(folder.join("bin/Debug").join(DOTNET_FRAMEWORK).join("Reader.dll"));
            ("dotnet", program)
        }
    };
    let (stamp, inputs) = (folder.join("inputs.json"), json!([String::from_utf8(Command::new(compiler).arg("--version").output()?.stdout)?, files]).to_string());
    if !fs_err::read_to_string(&stamp).is_ok_and(|compiled| compiled == inputs) {
        fs_err::write(&stamp, "")?;
        files.iter().try_for_each(|(path, text)| fs_err::write(folder.join(path.as_ref()), text))?;
        match language {
            Rust => passed(Command::new(compiler).args(["--edition", "2024", "-o", "main", "main.rs"]).current_dir(&folder))?,
            _ => {
                let project = folder.join("Reader.csproj");
                write_csproj(&project, "Exe", "")?;
                dotnet(&project).map(drop)?;
            }
        }
        fs_err::write(&stamp, inputs)?;
    }
    Ok((held, program))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [READING]

fn reads(compiled: Language) -> impl Iterator<Item = &'static str> {
    let own = if matches!(compiled, Rust) { RECORD } else { SETTINGS };
    [REFRESHED, FAULTY, PRINTED, REQUESTS, CONNECTIONS, BUCKET].into_iter().map(move |reads| compiled.of(reads)).chain([own])
}

const REFRESHED: [&str; 4] = [
    r#"(() => {
    const found = resources();
    Object.assign(process.env, { ZIRBANA_CACHE_PORT: "1", ZIRBANA_MEDIA_TLS: "false", ZIRBANA_JOBS_STORE: "standby" });
    const refreshed = resources();
    return JSON.stringify([found.cache.port, refreshed.cache.port, found.sessions.port, found.media.tls, refreshed.media.tls,
        found.db.tls, found.jobs.store, refreshed.jobs.store, found.jobs.name, found.uploads.name, found.uploads.role, found.logLevel]);
})()"#,
    r#"(lambda found: (
    os.environ.update(ZIRBANA_CACHE_PORT="1", ZIRBANA_MEDIA_TLS="false", ZIRBANA_JOBS_STORE="standby"),
    (lambda refreshed: json.dumps([found.cache.port, refreshed.cache.port, found.sessions.port, found.media.tls, refreshed.media.tls,
        found.db.tls, found.jobs.store, refreshed.jobs.store, found.jobs.name, found.uploads.name, found.uploads.role, found.log_level]))(file.resources())
)[1])(file.resources())"#,
    stringify!({
        let found = resources::RESOURCES.read()?;
        let refreshed = resources::RESOURCES.read_from(|name| match name {
            "ZIRBANA_CACHE_PORT" => Some("1".to_owned()),
            "ZIRBANA_MEDIA_TLS" => Some("false".to_owned()),
            "ZIRBANA_JOBS_STORE" => Some("standby".to_owned()),
            _ => std::env::var(name).ok(),
        })?;
        let port: std::num::NonZero<u16> = found.cache.port;
        let receiver: &resources::QueueReceiver = &found.uploads;
        format!(
            "[{port},{},{},{},{},{},{:?},{:?},{:?},{:?},\"receiver\",{:?}]",
            refreshed.cache.port,
            found.sessions.port,
            found.media.tls,
            refreshed.media.tls,
            found.db.tls,
            found.jobs.store,
            refreshed.jobs.store,
            found.jobs.name,
            receiver.name,
            found.log_level
        )
    }),
    r#"((System.Func<string>)(() => {
        var found = Resources.Load();
        var refreshed = Resources.Load(name => name switch {
            "ZIRBANA_CACHE_PORT" => "1", "ZIRBANA_MEDIA_TLS" => "false", "ZIRBANA_JOBS_STORE" => "standby", _ => System.Environment.GetEnvironmentVariable(name),
        });
        return System.Text.Json.JsonSerializer.Serialize(new object[] {
            found.Cache.Port, refreshed.Cache.Port, found.Sessions.Port, found.Media.Tls, refreshed.Media.Tls,
            found.Db.Tls, found.Jobs.Store, refreshed.Jobs.Store, found.Jobs.Name, found.Uploads.Name, found.Uploads is Connections.QueueReceiverConnection ? "receiver" : "", found.LogLevel,
        });
    }))()"#,
];

#[rstest]
fn app_reads_distinct_resources_and_refreshes_values_without_changing_the_previous_result(#[values(TypeScript, Python, Rust, CSharp)] language: Language) -> Result<(), Failure> {
    let found = ran(language, &stated(PORTFOLIO, "portfolio")?, variables(&[("ZIRBANA_LOG_LEVEL", Some(""))]), language.of(REFRESHED))?;
    assert_eq!(zirbana::decoding::read::<Value>(found.as_bytes())?, json!([6380, 1, 65535, true, false, false, "postgres", "standby", "portfolio_jobs", "uploads", "receiver", ""]), "{language:?}");
    Ok(())
}

const FAULTY: [&str; 4] = ["resources()", "file.resources()", "{ let _ = resources::RESOURCES.read()?; String::new() }", "Resources.Load()"];

#[rstest]
fn resources_fail_once_naming_every_variable_unset_or_malformed(#[values(TypeScript, Python, Rust, CSharp)] language: Language) -> Result<(), Failure> {
    let changes = [
        ("ZIRBANA_CACHE_PORT", Some("+6380")),
        ("ZIRBANA_DB_PORT", Some("05432")),
        ("ZIRBANA_EVENTS_TLS", Some("True")),
        ("ZIRBANA_FILES_FORCE_PATH_STYLE", Some("")),
        ("ZIRBANA_MEDIA_SECRET_ACCESS_KEY", None),
        ("ZIRBANA_MEDIA_TLS", Some("yes")),
        ("ZIRBANA_SESSIONS_PORT", Some("65536")),
        ("ZIRBANA_LOG_LEVEL", None),
    ];
    let want = [
        r#"ZIRBANA_CACHE_PORT holds "+6380", not a port from 1 to 65535"#,
        r#"ZIRBANA_DB_PORT holds "05432", not a port from 1 to 65535"#,
        r#"ZIRBANA_EVENTS_TLS holds "True", not true or false"#,
        r#"ZIRBANA_FILES_FORCE_PATH_STYLE holds "", not true or false"#,
        "ZIRBANA_LOG_LEVEL is not set",
        "ZIRBANA_MEDIA_SECRET_ACCESS_KEY is not set",
        r#"ZIRBANA_MEDIA_TLS holds "yes", not true or false"#,
        r#"ZIRBANA_SESSIONS_PORT holds "65536", not a port from 1 to 65535"#,
    ];
    let refused = ran(language, &stated(PORTFOLIO, "portfolio")?, variables(&changes), language.of(FAULTY));
    let causes = match &refused {
        Err(Failure::Thrown { message }) =>
            message.strip_prefix("app portfolio cannot read its resources: ").and_then(|message| message.strip_suffix(": start it with `zirbana exec portfolio -- <command>`")),
        _ => None,
    }
    .map(|message| message.replace("\\u002B", "+").replace(", ZIRBANA_", "\nZIRBANA_"));
    let mut faults = causes.as_deref().map_or_else(Vec::new, |message| message.lines().collect::<Vec<_>>());
    faults.sort_unstable();
    assert_eq!(faults, want, "{language:?}: {refused:?}");
    Ok(())
}

const PRINTED: [&str; 4] = [
    concat!(
        "(() => { const found = resources(); return [[found.db.password, found.db.url, found.db.poolUrl, found.db.readUrl, found.files.secretAccessKey, ",
        "found.cache.password, found.events.url, found.stripeKey].join('\\x1f'), JSON.stringify(found), inspect(found, { depth: null })].join('\\x1e'); })()",
    ),
    concat!(
        "(lambda found: '\\x1e'.join(('\\x1f'.join((found.db.password, found.db.url, found.db.pool_url, found.db.read_url, found.files.secret_access_key, ",
        "found.cache.password, found.events.url, found.stripe_key)), repr(found), str(found))))(file.resources())",
    ),
    stringify!({
        let found = resources::RESOURCES.read()?;
        format!(
            "{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1f{}\x1e{found:?}",
            &*found.db.password,
            &*found.db.url,
            &*found.db.pool_url,
            &*found.db.read_url,
            &*found.files.secret_access_key,
            &*found.cache.password,
            &*found.events.url,
            &*found.stripe_key
        )
    }),
    r"((System.Func<string>)(() => {
        var found = Resources.Load();
        var fields = string.Join('\u001f', found.Db.Password, found.Db.Url, found.Db.PoolUrl, found.Db.ReadUrl, found.Files.SecretAccessKey, found.Cache.Password, found.Events.Url, found.StripeKey);
        return string.Join('\u001e', fields, System.Text.Json.JsonSerializer.Serialize(found), found.ToString());
    }))()",
];

#[rstest]
fn printed_record_hides_each_secret_that_app_code_reads_as_plain_text(#[values(TypeScript, Python, Rust, CSharp)] language: Language) -> Result<(), Failure> {
    let found = ran(language, &stated(PORTFOLIO, "portfolio")?, VARIABLES, language.of(PRINTED))?;
    let mut forms = found.split('\u{1e}');
    let names = [
        "ZIRBANA_DB_PASSWORD",
        "ZIRBANA_DB_URL",
        "ZIRBANA_DB_POOL_URL",
        "ZIRBANA_DB_READ_URL",
        "ZIRBANA_FILES_SECRET_ACCESS_KEY",
        "ZIRBANA_CACHE_PASSWORD",
        "ZIRBANA_EVENTS_URL",
        "ZIRBANA_STRIPE_KEY",
    ];
    let expected = names.map(|expected| VARIABLES.into_iter().find_map(|(name, value)| (name == expected).then_some(value)));
    let plaintext = forms.next().map(|form| form.split('\u{1f}').map(Some).collect::<Vec<_>>());
    assert_eq!(plaintext.as_deref(), Some(expected.as_slice()), "{language:?}: the application's direct reads");
    let printed = forms.collect::<Vec<_>>();
    assert_eq!(
        printed.len(),
        match language {
            Rust => 1,
            _ => 2,
        },
        "{language:?}: supported formats"
    );
    let public = ["portfolio-media", "portfolio.cache:", "https://api.example.com", "warn"];
    let confidential = VARIABLES.into_iter().map(|(_, value)| value).filter(|value| value.contains("hush"));
    assert!(printed.iter().all(|form| public.iter().all(|value| form.contains(value))), "{language:?}: public fields in {printed:?}");
    assert!(confidential.into_iter().all(|value| printed.iter().all(|form| !form.contains(value))), "{language:?}: confidential fields in {printed:?}");
    Ok(())
}

const REQUESTS: [&str; 4] = ["JSON.stringify(fixtures.db.request)", "file.fixtures.db.request", "", ""];

#[rstest]
fn fixture_requests_preserve_the_wire_and_rebase_sql_to_the_definition_root(#[values(TypeScript, Python)] language: Language) -> Result<(), Failure> {
    let found = ran(language, &stated(PORTFOLIO, "portfolio")?, [], language.of(REQUESTS))?;
    let want = json!({ "postgres": { "extensions": ["vector"], "structure": { "folder": "apps/portfolio/sql", "allow": ["drop-column"] } } });
    assert_eq!(zirbana::decoding::read::<Value>(found.as_bytes())?, want, "{language:?}: requests from the application's fixture API");
    Ok(())
}

const CONNECTIONS: [&str; 4] = [
    r#"(() => {
    const catalog = bindings.getCatalog();
    const status = bindings.getStatus();
    return JSON.stringify([[catalog.host, catalog.port, catalog.url], [status.host, status.port, status.url], "fixtures" in bindings]);
})()"#,
    r#"json.dumps((lambda catalog, status: [
    [catalog.host, catalog.port, catalog.url], [status.host, status.port, status.url],
    hasattr(file, "fixtures"),
])(file.get_catalog(), file.get_status()))"#,
    "",
    r#"((System.Func<string>)(() => {
        var catalog = Storefront.Resources.Catalog.Read();
        var status = Storefront.Resources.Status.Read();
        return System.Text.Json.JsonSerializer.Serialize(new object[] {
            new object[] { catalog.Host, catalog.Port, catalog.Url },
            new object[] { status.Host, status.Port, status.Url },
            typeof(Storefront.Resources).Assembly.GetType("Storefront.Fixtures") is not null
        });
    }))()"#,
];

#[rstest]
fn app_process_connections_use_observed_addresses_or_the_declared_peer_without_a_service_fixture(#[values(TypeScript, Python, CSharp)] language: Language) -> Result<(), Failure> {
    let project = definition(STOREFRONT)?;
    let app = named(&project, "storefront")?;
    let process = ProcessReference { app: named(&project, "catalog")?.id.clone(), process: Name::try_new("http")? };
    let socket = SocketAddr::new(Ipv6Addr::new(0x2001, 0xDB8, 0, 0, 0, 0, 0, 0x25).into(), 9188);
    let resources = resolved(project.document(), Os::Linux).map_err(Failure::Resources)?;
    let values =
        Bindings::new(&resources.instances).connect(project.document(), app, &BTreeMap::new(), Access::Bridge { proxy: None }, &BTreeMap::from([(process, socket)])).map_err(Failure::Connections)?;
    let found = ran(language, app, values.iter().map(|(name, value)| (name.as_ref(), value.expose_secret())), language.of(CONNECTIONS))?;
    assert_eq!(
        zirbana::decoding::read::<Value>(found.as_bytes())?,
        json!([["2001:db8::25", 9188, "http://[2001:db8::25]:9188/"], ["catalog.health", 8299, "http://catalog.health:8299/"], false]),
        "{language:?}"
    );
    Ok(())
}

// --- [RECORDS]

#[test]
fn typescript_app_consumes_readonly_fields_and_distinguishes_queue_roles() -> Result<(), Failure> {
    const SERVER: &str = r#"import { fixtures, getDb, getUploads, resources, type Queue, type RelationalDatabase } from "./resources.ts";
import { getInvoices } from "./shop.ts";

const { events, files, jobs } = resources();
const db = getDb();
const uploads = getUploads();
const port: number = db.port;
const pooled: string = db.poolUrl;
const replica: string = db.readUrl;
const encrypted: boolean = db.tls;
const store: string = jobs.store;
const streamed: string = events.store;
const jobPool: string = jobs.poolUrl;
const receiverPool: string = uploads.poolUrl;
const streamPool: string = events.poolUrl;
const reader: string = events.app;
const { endpoint, region, forcePathStyle, requestChecksumCalculation } = files;
const addressed: { readonly forcePathStyle: boolean; readonly requestChecksumCalculation: string } = { forcePathStyle, requestChecksumCalculation };
const reached = (database: RelationalDatabase): string => `${database.host}:${database.port}`;
const extension: "vector" = fixtures.db.request.postgres.extensions[0];
const role: "receiver" = uploads.role;
const sender: "sender" = getInvoices().role;
// @ts-expect-error
db.port = 1;
// @ts-expect-error
export const wrongRole: Queue = uploads;

export const read: readonly unknown[] = [
    port, pooled, replica, encrypted, store, streamed, jobPool, receiverPool, streamPool, reader, endpoint, region, addressed, reached(db), extension, role, sender,
];
"#;
    let project = TempDir::new()?;
    write_generated(project.path().join("resources.ts"), &stated(PORTFOLIO, "portfolio")?, &Target::TypeScript)?;
    write_generated(project.path().join("shop.ts"), &stated(QUEUE_HOMES, "shop")?, &Target::TypeScript)?;
    fs_err::write(project.path().join("server.ts"), SERVER)?;
    tsc(project.path())
}

#[test]
fn python_app_consumes_frozen_fields_and_distinguishes_queue_roles() -> Result<(), Failure> {
    const SERVER: &str = r#"import typing

from resources import Queue, QueueReceiver, RelationalDatabase, fixtures, get_db, get_uploads, resources
from shop import get_invoices

r = resources()
db = get_db()
port: int = db.port
pooled: str = db.pool_url
replica: str = db.read_url
encrypted: bool = db.tls
store: str = r.jobs.store
streamed: str = r.events.store
reader: str = r.events.app
prefix: str = r.cache.prefix
secret: str = r.files.secret_access_key
record: type[RelationalDatabase] = fixtures.db.record
receiver: QueueReceiver = get_uploads()
role: typing.Literal["receiver"] = receiver.role
sender: typing.Literal["sender"] = get_invoices().role
job_pool: str = r.jobs.pool_url
receiver_pool: str = receiver.pool_url
stream_pool: str = r.events.pool_url
request: str = fixtures.db.request
db.port = 1  # ty: ignore[invalid-assignment]
wrong_role: Queue = receiver  # ty: ignore[invalid-assignment]
"#;
    let project = TempDir::new()?;
    let (file, shop, server) = (project.path().join("resources.py"), project.path().join("shop.py"), project.path().join("server.py"));
    write_generated(&file, &stated(PORTFOLIO, "portfolio")?, &Target::Python)?;
    write_generated(&shop, &stated(QUEUE_HOMES, "shop")?, &Target::Python)?;
    fs_err::write(&server, SERVER)?;
    typed(project.path(), &[file, shop, server])
}

#[test]
fn typescript_exposes_a_client_secret_only_to_the_confidential_client() -> Result<(), Failure> {
    const CHECK: &str = "import type { Identity, Resources as Api } from './api.ts';
import type { IdentityConfidentialClient, Resources as Web } from './web.ts';
import type { IdentityPublicClient, Resources as Docs } from './docs.ts';

export const auth = (found: Api): Identity => found.auth;
export const login = (found: Web): IdentityConfidentialClient => found.auth;
export const browser = (found: Docs): IdentityPublicClient => found.auth;
export const callback = (client: IdentityPublicClient): string => client.callback;
export const secret = (client: IdentityConfidentialClient): string => client.clientSecret;
// @ts-expect-error
export const anonymousCallback = (found: Api): string => found.auth.callback;
// @ts-expect-error
export const leakedSecret = (client: IdentityPublicClient): string => client.clientSecret;
";
    let project = TempDir::new()?;
    ["api", "web", "docs"].into_iter().try_for_each(|app| write_generated(project.path().join(app).with_extension("ts"), &stated(IDENTITY, app)?, &Target::TypeScript))?;
    fs_err::write(project.path().join("check.ts"), CHECK)?;
    tsc(project.path())
}

#[test]
fn python_reads_the_identity_capabilities_of_each_app() -> Result<(), Failure> {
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
    const READ: &str = concat!(
        "json.dumps((lambda auth: [auth.issuer, auth.audience, auth.tls, getattr(auth, 'client_id', None), ",
        "getattr(auth, 'callback', None), getattr(auth, 'client_secret', None), hasattr(file, 'fixtures')])(file.resources(os.environ).auth))",
    );
    for (app, client, callback, confidential) in [
        ("api", None, None, None),
        ("web", Some("web-client"), Some("https://web.example.com/auth/callback"), Some("hush-client")),
        ("docs", Some("docs-client"), Some("https://docs.example.com/callback"), None),
    ] {
        let values = IDENTITY_VARIABLES.into_iter().map(|(name, value)| match name {
            "ZIRBANA_AUTH_CALLBACK" => (name, callback.unwrap_or("https://unused.example.com/callback")),
            "ZIRBANA_AUTH_CLIENT_ID" => (name, client.unwrap_or("unused-client")),
            _ => (name, value),
        });
        let found = ran(Python, &stated(IDENTITY, app)?, values, READ)?;
        assert_eq!(zirbana::decoding::read::<Value>(found.as_bytes())?, json!(["https://auth.example.com", "301", true, client, callback, confidential, false]), "{app}");
    }
    Ok(())
}

#[test]
fn rust_apps_can_name_their_identity_and_client_types() -> Result<(), Failure> {
    const CHECK: &str = "pub mod api;
pub mod web;

pub fn auth(found: api::Resources) -> api::Identity { found.auth }
pub fn login(found: web::Resources) -> web::IdentityConfidentialClient { found.auth }
pub fn callback(client: &web::IdentityConfidentialClient) -> &str { &client.callback }
";
    let root = TempDir::new()?;
    ["api", "web"].into_iter().try_for_each(|app| -> Result<(), Failure> {
        fs_err::create_dir_all(root.path().join(app))?;
        write_generated(root.path().join(app).join("mod.rs"), &stated(IDENTITY, app)?, &Target::Rust { library: Library::Embedded })?;
        Ok(())
    })?;
    fs_err::write(root.path().join("lib.rs"), CHECK)?;
    rustc(&root.path().join("lib.rs"))
}

#[test]
fn csharp_apps_can_name_their_identity_and_client_types() -> Result<(), Failure> { compiled(CSharp).map(drop) }

const RECORD: &str = r#"{
        let result = resources::DB.read_from(|name| match name {
            "ZIRBANA_DB_PORT" => Some("0"),
            "ZIRBANA_DB_TLS" => Some("1"),
            "ZIRBANA_DB_HOST" => None,
            _ => Some("set"),
        });
        match result { Ok(_) => String::new(), Err(unset) => format!("{unset}\n{unset:?}") }
    }"#;

#[test]
fn rust_record_read_names_every_property_unset_or_malformed_once() -> Result<(), Failure> {
    let found = ran(Rust, &stated(PORTFOLIO, "portfolio")?, [], RECORD)?;
    let want = concat!(
        r#"app portfolio cannot read its resources: ZIRBANA_DB_HOST is not set, ZIRBANA_DB_PORT holds "0", not a port from 1 to 65535, ZIRBANA_DB_TLS holds "1", not true or false: "#,
        "start it with `zirbana exec portfolio -- <command>`",
    );
    assert_eq!(found, format!("{want}\n{want}"), "`Display` and the `Debug` a `main` prints");
    Ok(())
}

#[test]
fn shared_connection_types_read_every_property_the_model_supplies() {
    const fn requested<T: zirbana_resources::Value>() -> fn() -> Vec<String> {
        || match Resource::<T>::new("shop", "DB").read_from(|_| None::<OsString>) {
            Ok(_) => Vec::new(),
            Err(unset) => unset.faults.iter().map(ToString::to_string).collect(),
        }
    }
    let shared = [
        (ServiceKind::RelationalDatabase, None, requested::<zirbana_resources::RelationalDatabase>()),
        (ServiceKind::ObjectStorage, None, requested::<zirbana_resources::ObjectStorage>()),
        (ServiceKind::Cache, None, requested::<zirbana_resources::Cache>()),
        (ServiceKind::KeyValue, None, requested::<zirbana_resources::KeyValue>()),
        (ServiceKind::Queue, None, requested::<zirbana_resources::Queue>()),
        (ServiceKind::Queue, None, requested::<zirbana_resources::QueueSender>()),
        (ServiceKind::Queue, None, requested::<zirbana_resources::QueueReceiver>()),
        (ServiceKind::Stream, None, requested::<zirbana_resources::Stream>()),
        (ServiceKind::Process, None, requested::<zirbana_resources::Process>()),
        (ServiceKind::Identity, None, requested::<zirbana_resources::Identity>()),
        (ServiceKind::Identity, Some(ClientType::PublicClient), requested::<zirbana_resources::IdentityPublicClient>()),
        (ServiceKind::Identity, Some(ClientType::ConfidentialClient), requested::<zirbana_resources::IdentityConfidentialClient>()),
    ];
    for (kind, client, read) in shared {
        let supplied = properties(kind).iter().chain(client.into_iter().flat_map(ClientType::properties)).map(|property| format!("DB_{property} is not set"));
        assert_eq!(read().into_iter().sorted().collect_vec(), supplied.sorted().collect_vec(), "{kind} {client:?}");
    }
}

#[rstest]
fn rust_library_accepts_the_connection_an_app_reads(#[values(Library::Embedded, Library::Referenced)] library: Library) -> Result<(), Failure> {
    const APP: &str = "pub mod resources;

pub fn database() -> Result<resources::RelationalDatabase, resources::Unset> { resources::DB.read() }
";
    const SHARED: &str = "
pub fn connected(database: &zirbana_resources::RelationalDatabase) -> &str { &database.pool_url }
pub fn pooled() -> Result<String, zirbana_resources::Unset> { Ok(connected(&resources::DB.read()?).to_owned()) }
";
    let root = TempDir::new()?;
    let source = Path::new(ROOT).join("crates/definition/resources/lib.rs");
    passed(Command::new("rustc").args(["--edition", "2024", "--crate-type", "rlib", "--crate-name", "zirbana_resources", "--out-dir"]).arg(root.path()).arg(source))?;
    fs_err::create_dir_all(root.path().join("resources"))?;
    write_generated(root.path().join("resources/mod.rs"), &stated(PORTFOLIO, "portfolio")?, &Target::Rust { library })?;
    let consumer = match library {
        Library::Embedded => APP.to_owned(),
        Library::Referenced => format!("{APP}{SHARED}"),
    };
    fs_err::write(root.path().join("lib.rs"), consumer)?;
    let mut compiler = Command::new("rustc");
    compiler.args(["--edition", "2024", "--crate-type", "lib", "--crate-name", "check", "--emit", "metadata", "-D", "warnings", "--out-dir"]).arg(root.path()).arg(root.path().join("lib.rs"));
    matches!(library, Library::Referenced).then(|| compiler.arg("--extern").arg(format!("zirbana_resources={}", root.path().join("libzirbana_resources.rlib").display())));
    passed(&mut compiler)
}

#[test]
fn csharp_library_accepts_the_connection_an_app_reads() -> Result<(), Failure> {
    const CONSUMER: &str = "using Zirbana;

namespace Shop;

public static class Database
{
    public static string Pooled(RelationalDatabaseConnection database) => database.PoolConnectionString;
    public static string Read() => Pooled(Resources.Db.Read());
}
";
    let root = TempDir::new()?;
    let project = root.path().join("Shop.csproj");
    let library = Path::new(ROOT).join("crates/definition/configuration/csharp/Connections.cs");
    let shared = root.path().join("library");
    fs_err::create_dir_all(&shared)?;
    write_csproj(&shared.join("Zirbana.csproj"), "Library", &format!(r#"<ItemGroup><Compile Include="{}" /></ItemGroup>"#, library.display()))?;
    write_csproj(&project, "Library", r#"<ItemGroup><Compile Remove="library/**" /><ProjectReference Include="library/Zirbana.csproj" /></ItemGroup>"#)?;
    write_generated(root.path().join("Resources.g.cs"), &stated(PORTFOLIO, "portfolio")?, &Target::CSharp { namespace: "Shop".to_owned(), library: Library::Referenced })?;
    fs_err::write(root.path().join("Database.cs"), CONSUMER)?;
    dotnet(&project).map(drop)
}

const BUCKET: [&str; 4] = [
    "(() => {
    const files = bindings.getFiles();
    return JSON.stringify([files.bucket, files.endpoint, files.forcePathStyle, files.requestChecksumCalculation, files.tls]);
})()",
    "json.dumps((lambda files: [
    files.bucket, files.endpoint, files.force_path_style, files.request_checksum_calculation, files.tls
])(file.get_files()))",
    stringify!({
        let files = resources::FILES.read()?;
        format!("[{:?},{:?},{},{:?},{}]", files.bucket, files.endpoint, files.force_path_style, files.request_checksum_calculation, files.tls)
    }),
    "((System.Func<string>)(() => {
    var files = Resources.Files.Read();
    return System.Text.Json.JsonSerializer.Serialize(new object[] {
        files.Bucket, files.Endpoint, files.ForcePathStyle, files.RequestChecksumCalculation, files.Tls
    });
}))()",
];

#[rstest]
fn reading_a_bucket_does_not_require_other_resources(#[values(TypeScript, Python, Rust, CSharp)] language: Language) -> Result<(), Failure> {
    let values = VARIABLES.into_iter().filter(|(name, _)| name.starts_with("ZIRBANA_FILES_"));
    let found = ran(language, &stated(PORTFOLIO, "portfolio")?, values, language.of(BUCKET))?;
    assert_eq!(zirbana::decoding::read::<Value>(found.as_bytes())?, json!(["portfolio-files", "http://127.0.0.1:8333", true, "WHEN_REQUIRED", false]), "{language:?}");
    Ok(())
}

const SETTINGS: &str = r#"((System.Func<string>)(() => {
        static System.Collections.Generic.Dictionary<string, object> Keywords(string text) {
            var parsed = new System.Data.Common.DbConnectionStringBuilder { ConnectionString = text };
            var fields = new System.Collections.Generic.Dictionary<string, object>();
            foreach (string key in parsed.Keys) fields.Add(key.ToLowerInvariant(), parsed[key]);
            return fields;
        }
        var resources = Resources.Load();
        var db = resources.Db;
        var local = db with { Tls = false, Url = "postgresql://local:@127.0.0.1:5432/portfolio" };
        return System.Text.Json.JsonSerializer.Serialize(new[] {
            Keywords(db.ConnectionString), Keywords(db.PoolConnectionString),
            Keywords(db.ReadConnectionString), Keywords(local.ConnectionString),
            Keywords(resources.Uploads.ConnectionString), Keywords(resources.Uploads.PoolConnectionString),
        });
    }))()"#;

#[test]
fn csharp_connection_settings_preserve_each_endpoints_address_and_session_semantics() -> Result<(), Failure> {
    let changes = [
        ("ZIRBANA_DB_URL", Some("postgresql://portfolio%40owner:hush%3Adb%3Bpart@primary.example.test:5544/portfolio%2Ddb?options=-c%20search_path%3Dbilling")),
        ("ZIRBANA_DB_POOL_URL", Some("postgresql://pool%2Bclient@pool.example.test:6445/portfolio%2Ddb")),
        (
            "ZIRBANA_DB_READ_URL",
            Some(concat!(
                "postgresql://readonly:hush%40read@replica.example.test:5546/portfolio%2Ddb?",
                "options=-c%20statement_timeout%3D500&sslmode=verify-ca&application_name=reports+jobs%3D%22night%22&channel_binding=require",
            )),
        ),
        ("ZIRBANA_DB_TLS", Some("true")),
    ];
    let found = ran(CSharp, &stated(PORTFOLIO, "portfolio")?, variables(&changes), SETTINGS)?;
    let want = json!([
        { "host": "primary.example.test", "port": "5544", "username": "portfolio@owner", "password": "hush:db;part", "database": "portfolio-db",
            "ssl mode": "VerifyFull", "options": "-c search_path=billing" },
        { "host": "pool.example.test", "port": "6445", "username": "pool+client", "database": "portfolio-db", "ssl mode": "VerifyFull", "no reset on close": "True" },
        { "host": "replica.example.test", "port": "5546", "username": "readonly", "password": "hush@read", "database": "portfolio-db", "ssl mode": "VerifyCA",
            "options": "-c statement_timeout=500", "application name": "reports+jobs=\"night\"", "channel binding": "require" },
        { "host": "127.0.0.1", "port": "5432", "username": "local", "database": "portfolio", "ssl mode": "Disable" },
        { "host": "127.0.0.1", "port": "5432", "username": "portfolio_uploads", "password": "hush-uploads", "database": "portfolio_db", "ssl mode": "Disable" },
        { "host": "127.0.0.1", "port": "6432", "username": "portfolio_uploads", "password": "hush-uploads", "database": "portfolio_db", "ssl mode": "Disable", "no reset on close": "True" },
    ]);
    assert_eq!(zirbana::decoding::read::<Value>(found.as_bytes())?, want);
    Ok(())
}
