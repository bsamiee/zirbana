use core::{iter, net::SocketAddr, num::NonZero, ops::RangeInclusive};
use std::{collections::BTreeSet, ffi::OsStr, io, os::unix::ffi::OsStrExt, path::Path, path::PathBuf, process::Command};

use heck::{AsShoutySnakeCase, AsSnakeCase};
use itertools::Itertools;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana::app::source::Source;
use zirbana::names::VariableName;
use zirbana::resource::connection::{Encoding, Property};
use zirbana::{App, Document};
use zirbana_configuration::{Inputs, Language, Library, Reader};
use zirbana_declarations::{
    Input, Process, Structure, StructureAllow, Unnamed, app, backend, bucket, cache, dotnet, files, identity, kv, node, postgres, python, queue, receive, rust, secret, stream,
};
use zirbana_project_tests::document;
use zirbana_resources::{DatabaseUrl, Fault, Reason, Resource, Scalar, Secret, record};

use crate::programs::{Failure, Project, ROOT, build_dotnet, run_command, write};

// --- [VALUES] --------------------------------------------------------------------------

const ENDPOINT: [(Property, &str); 5] =
    [(Property::Host, "127.0.0.1"), (Property::Port, "8080"), (Property::Url, "http://127.0.0.1:8080/"), (Property::Tls, "false"), (Property::PublicUrl, "http://web.localhost:8787/")];

// --- [TYPES] ---------------------------------------------------------------------------

type Given = Result<String, Option<&'static str>>;
type Row = [String; 4];

struct Variable<'app> {
    app: &'app str,
    entry: &'app str,
    property: String,
    name: VariableName,
    encoding: Encoding,
    is_nullable: bool,
}

impl Variable<'_> {
    fn outcome(&self, given: &Given) -> Given { if self.is_nullable && *given == Err(None) { Ok("absent".to_owned()) } else { given.clone() } }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Seconds(u64);

impl Scalar for Seconds {
    const EXPECTED: &'static str = "a number of seconds";

    fn parse(text: &str) -> Option<Self> { text.parse().ok().map(Self) }
}

record! {
    struct Limits {
        first: Seconds = "FIRST",
        next: Option<Seconds> = "NEXT",
    }

