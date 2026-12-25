use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use heck::{AsShoutySnakeCase, AsSnakeCase};
use itertools::{Either, Itertools};
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::{App, Setting};
use zirbana::names::{Key, VariableName};
use zirbana::resource::connection::Encoding;
use zirbana::resource::{Request, postgres};
use zirbana_configuration::{Library, Target};

use crate::{Failure, ROOT, dotnet, passed, write_csproj};

// --- [VALUES] --------------------------------------------------------------------------

const KEYS: [&str; 45] = [
    "async",
    "base",
    "bool",
    "class",
    "constructor",
    "crate",
    "dataclass",
    "decode",
    "event",
    "fault",
    "field",
    "fixtures",
    "from",
    "import",
    "int",
    "lambda",
    "match",
    "name",
    "none",
    "object",
    "port",
    "process",
    "queries",
    "reader",
    "record",
    "resource",
    "resources",
    "secret",
    "self",
    "source",
    "static",
    "str",
    "string",
    "super",
    "t",
    "then",
    "toJSON",
    "toString",
    "type",
    "value",
    "values",
    "variables",
    "x1Y2",
    "zirbana",
    "zirbanaUrl",
];

// --- [TYPES] ---------------------------------------------------------------------------

struct Variable {
    entry: String,
    property: String,
    name: String,
    encoding: Encoding,
    confidential: bool,
    text: Option<String>,
    is_refused: bool,
}

impl Variable {
    fn supplied(self, index: usize, largest: i64) -> Self {
        let word = if self.confidential { "hush" } else { "open" };
        let text = match self.encoding {
            Encoding::Port => (65_535 - index).to_string(),
            Encoding::Integer => [0, -1, largest, -largest].into_iter().cycle().nth(index / 3).unwrap_or_default().to_string(),
            Encoding::Flag => (index % 2 == 0).to_string(),
            _ if self.property.ends_with("URL") => format!("postgresql://owner:{word}@db{index}.example.com:5432/shop"),
            Encoding::Text | Encoding::Store => format!("{word} {index} é \"$1\" 'x' {{}} \\n"),
        };
        Self { text: Some(text), ..self }
    }

    fn broken(self, draw: usize) -> Self {
        let malformed: &[&str] = match self.encoding {
            Encoding::Port => &["0", "65536", "+80", "080", "", "80 ", "8e1"],
            Encoding::Flag => &["True", "1", "", "yes"],
            Encoding::Integer => &["1.5", "", "+7", "07", "1e3", "-", "0x10", "9223372036854775808"],
            Encoding::Text | Encoding::Store => &[],
        };
        match malformed.iter().cycle().nth(draw) {
            Some(text) => Self { text: Some((*text).to_owned()), is_refused: true, ..self },
            None if draw.is_multiple_of(3) => Self { text: None, is_refused: true, ..self },
            None => self,
        }
    }
}

struct Service {
    app: App,
    variables: Vec<Variable>,
}

impl Service {
    fn new(app: App) -> Self {
        let empty = |entry: &Key, name: &VariableName, encoding| Variable {
            entry: entry.to_string(),
            property: String::new(),
            name: name.to_string(),
            encoding,
            confidential: false,
            text: None,
            is_refused: false,
        };
        let connected = app.connections().flat_map(|(key, connection)| {
            let fields = connection.fields.into_iter();
            fields.map(move |field| Variable { property: field.property.to_string(), confidential: field.confidential, ..empty(key, &field.variable, field.encoding) })
        });
        let settings = app.settings.iter().map(|(key, setting)| {
            let encoding = match setting {
                Setting::Plain(postgres::Setting::Integer(_)) => Encoding::Integer,
                Setting::Plain(postgres::Setting::Boolean(_)) => Encoding::Flag,
                Setting::Plain(postgres::Setting::Text(_)) | Setting::Secret {} => Encoding::Text,
            };
            Variable { confidential: matches!(setting, Setting::Secret {}), ..empty(key, &VariableName::from(key), encoding) }
        });
        let variables = connected.chain(settings).collect();
        Self { app, variables }
    }

    fn name(&self) -> &str { self.app.id.name().as_ref() }

