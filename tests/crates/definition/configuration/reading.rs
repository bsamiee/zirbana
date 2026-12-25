use core::iter;
use core::ops::RangeInclusive;
use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::Command;

use heck::{AsShoutySnakeCase, AsSnakeCase};
use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::App;
use zirbana::names::{Key, VariableName};
use zirbana::resource::Request;
use zirbana::resource::connection::Encoding;
use zirbana_configuration::{Library, Target};
use zirbana_resources::{Fault, Reason, Resource, Secret};

use crate::{Failure, ROOT, SHARED_CSHARP, dotnet, extension, passed, write_apps, write_csproj};

// --- [VALUES] --------------------------------------------------------------------------

const READERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tests/crates/definition/configuration/readers");
const KEYS: &str = "app async base bool class constructor crate dataclass decode entries environment event fault field fields fixtures from func gen import int lambda match name none object port \
    process queries reader record resource resources secret self source static str string super t then toJSON toString type value values variables x1Y2 zirbana zirbanaUrl";

// --- [TYPES] ---------------------------------------------------------------------------

struct Variable<'app> {
    app: &'app str,
    entry: &'app str,
    property: String,
    name: VariableName,
    encoding: Encoding,
}

type Given = Result<String, Option<&'static str>>;

type Row = [String; 4];

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [INPUTS]

pub(crate) fn apps() -> Result<Vec<App>, Failure> {
    let source = json!({ "node": { "path": "apps/server" } });
    let resources = json!({
        "db": { "postgres": { "extensions": ["vector"], "structure": { "folder": "./sql", "allow": ["drop-column"] } } },
        "files": { "bucket": {} }, "cache": { "cache": {} }, "sessions": { "kv": {} }, "events": { "stream": {} }, "jobs": { "queue": {} }, "sent": { "queue": { "name": "mail" } },
        "inbox": { "receive": { "queue": { "name": "orders" } } }, "login": { "identity": { "callback": "/login" } }, "api": { "identity": {} }, "peer": { "process": "app:peer/process:web" }
    });
    let settings = |value: fn(usize, &str) -> Value| KEYS.split(' ').enumerate().map(|(index, key)| (key.to_owned(), value(index, key))).collect::<Value>();
    let plain = settings(|index, key| match (key, index % 3) {
        ("bool" | "int", _) => json!({ "secret": {} }),
        (_, 0) => json!("text"),
        (_, 1) => json!(7),
        _ => json!(true),
    });
    Ok(serde_path_to_error::deserialize(json!([
        { "id": "app:hidden", "source": source, "settings": settings(|_, _| json!({ "secret": {} })) },
        { "id": "app:plain", "source": source, "settings": plain },
        { "id": "app:server", "source": source, "resources": resources, "settings": { "logLevel": "info", "retries": 3 } },
        { "id": "app:guide", "source": { "files": { "folder": "public" } }, "resources": resources, "settings": { "title": "Studio" } },
    ]))?)
}

fn variables(apps: &[App]) -> Vec<Variable<'_>> {
    let variables = apps.iter().flat_map(|app| {
        let connected = app.connections().flat_map(|(key, connection)| connection.fields.into_iter().map(move |field| (key, field.property.to_string(), field.variable, field.encoding)));
        let settings = app.settings.iter().map(|(key, setting)| (key, String::new(), VariableName::from(key), Encoding::from(setting)));
        connected.chain(settings).map(move |(key, property, name, encoding)| Variable { app: app.id.name().as_ref(), entry: key.as_ref(), property, name, encoding })
    });
    variables.sorted_by_key(|variable| variable.encoding).collect()
}

fn given(encoding: Encoding, index: usize, round: Option<usize>, whole: &RangeInclusive<i64>) -> Given {
    let malformed: &[_] = match encoding {
        Encoding::Port => &["0", "65536", "+80", "080", "", "80 ", "8e1"],
        Encoding::Flag => &["True", "1", "", "yes"],
        Encoding::Integer => &["1.5", "", "+7", "07", "-0", "1e3", "-", "0x10", "9223372036854775808", "-9223372036854775809"],
        Encoding::Text | Encoding::Secret => &[],
    };
    let refused = round.and_then(|round| malformed.iter().copied().map(Some).chain([None]).nth((index + round) % (malformed.len() + 7)));
    refused.map_or_else(
        || {
            Ok(match encoding {
                Encoding::Port if index.is_multiple_of(8) => "1".to_owned(),
                Encoding::Port => (65_536 - index % 8).to_string(),
                Encoding::Integer => [0, -1, *whole.start(), *whole.end()].into_iter().cycle().nth(index).unwrap_or_default().to_string(),
                Encoding::Flag => index.is_multiple_of(2).to_string(),
                Encoding::Text if index.is_multiple_of(8) => String::new(),
                Encoding::Text | Encoding::Secret => {
                    let word = if encoding == Encoding::Secret { "hush" } else { "open" };
                    format!("postgresql://{word}@db{index}.example.com/shop?application_name=é \"$1\" 'x' {{}} \\n \t\n`${{x}}")
                }
            })
        },
        Err,
    )
}