    struct Server {
        workers: NonZero<u8> = "WORKERS",
        offset: i32 = "OFFSET",
        address: SocketAddr = "ADDRESS",
        folder: Option<PathBuf> = "FOLDER",
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn spelled(name: &str) -> String { name.replace(['_', '-'], "").to_lowercase() }
fn row(app: &str, form: &str, name: &str, text: String) -> Row { [app.to_owned(), form.to_owned(), spelled(name), text] }

fn wanted((language, library): (Language, Library), apps: &[App], held: &[(&Variable<'_>, Given)]) -> BTreeSet<Row> {
    let (is_script, has_secret_type) = (matches!(language, Language::TypeScript | Language::JavaScript | Language::Python), !matches!(language, Language::TypeScript | Language::JavaScript));
    let leased = apps.iter().filter(|app| (is_script || library == Library::Referenced) && !matches!(app.source, Source::Files(_)));
    let requests = leased.clone().flat_map(|app| app.resources.iter().filter(|(_, request)| request.options().is_some()).map(move |(key, request)| (app, key, app.fixture(request))));
    let fixtures = requests.map(|(app, key, request)| row(app.id.name().as_ref(), "fixture", key.as_ref(), json!([key, request, {}]).to_string()));
    let running = leased.filter(|_| language != Language::Rust).flat_map(|app| app.processes().map(move |(name, process)| (app, name, process)));
    let processes = running.flat_map(|(app, name, process)| {
        let endpoint = app
            .serving_port(process)
            .into_iter()
            .flat_map(|_| ENDPOINT.into_iter().chain([(Property::Authority, "absent")]))
            .map(move |(property, text)| (format!("{name}{property}"), text.to_owned()));
        iter::once((name.to_string(), name.to_string())).chain(endpoint).map(move |(part, text)| row(app.id.name().as_ref(), "process", &part, text))
    });
    let alone = held.iter().into_group_map_by(|(variable, _)| (variable.app, "alone", variable.entry));
    let whole = held.iter().into_group_map_by(|(variable, _)| (variable.app, "whole", ""));
    let read = iter::chain(alone, whole).flat_map(|((app, form, entry), rows)| {
        let faults = rows.iter().filter_map(|(variable, given)| match variable.outcome(given) {
            Ok(_) => None,
            Err(None) => Some(format!("{} is not set", variable.name)),
            Err(Some(text)) => Some(format!("{} holds {text:?}", variable.name)),
        });
        let faults = faults.sorted_unstable().collect_vec();
        if faults.is_empty() {
            let is_printed = has_secret_type || rows.iter().any(|(variable, _)| entry.is_empty() || !variable.property.is_empty());
            let values = rows.iter().filter_map(|(variable, given)| Some(row(app, form, &format!("{}{}", variable.entry, variable.property), variable.outcome(given).ok()?)));
            values.chain(is_printed.then(|| row(app, "printed", entry, String::new()))).collect()
        } else {
            let advice = (app == "server").then(|| "start it with `zirbana exec app".to_owned());
            vec![row(app, &format!("{form} refused"), entry, faults.into_iter().chain(advice).join(", "))]
        }
    });
    read.chain(fixtures).chain(processes).collect()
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
    let endpoint = ENDPOINT.map(|(property, text)| (format!("leased/{property}"), text));
    let printed = run_command(program.envs(endpoint))?;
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

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [INPUTS]

fn definition(language: Language) -> io::Result<Document> {
    const KEYS: &str = "app async base bool class constructor crate dataclass decode entries environment event fault field fields fixtures from func gen import int lambda match name none object port \
        process queries reader record resource resources secret self source static str string super t then toJSON toString type value values variables x1Y2 zirbana zirbanaUrl";
    let own = |name: &str| match language {
        Language::TypeScript | Language::JavaScript => app(name, node(format!("apps/{name}"))),
        Language::Python => app(name, python(format!("apps/{name}"))),
        Language::Rust => app(name, rust(format!("apps/{name}"))),
        Language::CSharp => app(name, dotnet(format!("apps/{name}/App.csproj"))),
    };
    let keys = KEYS.split_whitespace().filter(|key| document(&backend("readers").apps(own("keys").settings(*key, "text"))).is_ok()).collect_vec();
    let hidden = keys.iter().fold(own("hidden"), |app, key| app.settings(*key, secret(Unnamed)));
    let plain = keys.iter().enumerate().fold(own("plain"), |app, (index, key)| {
        let value: Input<Unnamed> = match (*key, index % 3) {
            ("bool" | "int", _) => secret(Unnamed).into(),
            (_, 0) => "text".into(),
            (_, 1) => 7.into(),
            _ => true.into(),
        };
        app.settings(*key, value)
    });
    let mail = queue("mail");
    let peer = own("peer").resources("mail", receive(&mail)).processes("web", Process::new().port(8080));
    let structure = Structure::new("./sql").allow(StructureAllow::new().drop_column("public.posts.likes"));
    let [server, guide] = [own("server"), app("guide", files("public"))].map(|app| {
        let app = app.resources("db", postgres().extensions("vector").structure(structure.clone())).resources("userFiles", bucket(Unnamed)).resources("cache", cache()).resources("sessions", kv());
        app.resources("events", stream()).resources("jobs", queue(Unnamed)).resources("login", identity().callback("/login")).resources("api", identity())
    });
    let server = server.resources("sent", mail).resources("inbox", receive(queue("orders"))).resources("peer", peer.select("web"));
    let server = server.settings("logLevel", "info").settings("retries", 3).processes("web", Process::new().port(8080)).processes("order-worker", Process::new());
    document(&backend("readers").apps([hidden, plain, peer, server, guide.settings("title", "Studio")]))
}

fn variables(document: &Document) -> Vec<Variable<'_>> {
    let variables = document.apps.iter().flat_map(|app| {
        let connected = app.connections().flat_map(|(key, connection)| connection.fields.into_iter().map(move |field| (key, Some(field.property), field.variable, field.encoding)));
        let settings = document.settings(app).into_iter().map(|(key, encoding)| (key, None, VariableName::from(key), encoding));
        connected.chain(settings).map(move |(key, property, name, encoding)| Variable {
            app: app.id.name().as_ref(),
            entry: key.as_ref(),
            property: property.map_or_default(|property| property.to_string()),
            name,
            encoding,
            is_nullable: property.is_some_and(Property::is_nullable),
        })
    });
    variables.sorted_by_key(|variable| variable.encoding).collect()
}

fn given(&Variable { encoding, is_nullable, .. }: &Variable<'_>, index: usize, round: Option<usize>, whole: &RangeInclusive<i64>) -> Given {
    let malformed: &[_] = match encoding {
        Encoding::Port => &["0", "65536", "+80", "080", "", "80 ", "8e1"],
        Encoding::Flag => &["True", "1", "", "yes"],
        Encoding::Integer => &["1.5", "", "+7", "07", "-0", "1e3", "-", "0x10", "9223372036854775808", "-9223372036854775809"],
        Encoding::Text | Encoding::Secret => &[],
    };
    let refused =
        round.map_or_else(|| (is_nullable && index.is_multiple_of(2)).then_some(None), |round| malformed.iter().copied().map(Some).chain([None]).nth((index + round) % (malformed.len() + 7)));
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

fn unparsed(variable: &str, value: &str) -> Fault { Fault { variable: variable.to_owned(), reason: Reason::Malformed { value: value.to_owned(), expected: Seconds::EXPECTED } } }

// --- [PROGRAMS]

fn write_apps(folder: &Path, (language, library): (Language, Library), document: &Document) -> Result<(), Failure> {
    document.apps.iter().try_for_each(|app| {
        let name = app.id.name();
        let path = match language {
            Language::Python => format!("{name}/__init__.py"),
            Language::Rust => format!("{name}/mod.rs"),
            Language::CSharp => format!("{name}/Zirbana.g.cs"),
            Language::TypeScript | Language::JavaScript => format!("{name}.ts"),
        };
        let files = Reader { path: path.into(), language, library, .. }.render(document, app, Inputs { .. }).map_err(|refusals| Failure::Refused(refusals.into()))?;
        Ok(write(folder, files)?)
    })
}

fn csproj(output: &str, items: &str) -> String {
    format!(
        r#"<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><TargetFramework>net11.0</TargetFramework><OutputType>{output}</OutputType>
        <ImplicitUsings>enable</ImplicitUsings><Nullable>enable</Nullable><NuGetAudit>false</NuGetAudit></PropertyGroup><ItemGroup>{items}</ItemGroup></Project>"#,
    )
}

fn built(folder: &Path, (language, library): (Language, Library), document: &Document, variables: &[Variable<'_>]) -> Result<Command, Failure> {
    const READERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../tests/crates/definition/configuration/readers");
    write_apps(folder, (language, library), document)?;
    let apps = &document.apps;
    let mut program = match language {
        Language::TypeScript | Language::JavaScript => {
            fs_err::write(folder.join("package.json"), r#"{ "type": "module" }"#)?;
            fs_err::create_dir(folder.join("node_modules"))?;
            fs_err::os::unix::fs::symlink(Path::new(ROOT).join("sdks/typescript/zirbana"), folder.join("node_modules/zirbana"))?;
            let mut node = Command::new("node");
            node.arg(Path::new(READERS).join("reader.ts"));
            node
        }
        Language::Python => {
            let mut python = Command::new("python3");
            python.arg("-B").arg(Path::new(READERS).join("reader.py")).env("PYTHONPATH", Path::new(ROOT).join("sdks/python/zirbana/python"));
            python
        }
        Language::Rust => {
            let mut compiler = Command::new("rustc");
            compiler.args(["--edition", "2024", "-D", "warnings", "-o", "reader", "main.rs"]).current_dir(folder);
            let shared = match library {
                Library::Embedded => "crate::server",
                Library::Referenced => {
                    let source = Path::new(ROOT).join("crates/definition/resources/lib.rs");
                    run_command(Command::new("rustc").args(["--edition", "2024", "--crate-type", "rlib", "--crate-name", "zirbana_resources"]).arg(source).current_dir(folder))?;
                    compiler.args(["--extern", "zirbana_resources=libzirbana_resources.rlib"]);
                    "zirbana_resources"
                }
            };
            let modules = apps.iter().map(|app| format!("mod {};", app.id.name())).join(" ");
            let served = apps.iter().filter(|app| library == Library::Referenced && !matches!(app.source, Source::Files(_)));
            let leased =
                served.flat_map(|app| app.resources.iter().filter(|(_, request)| request.options().is_some()).map(move |(key, _)| format!("{} {};", app.id.name(), rust_constant(key.as_ref()))));
            let body = format!("report! {{ {} }} requests! {{ {} }}", rust_fields(variables), leased.format(" "));
            fs_err::write(folder.join("main.rs"), format!("{modules}\nuse {shared} as shared;\ninclude!(\"{READERS}/reader.rs\");\nfn main() {{ {body} }}\n"))?;
            run_command(&mut compiler)?;
            Command::new(folder.join("reader"))
        }
        Language::CSharp => {
            let reference = match library {
                Library::Embedded => "",
                Library::Referenced => {
                    fs_err::create_dir(folder.join("library"))?;
                    fs_err::write(folder.join("library/Library.csproj"), csproj("Library", &format!(r#"<ProjectReference Include="{ROOT}/sdks/dotnet/Zirbana/Zirbana.csproj" />"#)))?;
                    r#"<Compile Remove="library/**" /><ProjectReference Include="library/Library.csproj" />"#
                }
            };
            let project = folder.join("Reader.csproj");
            fs_err::write(&project, csproj("Exe", &format!(r#"<Compile Include="{READERS}/Reader.cs" />{reference}"#)))?;
            build_dotnet(&project)?
        }
    };
    program.args(apps.iter().map(|app| app.id.name().to_string())).current_dir(folder);
    Ok(program)
}

fn rust_constant(entry: &str) -> String { format!("{}{}", AsShoutySnakeCase(entry), if ["app", "resources"].contains(&entry) { "_" } else { "" }) }

fn rust_fields(variables: &[Variable<'_>]) -> String {
    let fields = variables.iter().map(|Variable { app, entry, property, is_nullable, .. }| {
        let constant = rust_constant(entry);
        let field = match AsSnakeCase(entry).to_string() {
            word if ["crate", "self", "super"].contains(&word.as_str()) => format!("{word}_"),
            word => format!("r#{word}"),
        };
        let part = if property.is_empty() { String::new() } else { format!(".{}", AsSnakeCase(property)) };
        let absent = if *is_nullable { r#".as_deref().unwrap_or("absent")"# } else { "" };
        (*app, format!("{constant} {field} {:?} [{part}{absent}];", format!("{entry}{property}")))
    });
    fields.into_group_map().into_iter().map(|(app, fields)| format!("{app} {{ {} }}", fields.join(" "))).join("\n")
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::typescript(Language::TypeScript)]
#[case::javascript(Language::JavaScript)]
#[case::python(Language::Python)]
#[case::rust(Language::Rust)]
#[case::csharp(Language::CSharp)]
fn an_app_reads_what_the_engine_supplies_names_what_it_does_not_and_prints_no_secret(
    #[case] language: Language,
    #[values(Library::Embedded, Library::Referenced)] library: Library,
) -> Result<(), Failure> {
    let whole = match language {
        Language::TypeScript | Language::JavaScript => -9_007_199_254_740_991..=9_007_199_254_740_991,
        Language::Python | Language::Rust | Language::CSharp => i64::MIN..=i64::MAX,
    };
    let document = definition(language)?;
    let variables = variables(&document);
    let folder = TempDir::new()?;
    let mut program = built(folder.path(), (language, library), &document, &variables)?;
    [None, Some(0), Some(8)].into_iter().try_for_each(|round| {
        let held = variables.iter().enumerate().map(|(index, variable)| (variable, given(variable, index, round, &whole))).collect_vec();
        let (read, wanted) = (read(&mut program, &held)?, wanted((language, library), &document.apps, &held));
        let differing = [read.difference(&wanted), wanted.difference(&read)].map(|rows| rows.take(8).collect_vec());
        assert_eq!(differing, [Vec::<&Row>::new(), Vec::new()], "rows read and not wanted, then wanted and not read, in round {round:?}");
        Ok(())
    })
}

#[rstest]
#[case::typescript(
    Language::TypeScript,
    "./server.ts",
    &[
        ("shop/consumer.ts", include_str!("readers/consumer.ts")),
        (
            "shop/tsconfig.json",
            concat!(r#"{ "extends": ""#, env!("CARGO_MANIFEST_DIR"), r#"/../../../tests/fixtures/tsconfig.json", "compilerOptions": { "declaration": true, "isolatedDeclarations": true } }"#)
        )
    ]
)]
#[case::python(Language::Python, "server.connections", &[("shop/consumer.py", include_str!("readers/consumer.py"))])]
fn app_code_is_checked_against_the_types_of_what_it_reads(
    #[case] language: Language,
    #[case] embedded: &str,
    #[case] files: &[(&str, &str)],
    #[values(Library::Embedded, Library::Referenced)] library: Library,
) -> Result<(), Failure> {
    let shared = if language == Language::Python { "zirbana.connections" } else { "zirbana/connections" };
    let connections = if library == Library::Embedded { embedded } else { shared };
    let files = files.iter().map(|(path, text)| (*path, text.replace(shared, connections))).collect_vec();
    let project = Project::new(language, files.iter().map(|(path, text)| (*path, text.as_str())))?;
    write_apps(&project.path("shop"), (language, library), &definition(language)?)?;
    project.build().map(drop)
}

#[test]
fn a_script_of_a_site_gets_its_types_from_the_file_beside_its_reader() -> Result<(), Failure> {
    let config = r#"{ "compilerOptions": { "checkJs": true, "module": "nodenext", "noEmit": true, "strict": true, "types": [] }, "files": ["main.js"] }"#;
    let project = Project::new(Language::JavaScript, [("shop/main.js", include_str!("readers/site.js")), ("shop/tsconfig.json", config)])?;
    write_apps(&project.path("shop"), (Language::JavaScript, Library::Embedded), &definition(Language::JavaScript)?)?;
    project.build().map(drop)
}

#[test]
fn csharp_connection_strings_keep_each_address_and_the_options_of_its_url() -> Result<(), Failure> {
    let printed = run_command(&mut Project::new(Language::CSharp, [("shop/Program.cs", include_str!("readers/Strings.cs"))])?.build()?)?;
    let want = json!([
        { "host": "primary.example.test", "port": "5544", "username": "portfolio@owner", "password": "hush:db;part", "database": "portfolio-db", "ssl mode": "VerifyFull",
          "options": "-c search_path=billing" },
        { "host": "replica.example.test", "port": "5546", "username": "readonly", "password": "hush@read", "database": "portfolio-db", "ssl mode": "verifyca",
          "application name": "reports+jobs=\"night\"", "channel binding": "require" },
        { "host": "::1", "username": "local", "database": "portfolio", "ssl mode": "Disable", "no reset on close": "True" },
        { "host": "one.example.test:5432,two.example.test:5433", "username": "app", "password": "hush&more", "database": "shop", "ssl mode": "VerifyFull",
          "target session attributes": "read-write", "no reset on close": "True" }
    ]);
    assert_eq!(zirbana::decoding::read::<Value>(printed.as_bytes())?, want);
    Ok(())
}

#[rstest]
#[case::public_roots("sslmode=verify-full&sslrootcert=system", "sslmode=verify-full")]
#[case::public_roots_before_a_weaker_mode("sslrootcert=system&application_name=shop&sslmode=require", "application_name=shop&sslmode=verify-full")]
#[case::file_of_an_authority("sslmode=verify-ca&sslrootcert=/etc/ssl/shop.pem", "sslmode=verify-ca&sslrootcert=/etc/ssl/shop.pem")]
fn a_database_url_in_rust_names_no_file_for_the_public_roots(#[case] stated: &str, #[case] want: &str) {
    let [url, want] = [stated, want].map(|query| format!("postgresql://shop:hush@db.example.com/shop?{query}"));
    assert_eq!(&*DatabaseUrl::from(url), want);
}

#[test]
fn a_variable_that_is_no_text_is_a_fault_apart_from_a_missing_one() {
    let read = Resource::<Secret>::new("shop", "TOKEN").read_from(|_| Some(OsStr::from_bytes(b"\xFF"))).map_err(|unset| unset.faults);
    assert_eq!(read, Err(vec![Fault { variable: "TOKEN".to_owned(), reason: Reason::NotUnicode }]));
}

#[rstest]
#[case::all_given(&[("LIMITS_FIRST", "30"), ("LIMITS_NEXT", "5")], Ok(Limits { first: Seconds(30), next: Some(Seconds(5)) }))]
#[case::optional_absent(&[("LIMITS_FIRST", "30")], Ok(Limits { first: Seconds(30), next: None }))]
#[case::each_wrong(&[("LIMITS_FIRST", "soon"), ("LIMITS_NEXT", "")], Err(vec![unparsed("LIMITS_FIRST", "soon"), unparsed("LIMITS_NEXT", "")]))]
fn a_type_of_the_app_reads_its_own_text_also_where_it_may_be_absent(#[case] given: &[(&str, &str)], #[case] want: Result<Limits, Vec<Fault>>) {
    let read = Resource::<Limits>::new("shop", "LIMITS").read_from(|name| given.iter().find(|(variable, _)| *variable == name).map(|(_, text)| *text));
    assert_eq!(read.map_err(|unset| unset.faults), want);
}

#[rstest]
#[case::in_range(["255", "-7", "127.0.0.1:8080", "/srv/shop"], Ok(Server { workers: NonZero::<u8>::MAX, offset: -7, address: ([127, 0, 0, 1], 8080).into(), folder: Some("/srv/shop".into()) }))]
#[case::out_of_range(["256", "+7", "127.0.0.1", ""], Err(vec!["SERVER_WORKERS", "SERVER_OFFSET", "SERVER_ADDRESS"]))]
fn a_record_takes_the_numbers_addresses_and_paths_of_the_standard_library(#[case] given: [&str; 4], #[case] want: Result<Server, Vec<&str>>) {
    let read = Resource::<Server>::new("shop", "SERVER")
        .read_from(|name| iter::zip(["SERVER_WORKERS", "SERVER_OFFSET", "SERVER_ADDRESS", "SERVER_FOLDER"], given).find(|(variable, _)| *variable == name).map(|(_, text)| text));
    let faults = |faults: Vec<Fault>| faults.into_iter().map(|fault| fault.variable).collect_vec();
    assert_eq!(read.map_err(|unset| faults(unset.faults)), want.map_err(|variables| variables.into_iter().map(str::to_owned).collect_vec()));
}