    fn entries(&self) -> impl Iterator<Item = (&str, impl Iterator<Item = &Variable>)> {
        let names = self.variables.iter().map(|variable| variable.entry.as_str()).unique();
        names.map(|entry| (entry, self.variables.iter().filter(move |variable| variable.entry == entry)))
    }

    fn rows(&self) -> impl Iterator<Item = String> {
        let read = |form: &str, entry: &str, variables: Vec<&Variable>| {
            let faults = variables.iter().filter(|variable| variable.is_refused).map(|variable| format!("{} {}", variable.name, if variable.text.is_some() { "holds" } else { "is" }));
            let faults = faults.sorted_unstable().join(", ");
            let held = variables.iter().map(|variable| row(self.name(), form, &variable.entry, &variable.property, variable.text.as_deref().unwrap_or_default()));
            if faults.is_empty() { held.collect_vec() } else { vec![row(self.name(), form, entry, "refused", &faults)] }
        };
        self.entries().flat_map(move |(entry, variables)| read("alone", entry, variables.collect())).chain(read("whole", "", self.variables.iter().collect())).collect_vec().into_iter()
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn apps() -> Result<Vec<App>, Failure> {
    let source = json!({ "node": { "path": "apps/server" } });
    let resources = json!({
        "db": { "postgres": { "extensions": ["vector"], "structure": { "folder": "./sql", "allow": ["drop-column"] } } },
        "files": { "bucket": {} }, "cache": { "cache": {} }, "sessions": { "kv": {} }, "events": { "stream": {} }, "jobs": { "queue": {} }, "sent": { "queue": { "name": "mail" } },
        "inbox": { "receive": { "queue": { "name": "orders" } } }, "login": { "identity": { "callback": "/login" } }, "api": { "identity": {} }, "peer": { "process": "app:peer/process:web" }
    });
    let settings = |value: fn(usize, &str) -> Value| KEYS.iter().enumerate().map(|(index, key)| ((*key).to_owned(), value(index, key))).collect::<Value>();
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

fn row(app: &str, form: &str, entry: &str, property: &str, held: &str) -> String {
    let [entry, property] = [entry, property].map(|name| name.replace('_', "").to_lowercase());
    format!("{app} {form} {entry}.{property} {held}")
}

fn rust(services: &[Service], library: Library) -> String {
    let show = |service: &Service, form: &str, held: &str, variables: &mut dyn Iterator<Item = &Variable>| {
        let mut shown = variables.map(|Variable { entry, property, confidential, .. }| {
            let field = if property.is_empty() { String::new() } else { format!(".{}", AsSnakeCase(property)) };
            format!(r#"show("{}", "{form}", "{entry}", "{property}", {}{held}{field});"#, service.name(), if *confidential { "&*" } else { "&" })
        });
        shown.join(" ")
    };
    let read = |service: &Service| {
        let name = service.name();
        let alone = service.entries().map(|(entry, mut variables)| {
            let constant = if entry == "resources" { "RESOURCES_".to_owned() } else { AsShoutySnakeCase(entry).to_string() };
            let shown = show(service, "alone", "found", &mut variables);
            format!(r#"match {name}::{constant}.read_from(|name| given("{name}", name)) {{ Ok(found) => {{ {shown} }} Err(unset) => show("{name}", "alone", "{entry}", "refused", &unset) }}"#)
        });
        let whole = service.entries().map(|(entry, mut variables)| {
            let field = match AsSnakeCase(entry).to_string().as_str() {
                snake @ ("self" | "super" | "crate") => format!("{snake}_"),
                snake @ ("async" | "match" | "static" | "type") => format!("r#{snake}"),
                snake => snake.to_owned(),
            };
            show(service, "whole", &format!("found.{field}"), &mut variables)
        });
        let source = if name == "server" { "read()".to_owned() } else { format!(r#"read_from(|name| given("{name}", name))"#) };
        let (alone, whole) = (alone.collect_vec().join("\n"), whole.collect_vec().join("\n"));
        format!(
            r#"{alone}
match {name}::RESOURCES.{source} {{
    Ok(found) => {{ {whole} show("{name}", "printed", "", "", &format!("{{found:?}}")); }}
    Err(unset) => show("{name}", "whole", "", "refused", &unset),
}}"#
        )
    };
    let shared = if library == Library::Embedded { "server" } else { "zirbana_resources" };
    format!(
        r#"{}
fn given(app: &str, name: &str) -> Option<String> {{
    std::fs::read_to_string("values").ok()?.lines().find_map(|line| line.strip_prefix(&format!("{{app}}\t{{name}}\t")).map(str::to_owned))
}}
fn show(app: &str, form: &str, entry: &str, property: &str, held: &(impl std::fmt::Display + ?Sized)) {{ println!("{{app}}\t{{form}}\t{{entry}}\t{{property}}\t{{held}}"); }}
pub fn pooled(database: &{shared}::RelationalDatabase) -> (&str, core::num::NonZero<u16>, bool) {{ (&database.pool_url, database.port, database.tls) }}
fn main() {{
{}
_ = server::DB.read().map(|database| pooled(&database).2);
}}
"#,
        services.iter().map(|service| format!("mod {};", service.name())).join(" "),
        services.iter().map(read).join("\n")
    )
}

fn built(folder: &Path, target: &Target, services: &[Service]) -> Result<Command, Failure> {
    let place = |name: &str| fs_err::copy(Path::new(ROOT).join("tests/crates/definition/configuration/readers").join(name), folder.join(name));
    let generated = |extension: &str| {
        services.iter().try_for_each(|service| {
            let target = match target {
                Target::CSharp { library, .. } => Target::CSharp { namespace: format!("Studio.{}", service.name()), library: *library },
                target => target.clone(),
            };
            fs_err::write(folder.join(service.name()).with_extension(extension), target.render(&service.app))
        })
    };
    let mut program = match target {
        Target::TypeScript | Target::JavaScript => {
            let extension = if *target == Target::TypeScript { "ts" } else { "js" };
            generated(extension)?;
            place("reader.ts")?;
            fs_err::write(folder.join("package.json"), r#"{"type":"module"}"#)?;
            let mut node = Command::new("node");
            node.args(["reader.ts", "values", extension]);
            node
        }
        Target::Python => {
            generated("py")?;
            place("reader.py")?;
            let mut python = Command::new("python3");
            python.args(["-B", "reader.py", "values"]);
            python
        }
        Target::Rust { library } => {
            generated("rs")?;
            fs_err::write(folder.join("main.rs"), rust(services, *library))?;
            let mut compiler = Command::new("rustc");
            compiler.args(["--edition", "2024", "-D", "warnings", "-o", "reader", "main.rs"]).current_dir(folder);
            if *library == Library::Referenced {
                let source = Path::new(ROOT).join("crates/definition/resources/lib.rs");
                passed(Command::new("rustc").args(["--edition", "2024", "--crate-type", "rlib", "--crate-name", "zirbana_resources"]).arg(source).current_dir(folder))?;
                compiler.args(["--extern", "zirbana_resources=libzirbana_resources.rlib"]);
            }
            passed(&mut compiler)?;
            Command::new(folder.join("reader"))
        }
        Target::CSharp { library, .. } => {
            generated("cs")?;
            place("Reader.cs")?;
            let shared = Path::new(ROOT).join("crates/definition/configuration/csharp/Connections.cs");
            let reference = if *library == Library::Embedded {
                ""
            } else {
                fs_err::create_dir(folder.join("library"))?;
                write_csproj(&folder.join("library/Zirbana.csproj"), "Library", &format!(r#"<ItemGroup><Compile Include="{}" /></ItemGroup>"#, shared.display()))?;
                r#"<ItemGroup><Compile Remove="library/**" /><ProjectReference Include="library/Zirbana.csproj" /></ItemGroup>"#
            };
            write_csproj(&folder.join("Reader.csproj"), "Exe", reference)?;
            let mut reader = dotnet(&folder.join("Reader.csproj"))?;
            reader.arg("values");
            reader
        }
    };
    program.args(services.iter().map(Service::name)).current_dir(folder);
    Ok(program)
}

fn run(program: &mut Command, folder: &Path, services: &[Service]) -> Result<(BTreeSet<String>, Vec<[String; 4]>), Failure> {
    let stated = || services.iter().flat_map(|service| service.variables.iter().filter_map(|variable| Some((service.name(), &variable.name, variable.text.as_ref()?))));
    fs_err::write(folder.join("values"), stated().map(|(app, name, text)| format!("{app}\t{name}\t{text}")).join("\n"))?;
    let inherited = std::env::vars_os().filter(|(name, _)| !name.as_encoded_bytes().starts_with(b"ZIRBANA_"));
    let printed = passed(program.env_clear().envs(inherited).envs(stated().filter(|(app, ..)| *app == "server").map(|(_, name, text)| (name, text))))?;
    let faults =
        |message: &str| message.split_ascii_whitespace().tuple_windows().filter(|(name, _)| name.starts_with("ZIRBANA_")).map(|(name, verb)| format!("{name} {verb}")).sorted_unstable().join(", ");
    Ok(printed.lines().filter_map(|line| line.splitn(5, '\t').collect_tuple()).partition_map(|(app, form, entry, property, held)| match (form, property) {
        ("whole" | "alone", "refused") => Either::Left(row(app, form, entry, property, &faults(held))),
        ("whole" | "alone", _) => Either::Left(row(app, form, entry, property, held)),
        _ => Either::Right([app, form, entry, held].map(str::to_owned)),
    }))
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
fn an_app_reads_what_the_engine_supplies_and_names_what_it_does_not(#[case] target: Target) -> Result<(), Failure> {
    let (is_reserved, largest): (fn(&Key) -> bool, _) = match target {
        Target::CSharp { .. } => (Key::is_dotnet_member, i64::MAX),
        Target::TypeScript | Target::JavaScript => (Key::is_javascript_member, 9_007_199_254_740_991),
        Target::Python | Target::Rust { .. } => (|_| false, i64::MAX),
    };
    let services = |round: Option<usize>| {
        let apps = apps()?.into_iter().map(|app| Service::new(App { settings: app.settings.into_iter().filter(|(key, _)| !is_reserved(key)).collect(), ..app }));
        let supplied = apps.map(|Service { app, variables }| {
            let variables = variables.into_iter().enumerate().map(|(index, variable)| {
                let variable = variable.supplied(index, largest);
                if let Some(round) = round { variable.broken(index + round) } else { variable }
            });
            Service { app, variables: variables.collect() }
        });
        Ok::<_, Failure>(supplied.collect_vec())
    };
    let folder = TempDir::new()?;
    let supplied = services(None)?;
    let mut program = built(folder.path(), &target, &supplied)?;

    let (read, shown) = run(&mut program, folder.path(), &supplied)?;
    assert_rows(&read, &supplied);
    for service in &supplied {
        let of = |wanted: &'static str| shown.iter().filter(move |[app, form, ..]| app == service.name() && form == wanted);
        let public = service.variables.iter().filter(|variable| matches!(variable.encoding, Encoding::Port | Encoding::Integer)).filter_map(|variable| variable.text.as_deref()).collect_vec();
        let printed = of("printed").map(|[.., text]| (text.contains("hush"), public.iter().all(|value| text.contains(value)))).unique().collect_vec();
        assert_eq!(printed, [(false, true)], "a log holds the public values of `{}` and no other", service.name());
        let fixtures = of("fixture").map(|[_, _, entry, text]| Ok((entry.clone(), zirbana::decoding::read::<Value>(text.as_bytes())?))).collect::<Result<Vec<_>, Failure>>()?;
        let databases = service
            .app
            .resources
            .iter()
            .filter_map(|(key, request)| if let Request::Postgres(database) = request { Some((key.to_string(), json!(Request::Postgres(service.app.fixture(database))))) } else { None });
        let is_fixed = service.name() == "server" && matches!(target, Target::TypeScript | Target::JavaScript | Target::Python);
        assert_eq!(fixtures, databases.filter(|_| is_fixed).collect_vec());
    }
    (0..8).try_for_each(|round| {
        let faulted = services(Some(round))?;
        assert_rows(&run(&mut program, folder.path(), &faulted)?.0, &faulted);
        Ok(())
    })
}

#[track_caller]
fn assert_rows(read: &BTreeSet<String>, services: &[Service]) {
    let supplied = services.iter().flat_map(Service::rows).collect::<BTreeSet<_>>();
    assert_eq!((read.difference(&supplied).take(8).collect_vec(), supplied.difference(read).take(8).collect_vec()), (Vec::new(), Vec::new()), "read, then supplied");
}