// --- [PROGRAMS]

fn built(folder: &Path, target: &Target, apps: &[App], variables: &[Variable<'_>]) -> Result<Command, Failure> {
    write_apps(folder, target, apps)?;
    let mut program = match target {
        Target::TypeScript | Target::JavaScript => {
            fs_err::write(folder.join("package.json"), r#"{ "type": "module" }"#)?;
            let mut node = Command::new("node");
            node.arg(Path::new(READERS).join("reader.ts")).arg(extension(target));
            node
        }
        Target::Python => {
            let mut python = Command::new("python3");
            python.arg("-B").arg(Path::new(READERS).join("reader.py"));
            python
        }
        Target::Rust { library } => {
            let mut compiler = Command::new("rustc");
            compiler.args(["--edition", "2024", "-D", "warnings", "-o", "reader", "main.rs"]).current_dir(folder);
            let shared = match library {
                Library::Embedded => "crate::server",
                Library::Referenced => {
                    let source = Path::new(ROOT).join("crates/definition/resources/lib.rs");
                    passed(Command::new("rustc").args(["--edition", "2024", "--crate-type", "rlib", "--crate-name", "zirbana_resources"]).arg(source).current_dir(folder))?;
                    compiler.args(["--extern", "zirbana_resources=libzirbana_resources.rlib"]);
                    "zirbana_resources"
                }
            };
            let modules = apps.iter().map(|app| format!("mod {};", app.id.name())).join(" ");
            fs_err::write(folder.join("main.rs"), format!("{modules}\nuse {shared} as shared;\ninclude!(\"{READERS}/reader.rs\");\nfn main() {{ report! {{ {} }} }}\n", rust_fields(variables)))?;
            passed(&mut compiler)?;
            Command::new(folder.join("reader"))
        }
        Target::CSharp { library, .. } => {
            let (shared, reference) = match library {
                Library::Embedded => ("_3d.my_api.@event.server.Connections", ""),
                Library::Referenced => {
                    fs_err::create_dir(folder.join("library"))?;
                    write_csproj(&folder.join("library/Zirbana.csproj"), "Library", SHARED_CSHARP)?;
                    ("Zirbana", r#"<Compile Remove="library/**" /><ProjectReference Include="library/Zirbana.csproj" />"#)
                }
            };
            let project = folder.join("Reader.csproj");
            write_csproj(&project, "Exe", &format!(r#"<ItemGroup><Compile Include="{READERS}/Reader.cs" /><Using Include="{shared}" />{reference}</ItemGroup>"#))?;
            dotnet(&project)?
        }
    };
    program.args(apps.iter().map(|app| app.id.name().to_string())).current_dir(folder);
    Ok(program)
}

fn rust_fields(variables: &[Variable<'_>]) -> String {
    let fields = variables.iter().map(|Variable { app, entry, property, .. }| {
        let constant = if *entry == "resources" { "RESOURCES_".to_owned() } else { AsShoutySnakeCase(entry).to_string() };
        let field = match AsSnakeCase(entry).to_string() {
            word if ["crate", "self", "super"].contains(&word.as_str()) => format!("{word}_"),
            word => format!("r#{word}"),
        };
        let dot = if property.is_empty() { "" } else { "." };
        (*app, format!("{constant} {field}{dot}{};", AsSnakeCase(property)))
    });
    fields.into_group_map().into_iter().map(|(app, fields)| format!("{app} {{ {} }}", fields.join(" "))).join("\n")
}

// --- [OUTCOMES]

fn spelled(name: &str) -> String { name.replace('_', "").to_lowercase() }

fn row(app: &str, form: &str, name: &str, text: String) -> Row { [app.to_owned(), form.to_owned(), spelled(name), text] }

fn wanted(target: &Target, apps: &[App], held: &[(&Variable<'_>, Given)]) -> BTreeSet<Row> {
    let has_fixtures = !matches!(target, Target::Rust { .. } | Target::CSharp { library: Library::Embedded, .. });
    let has_secret_type = !matches!(target, Target::TypeScript | Target::JavaScript);
    let requests = apps.iter().filter(|app| has_fixtures && app.id.name().as_ref() == "server").flat_map(|app| app.resources.iter().map(move |(key, request)| (app, key, request)));
    let fixtures = requests.filter_map(|(app, key, request)| match request {
        Request::Postgres(database) => Some(row("server", "fixture", key.as_ref(), json!(Request::Postgres(app.fixture(database))).to_string())),
        _ => None,
    });
    let alone = held.iter().into_group_map_by(|(variable, _)| (variable.app, "alone", variable.entry));
    let whole = held.iter().into_group_map_by(|(variable, _)| (variable.app, "whole", ""));
    let read = iter::chain(alone, whole).flat_map(|((app, form, entry), rows)| {
        let faults = rows.iter().filter_map(|(variable, given)| match given {
            Ok(_) => None,
            Err(None) => Some(format!("{} is not set", variable.name)),
            Err(Some(text)) => Some(format!("{} holds {text:?}", variable.name)),
        });
        let faults = faults.sorted_unstable().collect_vec();
        if faults.is_empty() {
            let is_printed = has_secret_type || rows.iter().any(|(variable, _)| entry.is_empty() || !variable.property.is_empty());
            let values = rows.iter().filter_map(|(variable, given)| Some(row(app, form, &format!("{}{}", variable.entry, variable.property), given.clone().ok()?)));
            values.chain(is_printed.then(|| row(app, "printed", entry, String::new()))).collect()
        } else {
            let advice = (app == "server").then(|| "start it with `zirbana exec app".to_owned());
            vec![row(app, &format!("{form} refused"), entry, faults.into_iter().chain(advice).join(", "))]
        }
    });
    read.chain(fixtures).collect()
}

fn read(program: &mut Command, held: &[(&Variable<'_>, Given)]) -> Result<BTreeSet<Row>, Failure> {
    for (variable, given) in held {
        let name = if variable.app == "server" { variable.name.to_string() } else { format!("{}/{}", variable.app, variable.name) };
        match given {
            Ok(text) => program.env(name, text),
            Err(Some(text)) => program.env(name, text),
            Err(None) => program.env_remove(name),
        };
    }
    let printed = passed(program)?;
    let rows = printed.split('\x1E').filter_map(|line| line.split('\x1F').collect_array::<4>()).map(|[app, form, name, text]| {
        let is_safe = || {
            let shown = held.iter().filter(|(variable, _)| variable.app == app && (name.is_empty() || spelled(variable.entry) == spelled(name)));
            let mut numbers = shown.filter(|(variable, _)| matches!(variable.encoding, Encoding::Port | Encoding::Integer));
            !text.contains("hush") && numbers.all(|(_, given)| given.as_ref().is_ok_and(|number| text.contains(number)))
        };
        let text = match form {
            "printed" if is_safe() => String::new(),
            "fixture" => zirbana::decoding::read::<Value>(text.as_bytes())?.to_string(),
            "alone refused" | "whole refused" => {
                let parts = text.split([',', ':']).map(str::trim_start);
                parts.filter(|part| part.starts_with("ZIRBANA_") || part.contains("zirbana exec")).sorted_unstable().join(", ")
            }
            _ => text.to_owned(),
        };
        Ok::<_, Failure>(row(app, form, name, text))
    });
    rows.collect()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Target::TypeScript)]
#[case::javascript(Target::JavaScript)]
#[case::python(Target::Python)]
#[case::rust(Target::Rust { library: Library::Embedded })]
#[case::rust_with_a_shared_library(Target::Rust { library: Library::Referenced })]
#[case::csharp(Target::CSharp { namespace: String::new(), library: Library::Embedded })]
#[case::csharp_with_a_shared_library(Target::CSharp { namespace: String::new(), library: Library::Referenced })]
fn an_app_reads_what_the_engine_supplies_names_what_it_does_not_and_prints_no_secret(#[case] target: Target) -> Result<(), Failure> {
    let (is_reserved, whole): (fn(&Key) -> bool, _) = match target {
        Target::CSharp { .. } => (Key::is_dotnet_member, i64::MIN..=i64::MAX),
        Target::TypeScript | Target::JavaScript => (Key::is_javascript_member, -9_007_199_254_740_991..=9_007_199_254_740_991),
        Target::Python | Target::Rust { .. } => (|_| false, i64::MIN..=i64::MAX),
    };
    let apps = apps()?.into_iter().map(|app| App { settings: app.settings.into_iter().filter(|(key, _)| !is_reserved(key)).collect(), ..app }).collect_vec();
    let variables = variables(&apps);
    let folder = TempDir::new()?;
    let mut program = built(folder.path(), &target, &apps, &variables)?;
    [None, Some(0), Some(8)].into_iter().try_for_each(|round| {
        let held = variables.iter().enumerate().map(|(index, variable)| (variable, given(variable.encoding, index, round, &whole))).collect_vec();
        let (read, wanted) = (read(&mut program, &held)?, wanted(&target, &apps, &held));
        let differing = [read.difference(&wanted), wanted.difference(&read)].map(|rows| rows.take(8).collect_vec());
        assert_eq!(differing, [Vec::<&Row>::new(), Vec::new()], "rows read and not wanted, then wanted and not read, in round {round:?}");
        Ok(())
    })
}

#[test]
fn a_variable_that_is_no_text_is_a_fault_apart_from_a_missing_one() {
    let read = Resource::<Secret>::new("shop", "TOKEN").read_from(|_| Some(OsStr::from_bytes(b"\xFF"))).map_err(|unset| unset.faults);
    assert_eq!(read, Err(vec![Fault { variable: "TOKEN".to_owned(), reason: Reason::NotUnicode }]));
}
