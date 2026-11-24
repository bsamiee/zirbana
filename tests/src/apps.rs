//! Shapes of an app: what a writer states under `apps` decodes into the model unchanged, and what a document alone breaks is refused by its subject.

use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use jiff::ToSpan as _;
use nonempty_collections::{NEVec, nev};
use proptest::arbitrary::any;
use proptest::sample::select;
use proptest::{prop_assert_eq, proptest};
use rstest::rstest;
use zirbana_catalog::{Base, Crate, Dotnet, Files, Package, Postgres, Structure};
use zirbana_document::{App, Document, DocumentError, Image, Process, Queue, Reference, Request, Schema, Setting, Source, decoded};
use zirbana_types::{Attempts, By, Duration, Field, Http, HttpPath, HttpProbe, Id, Keep, Key, Kind, Name, Owner, Ready, Refusal, Restart, Rule, Signal, Start, Stop, Subject};

const ENGINE: &str = env!("CARGO_PKG_VERSION");

/// A digest of SHA-256: 64 lowercase hexadecimal digits.
const DIGEST: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

/// A golden document with `<version>` written as the engine's, decoded.
fn golden(document: &str) -> Result<Document, Box<dyn core::error::Error>> { Ok(decoded(document.replace("<version>", ENGINE).as_bytes())?) }

/// A document whose `apps` is this list, decoded.
fn with_apps(apps: &str) -> Result<Document, DocumentError> { decoded(format!(r#"{{"schema":"{ENGINE}","backend":"studio","apps":{apps}}}"#).as_bytes()) }

/// The path of the field a document of these `apps` is refused at, or what it decoded into.
fn fault(apps: &str) -> Result<Document, String> {
    with_apps(apps).map_err(|error| match error {
        DocumentError::Shape(source) => source.path().to_string(),
        DocumentError::Rules(refusals) => format!("no field, and rules across fields: {refusals:?}"),
    })
}

/// One app `portfolio` on a bare node source, with these fields after its source.
fn portfolio(fields: &str) -> String { format!(r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},{fields}}}]"#) }

/// The source of each app of a document whose one app states this source.
fn stated_sources(source: &str) -> Result<Vec<Source>, String> {
    fault(&format!(r#"[{{"id":"app:portfolio","source":{source}}}]"#)).map(|document| document.apps.into_iter().map(|app| app.source).collect())
}

/// The requests of a document whose one app states these `needs`.
fn stated_requests(needs: &str) -> Result<Vec<Request>, String> {
    fault(&portfolio(&format!(r#""needs":{needs}"#))).map(|document| document.apps.into_iter().flat_map(|app| app.needs.into_values()).collect())
}

/// The settings of a document whose one app states these `settings`.
fn stated_settings(settings: &str) -> Result<Vec<Setting>, String> {
    fault(&portfolio(&format!(r#""settings":{settings}"#))).map(|document| document.apps.into_iter().flat_map(|app| app.settings.into_values()).collect())
}

/// The process rows of a document whose one app states these `processes`.
fn stated_processes(processes: &str) -> Result<Vec<Process>, String> {
    fault(&portfolio(&format!(r#""processes":{processes}"#))).map(|document| document.apps.into_iter().flat_map(|app| app.processes.into_values()).collect())
}

/// Each rule across fields a document of these `apps` breaks, or `None` when it breaks none.
fn broken(apps: &str) -> Result<Option<NEVec<Refusal>>, Box<dyn core::error::Error>> {
    match with_apps(apps) {
        Ok(_) => Ok(None),
        Err(DocumentError::Rules(refusals)) => Ok(Some(refusals)),
        Err(DocumentError::Shape(source)) => Err(source.into()),
    }
}

/// A process row that states nothing, for rows to state one field over.
const PROCESS: Process = Process { entry: None, port: None, replicas: None, keep: Keep { start: None, restart: None, attempts: Attempts::Unlimited, ready: None, stop: Stop { signal: None, .. } } };

/// `portfolio`'s key `key`, as a refusal names it.
fn owner(key: &str) -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: Key::try_new(key)? })) }

// --- [GOLDEN]

#[test]
fn app_of_identity_and_source_alone_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
        local: None,
        apps: vec![App {
            id: Id { name: Name::try_new("portfolio")? },
            source: Source::Base(Base::Node(Package { folder: "./apps/portfolio".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() })),
            needs: BTreeMap::new(),
            settings: BTreeMap::new(),
            processes: BTreeMap::new(),
        }],
    };
    assert_eq!(golden(include_str!("../ahead/app/fixtures/app/document.json"))?, want, "rule [08] of `SHAPE.md` section 02: identity and source alone");
    Ok(())
}

#[test]
fn app_with_every_field_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
        local: None,
        apps: vec![App {
            id: Id { name: Name::try_new("portfolio")? },
            source: Source::Base(Base::Node(Package {
                folder: "./apps/portfolio".to_owned(),
                build: Some(nev!["pnpm".to_owned(), "run".to_owned(), "bundle".to_owned()]),
                cache: vec![".cache".to_owned()],
                env: BTreeMap::from([("API_URL".to_owned(), Key::try_new("apiUrl")?)]),
            })),
            needs: BTreeMap::from([
                (
                    Key::try_new("db")?,
                    Request::Postgres(Postgres { extensions: vec!["vector".to_owned()], structure: Some(Structure { folder: "./sql".to_owned(), allow: vec!["<hazard>".to_owned()] }) }),
                ),
                (Key::try_new("files")?, Request::Bucket),
                (Key::try_new("cache")?, Request::Cache),
                (Key::try_new("events")?, Request::Stream),
                (Key::try_new("jobs")?, Request::Queue),
                (Key::try_new("uploads")?, Request::Shared(Queue { name: Name::try_new("uploads")? })),
            ]),
            settings: BTreeMap::from([
                (Key::try_new("apiUrl")?, Setting::Plain("<url>".to_owned())),
                (Key::try_new("logLevel")?, Setting::Plain("info".to_owned())),
                (Key::try_new("stripeKey")?, Setting::Secret),
            ]),
            processes: BTreeMap::from([
                (
                    Name::try_new("web")?,
                    Process {
                        entry: Some("dist/server.js".to_owned()),
                        port: NonZero::new(3000),
                        replicas: NonZero::new(2),
                        keep: Keep {
                            start: Some(Start::Manual),
                            restart: Some(Restart::OnFailure),
                            attempts: Attempts::Count(const { NonZero::new(3).unwrap() }),
                            ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(3000), path: HttpPath::try_new("/health")? }, within: Some(Duration::try_from(30.seconds())?) })),
                            stop: Stop { signal: Some(Signal::Int), within: Duration::try_from(20.seconds())? },
                        },
                    },
                ),
                (Name::try_new("work")?, Process { entry: Some("dist/work.js".to_owned()), replicas: NonZero::new(2), ..PROCESS }),
            ]),
        }],
    };
    assert_eq!(golden(include_str!("../ahead/app/fixtures/portfolio/document.json"))?, want, "the sketch of `SHAPE.md` section 03.3, every field stated");
    Ok(())
}

#[test]
fn app_of_every_other_source_with_every_field_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let app = |name: &str, source: Source, setting: Option<(&str, &str)>| -> Result<App, Refusal> {
        Ok(App {
            id: Id { name: Name::try_new(name)? },
            source,
            needs: BTreeMap::new(),
            settings: setting.into_iter().map(|(key, default)| Key::try_new(key).map(|key| (key, Setting::Plain(default.to_owned())))).collect::<Result<_, _>>()?,
            processes: BTreeMap::new(),
        })
    };
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
        local: None,
        apps: vec![
            app(
                "ingest",
                Source::Base(Base::Python(Package {
                    folder: "./apps/ingest".to_owned(),
                    build: Some(nev!["uv".to_owned(), "run".to_owned(), "compile".to_owned()]),
                    cache: vec![".cache/compile".to_owned()],
                    env: BTreeMap::from([("INGEST_MODE".to_owned(), Key::try_new("mode")?)]),
                })),
                Some(("mode", "batch")),
            )?,
            app(
                "api",
                Source::Base(Base::Dotnet(Dotnet {
                    project: "./apps/api/Api.csproj".to_owned(),
                    build: Some(nev!["dotnet".to_owned(), "publish".to_owned(), "-c".to_owned(), "Release".to_owned()]),
                    cache: vec!["obj".to_owned()],
                    env: BTreeMap::from([("API_NAME".to_owned(), Key::try_new("name")?)]),
                })),
                Some(("name", "api")),
            )?,
            app(
                "tiler",
                Source::Base(Base::Rust(Crate {
                    folder: "./apps/tiler".to_owned(),
                    bin: Some("tiler".to_owned()),
                    build: Some(nev!["cargo".to_owned(), "build".to_owned(), "--release".to_owned(), "--bin".to_owned(), "tiler".to_owned()]),
                    cache: vec!["target".to_owned()],
                    env: BTreeMap::from([("TILE_SIZE".to_owned(), Key::try_new("tileSize")?)]),
                })),
                Some(("tileSize", "512")),
            )?,
            app(
                "docs",
                Source::Files(Files {
                    folder: "dist".to_owned(),
                    from: Some(Base::Node(Package {
                        folder: "./apps/docs".to_owned(),
                        build: Some(nev!["pnpm".to_owned(), "run".to_owned(), "docs".to_owned()]),
                        cache: vec![".astro".to_owned()],
                        env: BTreeMap::from([("SITE_URL".to_owned(), Key::try_new("siteUrl")?)]),
                    })),
                }),
                Some(("siteUrl", "<url>")),
            )?,
            app("legacy", Source::Image(Image { reference: Reference::try_new("<registry>/legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")? }), None)?,
        ],
    };
    assert_eq!(golden(include_str!("../ahead/app/fixtures/sources/document.json"))?, want, "the source values of `SHAPE.md` section 03.3, in the forms of decision [103]");
    Ok(())
}

// --- [ACCEPTED]

#[rstest]
#[case::node_with_no_cache_folder(
    r#"{"node":{"folder":"./apps/portfolio","cache":[]}}"#,
    Source::Base(Base::Node(Package { folder: "./apps/portfolio".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() }))
)]
#[case::node_with_no_variable(
    r#"{"node":{"folder":"./apps/portfolio","env":{}}}"#,
    Source::Base(Base::Node(Package { folder: "./apps/portfolio".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() }))
)]
#[case::build_of_one_word(
    r#"{"node":{"folder":"./apps/portfolio","build":["make"]}}"#,
    Source::Base(Base::Node(Package { folder: "./apps/portfolio".to_owned(), build: Some(nev!["make".to_owned()]), cache: Vec::new(), env: BTreeMap::new() }))
)]
#[case::python(r#"{"python":{"folder":"./apps/ingest"}}"#, Source::Base(Base::Python(Package { folder: "./apps/ingest".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() })))]
#[case::dotnet(
    r#"{"dotnet":{"project":"./apps/api/Api.csproj"}}"#,
    Source::Base(Base::Dotnet(Dotnet { project: "./apps/api/Api.csproj".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() }))
)]
#[case::rust_naming_no_binary(
    r#"{"rust":{"folder":"./apps/tiler"}}"#,
    Source::Base(Base::Rust(Crate { folder: "./apps/tiler".to_owned(), bin: None, build: None, cache: Vec::new(), env: BTreeMap::new() }))
)]
#[case::rust_naming_its_binary(
    r#"{"rust":{"folder":"./apps/tiler","bin":"tiler"}}"#,
    Source::Base(Base::Rust(Crate { folder: "./apps/tiler".to_owned(), bin: Some("tiler".to_owned()), build: None, cache: Vec::new(), env: BTreeMap::new() }))
)]
#[case::files(r#"{"files":{"folder":"./apps/docs/public"}}"#, Source::Files(Files { folder: "./apps/docs/public".to_owned(), from: None }))]
#[case::files_from_node(
    r#"{"files":{"folder":"dist","from":{"node":{"folder":"./apps/docs"}}}}"#,
    Source::Files(Files { folder: "dist".to_owned(), from: Some(Base::Node(Package { folder: "./apps/docs".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() })) })
)]
#[case::files_from_python(
    r#"{"files":{"folder":"site","from":{"python":{"folder":"./apps/docs"}}}}"#,
    Source::Files(Files { folder: "site".to_owned(), from: Some(Base::Python(Package { folder: "./apps/docs".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() })) })
)]
#[case::files_from_dotnet(
    r#"{"files":{"folder":"wwwroot","from":{"dotnet":{"project":"./apps/docs/Docs.csproj"}}}}"#,
    Source::Files(Files { folder: "wwwroot".to_owned(), from: Some(Base::Dotnet(Dotnet { project: "./apps/docs/Docs.csproj".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() })) })
)]
#[case::files_from_rust(
    r#"{"files":{"folder":"pkg","from":{"rust":{"folder":"./apps/docs","bin":"docs"}}}}"#,
    Source::Files(Files {
        folder: "pkg".to_owned(),
        from: Some(Base::Rust(Crate { folder: "./apps/docs".to_owned(), bin: Some("docs".to_owned()), build: None, cache: Vec::new(), env: BTreeMap::new() })),
    })
)]
fn stated_source_decodes_as_written(#[case] source: &str, #[case] want: Source) {
    assert_eq!(stated_sources(source), Ok(vec![want]), "source: {source}");
}

#[test]
fn image_by_digest_decodes_as_written() -> Result<(), String> {
    let reference = format!("<registry>/legacy@sha256:{DIGEST}");
    let sources = stated_sources(&format!(r#"{{"image":{{"reference":"{reference}"}}}}"#))?;
    let got = sources.iter().map(|source| match source {
        Source::Image(Image { reference: decoded }) => Some(decoded.as_ref()),
        Source::Base(_) | Source::Files(_) => None,
    });
    assert_eq!(got.collect::<Vec<_>>(), vec![Some(reference.as_str())], "`SHAPE.md` section 03.3: an image by digest, its reference as written");
    Ok(())
}

#[rstest]
#[case::bare_name("legacy@sha256:")]
#[case::registry_and_path("registry.example:5000/team/legacy@sha256:")]
#[case::tag_beside_the_digest("legacy:1.4@sha256:")]
fn reference_holding_a_digest_is_kept_unchanged(#[case] name: &str) -> Result<(), Refusal> {
    let reference = format!("{name}{DIGEST}");
    assert_eq!(Reference::try_new(reference.as_str())?.as_ref(), reference, "decision: a name, then `@sha256:` and 64 lowercase hexadecimal digits");
    Ok(())
}

#[rstest]
#[case::tag_alone("legacy:1.4")]
#[case::name_alone("legacy")]
#[case::empty("")]
#[case::digest_without_name("@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
#[case::digest_one_digit_short("legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a0")]
#[case::digest_one_digit_long("legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a080")]
#[case::digest_in_capitals("legacy@sha256:9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08")]
#[case::digit_outside_hexadecimal("legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a0g")]
#[case::another_algorithm("legacy@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
#[case::placeholder_digest("legacy@sha256:<digest>")]
#[case::marker_in_capitals("legacy@SHA256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
#[case::name_of_a_space(" @sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
#[case::name_holding_a_tab("leg\tacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
#[case::name_holding_an_at_sign("legacy@1.4@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
fn reference_outside_the_rule_is_refused_as_written(#[case] reference: &str) {
    assert_eq!(Reference::try_new(reference).map(|_| ()), Err(Refusal::Value { rule: Rule::Reference, found: reference.to_owned() }), "reference: {reference:?}");
}

#[test]
fn image_without_a_digest_is_refused_at_its_reference() {
    assert_eq!(stated_sources(r#"{"image":{"reference":"legacy:1.4"}}"#).map(|_| ()), Err("apps[0].source.image.reference".to_owned()), "decision: an image is named by digest");
}

#[test]
fn empty_apps_decodes_as_apps_left_out() -> Result<(), DocumentError> {
    let left_out = decoded(format!(r#"{{"schema":"{ENGINE}","backend":"studio"}}"#).as_bytes())?;
    assert_eq!(with_apps("[]")?, left_out, "decision: `\"apps\": []` equals `apps` left out");
    assert_eq!(left_out.apps, Vec::new(), "no app");
    Ok(())
}

#[rstest]
#[case::needs(r#"{"db":"cache","db":"bucket"}"#, "{}", "{}", "apps[0].needs")]
#[case::settings("{}", r#"{"logLevel":{"setting":"info"},"logLevel":"secret"}"#, "{}", "apps[0].settings")]
#[case::processes("{}", "{}", r#"{"web":{"port":3000},"web":{}}"#, "apps[0].processes")]
fn key_repeated_in_one_map_of_an_app_is_refused_at_that_map(#[case] needs: &str, #[case] settings: &str, #[case] processes: &str, #[case] path: &str) {
    let apps = portfolio(&format!(r#""needs":{needs},"settings":{settings},"processes":{processes}"#));
    assert_eq!(fault(&apps).map(|_| ()), Err(path.to_owned()), "decision: a map refuses a repeated key, where serde keeps the last: {apps}");
}

#[rstest]
#[case::of_node(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl","API_URL":"siteUrl"}}}"#, "apps[0].source.node.env")]
#[case::of_dotnet(r#"{"dotnet":{"project":"./apps/api/Api.csproj","env":{"API_URL":"apiUrl","API_URL":"siteUrl"}}}"#, "apps[0].source.dotnet.env")]
#[case::of_rust(r#"{"rust":{"folder":"./apps/tiler","env":{"API_URL":"apiUrl","API_URL":"siteUrl"}}}"#, "apps[0].source.rust.env")]
#[case::of_the_base_files_builds_from(r#"{"files":{"folder":"dist","from":{"python":{"folder":"./apps/docs","env":{"A":"apiUrl","A":"siteUrl"}}}}}"#, "apps[0].source.files.from.python.env")]
fn variable_repeated_in_a_builds_env_is_refused_at_that_env(#[case] source: &str, #[case] path: &str) {
    assert_eq!(stated_sources(source).map(|_| ()), Err(path.to_owned()), "decision: `env` refuses a repeated variable: {source}");
}

#[rstest]
#[case::postgres_stating_nothing(r#"{"postgres":{}}"#, Request::Postgres(Postgres { extensions: Vec::new(), structure: None }))]
#[case::postgres_with_no_extension(r#"{"postgres":{"extensions":[]}}"#, Request::Postgres(Postgres { extensions: Vec::new(), structure: None }))]
#[case::postgres_with_extensions(
    r#"{"postgres":{"extensions":["vector","postgis"]}}"#,
    Request::Postgres(Postgres { extensions: vec!["vector".to_owned(), "postgis".to_owned()], structure: None })
)]
#[case::structure_as_a_folder(
    r#"{"postgres":{"structure":"./sql"}}"#,
    Request::Postgres(Postgres { extensions: Vec::new(), structure: Some(Structure { folder: "./sql".to_owned(), allow: Vec::new() }) })
)]
#[case::structure_of_its_folder_field_alone(
    r#"{"postgres":{"structure":{"folder":"./sql"}}}"#,
    Request::Postgres(Postgres { extensions: Vec::new(), structure: Some(Structure { folder: "./sql".to_owned(), allow: Vec::new() }) })
)]
#[case::structure_allowing_hazards(
    r#"{"postgres":{"structure":{"folder":"./sql","allow":["<hazard>","<other>"]}}}"#,
    Request::Postgres(Postgres { extensions: Vec::new(), structure: Some(Structure { folder: "./sql".to_owned(), allow: vec!["<hazard>".to_owned(), "<other>".to_owned()] }) })
)]
#[case::bucket(r#""bucket""#, Request::Bucket)]
#[case::cache(r#""cache""#, Request::Cache)]
#[case::stream(r#""stream""#, Request::Stream)]
#[case::private_queue(r#""queue""#, Request::Queue)]
fn stated_request_decodes_as_written(#[case] request: &str, #[case] want: Request) {
    assert_eq!(stated_requests(&format!(r#"{{"db":{request}}}"#)), Ok(vec![want]), "request: {request}");
}

#[test]
fn shared_queue_decodes_with_its_name() -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(
        stated_requests(r#"{"inbox":{"queue":{"name":"uploads"}}}"#)?,
        vec![Request::Shared(Queue { name: Name::try_new("uploads")? })],
        "decision [100]: a request states a name where it is shared"
    );
    Ok(())
}

#[rstest]
#[case::plain(r#"{"setting":"info"}"#, Setting::Plain("info".to_owned()))]
#[case::plain_of_empty_text(r#"{"setting":""}"#, Setting::Plain(String::new()))]
#[case::secret(r#""secret""#, Setting::Secret)]
fn stated_setting_decodes_as_written(#[case] setting: &str, #[case] want: Setting) {
    assert_eq!(stated_settings(&format!(r#"{{"logLevel":{setting}}}"#)), Ok(vec![want]), "setting: {setting}");
}

#[rstest]
#[case::stating_nothing("{}", PROCESS)]
#[case::entry(r#"{"entry":"dist/server.js"}"#, Process { entry: Some("dist/server.js".to_owned()), ..PROCESS })]
#[case::lowest_port(r#"{"port":1}"#, Process { port: NonZero::new(1), ..PROCESS })]
#[case::highest_port(r#"{"port":65535}"#, Process { port: NonZero::new(65_535), ..PROCESS })]
#[case::one_replica(r#"{"replicas":1}"#, Process { replicas: NonZero::new(1), ..PROCESS })]
#[case::three_replicas(r#"{"replicas":3}"#, Process { replicas: NonZero::new(3), ..PROCESS })]
#[case::kept(r#"{"keep":{"restart":"never"}}"#, Process { keep: Keep { restart: Some(Restart::Never), ..PROCESS.keep }, ..PROCESS })]
fn stated_process_decodes_as_written(#[case] process: &str, #[case] want: Process) {
    assert_eq!(stated_processes(&format!(r#"{{"web":{process}}}"#)), Ok(vec![want]), "process: {process}");
}

#[test]
fn process_named_under_the_name_rule_is_kept_by_its_name() -> Result<(), Box<dyn core::error::Error>> {
    let names = fault(&portfolio(r#""processes":{"work-2":{}}"#))?.apps.into_iter().flat_map(|app| app.processes.into_keys()).collect::<Vec<_>>();
    assert_eq!(names, vec![Name::try_new("work-2")?], "decision [104]: a key of `processes` is a name");
    Ok(())
}

#[rstest]
#[case::one_letter("a")]
#[case::one_capital("Z")]
#[case::lower_camel("logLevel")]
#[case::upper_camel("LogLevel")]
#[case::digits_after_a_letter("db2")]
fn key_of_a_letter_then_letters_and_digits_is_kept_unchanged(#[case] key: &str) -> Result<(), Refusal> {
    assert_eq!(Key::try_new(key)?.as_ref(), key, "decision [104]: a letter, then letters and digits");
    Ok(())
}

#[test]
fn key_of_a_thousand_and_one_characters_is_kept_unchanged() -> Result<(), Refusal> {
    let key = format!("k{}", "a1".repeat(500));
    assert_eq!(Key::try_new(key.as_str())?.as_ref(), key, "decision: a key has no length limit");
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::leading_digit("2db")]
#[case::leading_underscore("_db")]
#[case::underscore_inside("log_level")]
#[case::hyphen_inside("log-level")]
#[case::space_inside("log level")]
#[case::dot_inside("db.url")]
#[case::space_before(" db")]
#[case::space_after("db ")]
#[case::tab_inside("db\tUrl")]
#[case::line_feed_inside("db\nUrl")]
#[case::delete_inside("db\u{7f}Url")]
fn key_outside_the_rule_is_refused_as_written(#[case] key: &str) {
    assert_eq!(Key::try_new(key).map(|_| ()), Err(Refusal::Value { rule: Rule::Key, found: key.to_owned() }), "key: {key:?}");
}

#[test]
fn identity_of_an_app_reads_its_kind_and_name() -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!("app:portfolio".parse::<Id<{ Kind::App }>>()?.name.as_ref(), "portfolio", "decision [100]: `app:` and the app's name, as written");
    Ok(())
}

#[rstest]
#[case::of_a_container("container:portfolio")]
#[case::without_its_kind("portfolio")]
#[case::with_its_kind_capitalized("App:portfolio")]
#[case::with_another_separator("app.portfolio")]
fn identity_of_another_kind_or_none_is_refused_as_written(#[case] id: &str) {
    assert_eq!(id.parse::<Id<{ Kind::App }>>().map(|_| ()), Err(Refusal::Value { rule: Rule::Identity(Kind::App), found: id.to_owned() }), "id: {id}");
}

// --- [REFUSED]

#[rstest]
#[case::apps_as_a_map(r#"{"portfolio":{"source":{"node":{"folder":"./apps/portfolio"}}}}"#, "apps")]
#[case::app_without_identity(r#"[{"source":{"node":{"folder":"./apps/portfolio"}}}]"#, "apps[0]")]
#[case::app_without_source(r#"[{"id":"app:portfolio"}]"#, "apps[0]")]
#[case::app_with_a_containers_identity(r#"[{"id":"container:portfolio","source":{"node":{"folder":"./apps/portfolio"}}}]"#, "apps[0].id")]
#[case::identity_without_its_kind(r#"[{"id":"portfolio","source":{"node":{"folder":"./apps/portfolio"}}}]"#, "apps[0].id")]
#[case::identity_with_a_refused_name(r#"[{"id":"app:Portfolio","source":{"node":{"folder":"./apps/portfolio"}}}]"#, "apps[0].id")]
#[case::identity_with_no_name(r#"[{"id":"app:","source":{"node":{"folder":"./apps/portfolio"}}}]"#, "apps[0].id")]
#[case::app_naming_a_machine(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"machine":"machine:web"}]"#, "apps[0].machine")]
#[case::second_app_at_its_index(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}}},{"id":"app:docs","source":{}}]"#, "apps[1].source")]
#[case::app_as_a_list(r#"[["app:portfolio",{"node":{"folder":"./apps/portfolio"}},{},{},{}]]"#, "apps[0]")]
fn refused_app_is_named_by_its_path(#[case] apps: &str, #[case] path: &str) {
    assert_eq!(fault(apps).map(|_| ()), Err(path.to_owned()), "apps: {apps}");
}

#[rstest]
#[case::no_form("{}", "apps[0].source")]
#[case::form_outside_its_words(r#"{"java":{"folder":"./apps/portfolio"}}"#, "apps[0].source")]
#[case::form_in_capitals(r#"{"Node":{"folder":"./apps/portfolio"}}"#, "apps[0].source")]
#[case::form_as_a_bare_word(r#""node""#, "apps[0].source")]
#[case::form_as_a_number("0", "apps[0].source")]
#[case::two_forms(r#"{"node":{"folder":"./apps/portfolio"},"python":{"folder":"./apps/portfolio"}}"#, "apps[0].source")]
#[case::node_without_folder(r#"{"node":{}}"#, "apps[0].source.node")]
#[case::python_without_folder(r#"{"python":{"build":["make"]}}"#, "apps[0].source.python")]
#[case::dotnet_without_project(r#"{"dotnet":{}}"#, "apps[0].source.dotnet")]
#[case::dotnet_naming_a_folder(r#"{"dotnet":{"project":"./apps/api/Api.csproj","folder":"./apps/api"}}"#, "apps[0].source.dotnet.folder")]
#[case::rust_without_folder(r#"{"rust":{"bin":"tiler"}}"#, "apps[0].source.rust")]
#[case::install_of_rust(r#"{"rust":{"folder":"./apps/tiler","install":["cargo","fetch"]}}"#, "apps[0].source.rust.install")]
#[case::build_of_dotnet_of_no_word(r#"{"dotnet":{"project":"./apps/api/Api.csproj","build":[]}}"#, "apps[0].source.dotnet.build")]
#[case::build_of_rust_of_no_word(r#"{"rust":{"folder":"./apps/tiler","build":[]}}"#, "apps[0].source.rust.build")]
#[case::build_of_dotnet_as_one_text(r#"{"dotnet":{"project":"./apps/api/Api.csproj","build":"dotnet publish"}}"#, "apps[0].source.dotnet.build")]
#[case::build_of_rust_as_one_text(r#"{"rust":{"folder":"./apps/tiler","build":"cargo build"}}"#, "apps[0].source.rust.build")]
#[case::variable_of_dotnet_naming_no_key(r#"{"dotnet":{"project":"./apps/api/Api.csproj","env":{"API_URL":"api-url"}}}"#, "apps[0].source.dotnet.env.API_URL")]
#[case::variable_of_rust_naming_no_key(r#"{"rust":{"folder":"./apps/tiler","env":{"API_URL":"api-url"}}}"#, "apps[0].source.rust.env.API_URL")]
#[case::node_as_a_list(r#"{"node":["./apps/portfolio",null,[],{}]}"#, "apps[0].source.node")]
#[case::python_as_a_list(r#"{"python":["./apps/ingest",null,[],{}]}"#, "apps[0].source.python")]
#[case::dotnet_as_a_list(r#"{"dotnet":["./apps/api/Api.csproj",null,[],{}]}"#, "apps[0].source.dotnet")]
#[case::rust_as_a_list(r#"{"rust":["./apps/tiler",null,null,[],{}]}"#, "apps[0].source.rust")]
#[case::files_as_a_list(r#"{"files":["dist",null]}"#, "apps[0].source.files")]
#[case::image_as_a_list(r#"{"image":["legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"]}"#, "apps[0].source.image")]
#[case::base_files_builds_from_as_a_list(r#"{"files":{"folder":"dist","from":{"node":["./apps/docs",null,[],{}]}}}"#, "apps[0].source.files.from.node")]
#[case::files_without_folder(r#"{"files":{"from":{"node":{"folder":"./apps/docs"}}}}"#, "apps[0].source.files")]
#[case::image_without_reference(r#"{"image":{}}"#, "apps[0].source.image")]
#[case::binary_of_node(r#"{"node":{"folder":"./apps/portfolio","bin":"portfolio"}}"#, "apps[0].source.node.bin")]
#[case::binary_of_python(r#"{"python":{"folder":"./apps/ingest","bin":"ingest"}}"#, "apps[0].source.python.bin")]
#[case::binary_of_dotnet(r#"{"dotnet":{"project":"./apps/api/Api.csproj","bin":"api"}}"#, "apps[0].source.dotnet.bin")]
#[case::install_setting(r#"{"node":{"folder":"./apps/portfolio","install":["pnpm","install"]}}"#, "apps[0].source.node.install")]
#[case::build_of_no_word(r#"{"node":{"folder":"./apps/portfolio","build":[]}}"#, "apps[0].source.node.build")]
#[case::build_as_one_text(r#"{"node":{"folder":"./apps/portfolio","build":"pnpm run bundle"}}"#, "apps[0].source.node.build")]
#[case::cache_as_one_text(r#"{"node":{"folder":"./apps/portfolio","cache":".cache"}}"#, "apps[0].source.node.cache")]
#[case::variable_naming_no_key(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"api-url"}}}"#, "apps[0].source.node.env.API_URL")]
#[case::variable_holding_a_setting(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":{"setting":"<url>"}}}}"#, "apps[0].source.node.env.API_URL")]
#[case::build_of_files(r#"{"files":{"folder":"dist","build":["make"]}}"#, "apps[0].source.files.build")]
#[case::variables_of_files(r#"{"files":{"folder":"dist","env":{}}}"#, "apps[0].source.files.env")]
#[case::cache_of_image(r#"{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08","cache":[".cache"]}}"#, "apps[0].source.image.cache")]
#[case::folder_of_image(r#"{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08","folder":"./apps/legacy"}}"#, "apps[0].source.image.folder")]
#[case::files_from_files(r#"{"files":{"folder":"dist","from":{"files":{"folder":"public"}}}}"#, "apps[0].source.files.from")]
#[case::files_from_image(r#"{"files":{"folder":"dist","from":{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}}}"#, "apps[0].source.files.from")]
#[case::files_from_node_without_folder(r#"{"files":{"folder":"dist","from":{"node":{}}}}"#, "apps[0].source.files.from.node")]
#[case::variable_of_the_base_it_builds_from_naming_no_key(
    r#"{"files":{"folder":"dist","from":{"node":{"folder":"./apps/docs","env":{"SITE_URL":"site_url"}}}}}"#,
    "apps[0].source.files.from.node.env.SITE_URL"
)]
fn refused_source_is_named_by_its_path(#[case] source: &str, #[case] path: &str) {
    assert_eq!(stated_sources(source).map(|_| ()), Err(path.to_owned()), "source: {source}");
}

#[rstest]
#[case::needs_as_a_list(r#"["bucket"]"#, "apps[0].needs")]
#[case::request_outside_its_words(r#"{"db":"database"}"#, "apps[0].needs.db")]
#[case::request_in_capitals(r#"{"db":"Cache"}"#, "apps[0].needs.db")]
#[case::request_of_a_boolean(r#"{"db":true}"#, "apps[0].needs.db")]
#[case::part_outside_its_words(r#"{"db":{"database":{}}}"#, "apps[0].needs.db")]
#[case::cache_holding_fields(r#"{"db":{"cache":{}}}"#, "apps[0].needs.db")]
#[case::stream_holding_fields(r#"{"db":{"stream":{}}}"#, "apps[0].needs.db")]
#[case::postgres_as_a_list(r#"{"db":{"postgres":[[],null]}}"#, "apps[0].needs.db.postgres")]
#[case::shared_queue_as_a_list(r#"{"uploads":{"queue":["uploads"]}}"#, "apps[0].needs.uploads.queue")]
#[case::shared_queue_with_a_field_it_does_not_hold(r#"{"uploads":{"queue":{"name":"uploads","port":5432}}}"#, "apps[0].needs.uploads.queue.port")]
#[case::key_with_a_hyphen(r#"{"db-main":{"postgres":{}}}"#, "apps[0].needs.db-main")]
#[case::key_with_a_leading_digit(r#"{"2db":"cache"}"#, "apps[0].needs.2db")]
#[case::extensions_as_one_text(r#"{"db":{"postgres":{"extensions":"vector"}}}"#, "apps[0].needs.db.postgres.extensions")]
#[case::structure_without_folder(r#"{"db":{"postgres":{"structure":{"allow":["<hazard>"]}}}}"#, "apps[0].needs.db.postgres.structure")]
#[case::allow_as_one_text(r#"{"db":{"postgres":{"structure":{"folder":"./sql","allow":"<hazard>"}}}}"#, "apps[0].needs.db.postgres.structure.allow")]
#[case::structure_with_a_field_it_does_not_hold(r#"{"db":{"postgres":{"structure":{"folder":"./sql","hazards":[]}}}}"#, "apps[0].needs.db.postgres.structure.hazards")]
#[case::request_with_an_identity(r#"{"db":{"postgres":{"id":"portfolio.db"}}}"#, "apps[0].needs.db.postgres.id")]
#[case::request_with_a_major(r#"{"db":{"postgres":{"major":19}}}"#, "apps[0].needs.db.postgres.major")]
#[case::request_with_a_port(r#"{"db":{"postgres":{"port":5432}}}"#, "apps[0].needs.db.postgres.port")]
#[case::shared_queue_with_a_refused_name(r#"{"uploads":{"queue":{"name":"Uploads"}}}"#, "apps[0].needs.uploads.queue.name")]
#[case::postgres_as_a_bare_word(r#"{"db":"postgres"}"#, "apps[0].needs.db")]
#[case::bucket_holding_fields(r#"{"files":{"bucket":{}}}"#, "apps[0].needs.files")]
#[case::queue_holding_no_name(r#"{"jobs":{"queue":{}}}"#, "apps[0].needs.jobs.queue")]
#[case::two_parts_under_one_key(r#"{"db":{"postgres":{},"queue":{"name":"jobs"}}}"#, "apps[0].needs.db")]
#[case::no_part_under_a_key(r#"{"db":{}}"#, "apps[0].needs.db")]
fn refused_request_is_named_by_its_path(#[case] needs: &str, #[case] path: &str) {
    assert_eq!(stated_requests(needs).map(|_| ()), Err(path.to_owned()), "needs: {needs}");
}

#[rstest]
#[case::default_without_its_word(r#"{"logLevel":"info"}"#, "apps[0].settings.logLevel")]
#[case::setting_outside_its_words(r#"{"logLevel":{"value":"info"}}"#, "apps[0].settings.logLevel")]
#[case::setting_without_default(r#"{"logLevel":"setting"}"#, "apps[0].settings.logLevel")]
#[case::secret_in_capitals(r#"{"logLevel":"Secret"}"#, "apps[0].settings.logLevel")]
#[case::secret_holding_a_value(r#"{"logLevel":{"secret":null}}"#, "apps[0].settings.logLevel")]
#[case::default_of_a_number(r#"{"logLevel":{"setting":3}}"#, "apps[0].settings.logLevel.setting")]
#[case::default_of_null(r#"{"logLevel":{"setting":null}}"#, "apps[0].settings.logLevel.setting")]
#[case::key_with_an_underscore(r#"{"log_level":{"setting":"info"}}"#, "apps[0].settings.log_level")]
fn refused_setting_is_named_by_its_path(#[case] settings: &str, #[case] path: &str) {
    assert_eq!(stated_settings(settings).map(|_| ()), Err(path.to_owned()), "settings: {settings}");
}

#[rstest]
#[case::port_zero(r#"{"web":{"port":0}}"#, "apps[0].processes.web.port")]
#[case::port_above_the_highest(r#"{"web":{"port":65536}}"#, "apps[0].processes.web.port")]
#[case::negative_port(r#"{"web":{"port":-1}}"#, "apps[0].processes.web.port")]
#[case::fraction_of_a_port(r#"{"web":{"port":3000.5}}"#, "apps[0].processes.web.port")]
#[case::port_as_text(r#"{"web":{"port":"3000"}}"#, "apps[0].processes.web.port")]
#[case::no_replicas(r#"{"work":{"replicas":0}}"#, "apps[0].processes.work.replicas")]
#[case::negative_replicas(r#"{"work":{"replicas":-1}}"#, "apps[0].processes.work.replicas")]
#[case::fraction_of_a_replica(r#"{"work":{"replicas":1.5}}"#, "apps[0].processes.work.replicas")]
#[case::replicas_as_text(r#"{"work":{"replicas":"3"}}"#, "apps[0].processes.work.replicas")]
#[case::process_as_a_list(r#"{"web":[null,3000,1,null]}"#, "apps[0].processes.web")]
#[case::keep_as_a_list(r#"{"web":{"keep":[null,"always",null,null,null]}}"#, "apps[0].processes.web.keep")]
#[case::process_on_a_machine(r#"{"web":{"on":"machine:web"}}"#, "apps[0].processes.web.on")]
#[case::process_with_a_lifetime(r#"{"web":{"lifetime":"stable"}}"#, "apps[0].processes.web.lifetime")]
#[case::keep_outside_its_words(r#"{"web":{"keep":{"restart":"on_failure"}}}"#, "apps[0].processes.web.keep.restart")]
#[case::name_with_a_capital(r#"{"Web":{}}"#, "apps[0].processes.Web")]
#[case::name_in_camel_case(r#"{"logLevel":{}}"#, "apps[0].processes.logLevel")]
#[case::name_with_an_underscore(r#"{"web_1":{}}"#, "apps[0].processes.web_1")]
fn refused_process_is_named_by_its_path(#[case] processes: &str, #[case] path: &str) {
    assert_eq!(stated_processes(processes).map(|_| ()), Err(path.to_owned()), "processes: {processes}");
}

// --- [RULES]

#[test]
fn one_app_identity_declared_twice_is_refused_by_its_kind_and_name() -> Result<(), Box<dyn core::error::Error>> {
    let apps = format!(r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}}}},{{"id":"app:portfolio","source":{{"image":{{"reference":"legacy@sha256:{DIGEST}"}}}}}}]"#);
    let want = Refusal::Repeated { subject: Subject::Thing { kind: Kind::App, name: Name::try_new("portfolio")? }, by: BTreeSet::from([Subject::Backend]) };
    assert_eq!(broken(&apps)?, Some(nev![want]), "apps: {apps}");
    Ok(())
}

#[rstest]
#[case::under_one_key("uploads")]
#[case::under_two_keys("inbox")]
fn one_shared_request_in_two_apps_is_kept_under_each_key(#[case] second: &str) -> Result<(), Box<dyn core::error::Error>> {
    let apps = format!(
        r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"uploads":{{"queue":{{"name":"uploads"}}}}}}}},
            {{"id":"app:resize","source":{{"node":{{"folder":"./apps/resize"}}}},"needs":{{"{second}":{{"queue":{{"name":"uploads"}}}}}}}}]"#
    );
    let uploads = || Name::try_new("uploads").map(|name| Request::Shared(Queue { name }));
    let want = vec![BTreeMap::from([(Key::try_new("uploads")?, uploads()?)]), BTreeMap::from([(Key::try_new(second)?, uploads()?)])];
    let got = with_apps(&apps)?.apps.into_iter().map(|app| app.needs).collect::<Vec<_>>();
    assert_eq!(got, want, "`SHAPE.md` section 03.3: a second app shares a named request by passing that same value: {apps}");
    Ok(())
}

#[rstest]
#[case::setting_and_url_of_a_database(r#"{"db":{"postgres":{}}}"#, r#"{"dbUrl":{"setting":"<url>"}}"#, "ZIRBANA_DB_URL", ["db", "dbUrl"])]
#[case::secret_and_url_of_a_database(r#"{"db":{"postgres":{}}}"#, r#"{"dbUrl":"secret"}"#, "ZIRBANA_DB_URL", ["db", "dbUrl"])]
#[case::setting_and_pooled_url_of_a_database(r#"{"db":{"postgres":{}}}"#, r#"{"dbPoolUrl":{"setting":"<url>"}}"#, "ZIRBANA_DB_POOL_URL", ["db", "dbPoolUrl"])]
#[case::setting_and_name_of_a_queue(r#"{"jobs":"queue"}"#, r#"{"jobsName":{"setting":"jobs"}}"#, "ZIRBANA_JOBS_NAME", ["jobs", "jobsName"])]
#[case::setting_and_url_of_a_shared_queue_by_its_key(r#"{"uploads":{"queue":{"name":"inbox"}}}"#, r#"{"uploadsUrl":{"setting":"<url>"}}"#, "ZIRBANA_UPLOADS_URL", ["uploads", "uploadsUrl"])]
#[case::setting_and_store_of_a_shared_queue(r#"{"uploads":{"queue":{"name":"inbox"}}}"#, r#"{"uploadsStore":{"setting":"postgres"}}"#, "ZIRBANA_UPLOADS_STORE", ["uploads", "uploadsStore"])]
#[case::setting_and_name_of_a_shared_queue(r#"{"uploads":{"queue":{"name":"inbox"}}}"#, r#"{"uploadsName":{"setting":"inbox"}}"#, "ZIRBANA_UPLOADS_NAME", ["uploads", "uploadsName"])]
#[case::setting_and_store_of_a_stream(r#"{"events":"stream"}"#, r#"{"eventsStore":{"setting":"valkey"}}"#, "ZIRBANA_EVENTS_STORE", ["events", "eventsStore"])]
#[case::setting_and_url_of_a_stream(r#"{"events":"stream"}"#, r#"{"eventsUrl":{"setting":"<url>"}}"#, "ZIRBANA_EVENTS_URL", ["events", "eventsUrl"])]
#[case::setting_and_name_of_a_stream(r#"{"events":"stream"}"#, r#"{"eventsName":{"setting":"events"}}"#, "ZIRBANA_EVENTS_NAME", ["events", "eventsName"])]
#[case::setting_and_bucket_of_a_bucket(r#"{"files":"bucket"}"#, r#"{"filesBucket":{"setting":"files"}}"#, "ZIRBANA_FILES_BUCKET", ["files", "filesBucket"])]
#[case::two_settings_apart_by_one_word_boundary("{}", r#"{"logLevel":{"setting":"info"},"LogLevel":{"setting":"warn"}}"#, "ZIRBANA_LOG_LEVEL", ["LogLevel", "logLevel"])]
#[case::pooled_url_of_a_database_and_url_of_a_queue(r#"{"db":{"postgres":{}},"dbPool":"queue"}"#, "{}", "ZIRBANA_DB_POOL_URL", ["db", "dbPool"])]
fn keys_of_one_app_that_yield_one_variable_are_refused_by_it(#[case] needs: &str, #[case] settings: &str, #[case] variable: &str, #[case] keys: [&str; 2]) -> Result<(), Box<dyn core::error::Error>> {
    let apps = portfolio(&format!(r#""needs":{needs},"settings":{settings}"#));
    let by = keys.into_iter().map(owner).collect::<Result<BTreeSet<_>, _>>()?;
    let want = Refusal::Repeated { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable.to_owned() }, by };
    assert_eq!(broken(&apps)?, Some(nev![want]), "apps: {apps}");
    Ok(())
}

#[rstest]
#[case::name_a_database_does_not_give(r#"{"db":{"postgres":{}}}"#, r#"{"dbName":{"setting":"main"}}"#)]
#[case::host_a_stream_does_not_give(r#"{"db":"stream"}"#, r#"{"dbHost":{"setting":"localhost"}}"#)]
#[case::password_a_queue_does_not_give(r#"{"db":"queue"}"#, r#"{"dbPassword":"secret"}"#)]
#[case::pool_without_its_url(r#"{"db":{"postgres":{}}}"#, r#"{"dbPool":{"setting":"8"}}"#)]
#[case::shared_queue_whose_name_is_not_its_key(r#"{"inbox":{"queue":{"name":"uploads"}}}"#, r#"{"uploadsUrl":{"setting":"<url>"}}"#)]
#[case::need_and_setting_apart_by_case(r#"{"db":{"postgres":{}}}"#, r#"{"Db":{"setting":"main"}}"#)]
fn keys_of_one_app_that_yield_distinct_variables_are_kept(#[case] needs: &str, #[case] settings: &str) -> Result<(), Box<dyn core::error::Error>> {
    let apps = portfolio(&format!(r#""needs":{needs},"settings":{settings}"#));
    assert_eq!(broken(&apps)?, None, "apps: {apps}");
    Ok(())
}

#[rstest]
#[case::database_and_setting(r#"{"db":{"postgres":{}}}"#, r#"{"db":{"setting":"main"}}"#, "db")]
#[case::queue_and_secret(r#"{"jobs":"queue","files":"bucket"}"#, r#"{"jobs":"secret","logLevel":{"setting":"info"}}"#, "jobs")]
fn key_under_both_needs_and_settings_is_refused_by_app_and_key(#[case] needs: &str, #[case] settings: &str, #[case] key: &str) -> Result<(), Box<dyn core::error::Error>> {
    let apps = portfolio(&format!(r#""needs":{needs},"settings":{settings}"#));
    let want = Refusal::Repeated { subject: owner(key)?, by: BTreeSet::from([Subject::Thing { kind: Kind::App, name: Name::try_new("portfolio")? }]) };
    assert_eq!(broken(&apps)?, Some(nev![want]), "decision: one accessor field holds a need or a setting, never both: {apps}");
    Ok(())
}

#[rstest]
#[case::one_variable("dbUrl")]
#[case::one_key("db")]
fn keys_of_two_apps_that_yield_one_variable_or_share_a_key_are_kept(#[case] setting: &str) -> Result<(), Box<dyn core::error::Error>> {
    let apps = format!(
        r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"db":{{"postgres":{{}}}}}}}},
            {{"id":"app:resize","source":{{"node":{{"folder":"./apps/resize"}}}},"settings":{{"{setting}":{{"setting":"<url>"}}}}}}]"#
    );
    assert_eq!(broken(&apps)?, None, "`DESIGN.md` section 05: the namespace of variables and of accessor fields is one app's: {apps}");
    Ok(())
}

#[test]
fn two_keys_of_one_category_are_refused_for_each_variable_they_share() -> Result<(), Box<dyn core::error::Error>> {
    let apps = portfolio(r#""needs":{"jobs":"queue","Jobs":"queue"}"#);
    let refused = |variable: &str| -> Result<Refusal, Refusal> {
        Ok(Refusal::Repeated { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable.to_owned() }, by: BTreeSet::from([owner("Jobs")?, owner("jobs")?]) })
    };
    let want = [refused("ZIRBANA_JOBS_STORE")?, refused("ZIRBANA_JOBS_URL")?, refused("ZIRBANA_JOBS_NAME")?];
    let got = broken(&apps)?.map_or_default(Vec::from);
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "`DESIGN.md` section 05: a queue gives `STORE`, `URL`, and `NAME`, in any order: got {got:?}");
    Ok(())
}

#[test]
fn every_key_that_yields_one_variable_is_named_in_its_one_refusal() -> Result<(), Box<dyn core::error::Error>> {
    let apps = portfolio(r#""needs":{"db":{"postgres":{}},"dbPool":"queue"},"settings":{"dbPoolUrl":{"setting":"<url>"}}"#);
    let by = BTreeSet::from([owner("db")?, owner("dbPool")?, owner("dbPoolUrl")?]);
    let want = Refusal::Repeated { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: "ZIRBANA_DB_POOL_URL".to_owned() }, by };
    assert_eq!(broken(&apps)?, Some(nev![want]), "apps: {apps}");
    Ok(())
}

#[rstest]
#[case::of_node(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_python(r#"{"python":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_dotnet(r#"{"dotnet":{"project":"./apps/portfolio/Portfolio.csproj","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_rust(r#"{"rust":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_node_files_builds_from(r#"{"files":{"folder":"dist","from":{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
#[case::of_python_files_builds_from(r#"{"files":{"folder":"dist","from":{"python":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
#[case::of_dotnet_files_builds_from(r#"{"files":{"folder":"dist","from":{"dotnet":{"project":"./apps/portfolio/Portfolio.csproj","env":{"API_URL":"apiUrl"}}}}}"#)]
#[case::of_rust_files_builds_from(r#"{"files":{"folder":"dist","from":{"rust":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
fn variable_naming_no_setting_of_its_app_is_refused(#[case] source: &str, #[values("{}", r#"{"ApiUrl":{"setting":"<url>"}}"#)] settings: &str) -> Result<(), Box<dyn core::error::Error>> {
    let apps = format!(r#"[{{"id":"app:portfolio","source":{source},"settings":{settings}}}]"#);
    let (app, name) = (Id { name: Name::try_new("portfolio")? }, Name::try_new("portfolio")?);
    let want = Refusal::Unresolved { subject: Subject::Variable { app, name: "API_URL".to_owned() }, names: owner("apiUrl")?, within: Box::new(Subject::Thing { kind: Kind::App, name }) };
    assert_eq!(broken(&apps)?, Some(nev![want]), "`SHAPE.md` section 03.3: `env` names a setting of that app: {apps}");
    Ok(())
}

#[rstest]
#[case::of_node(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_rust_files_builds_from(r#"{"files":{"folder":"dist","from":{"rust":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
fn variable_naming_a_secret_of_its_app_is_refused(#[case] source: &str) -> Result<(), Box<dyn core::error::Error>> {
    let apps = format!(r#"[{{"id":"app:portfolio","source":{source},"settings":{{"apiUrl":"secret"}}}}]"#);
    let subject = Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: "API_URL".to_owned() };
    let want = Refusal::Unhonored { subject, field: Field::Env(Key::try_new("apiUrl")?), by: By::Secret };
    assert_eq!(broken(&apps)?, Some(nev![want]), "`SHAPE.md` section 03.3: what a build bakes in is public, so `env` names no secret: {apps}");
    Ok(())
}

#[test]
fn variable_naming_a_key_of_needs_is_refused() -> Result<(), Box<dyn core::error::Error>> {
    let apps = r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","env":{"DB":"db"}}},"needs":{"db":{"postgres":{}}}}]"#;
    let want = Refusal::Unresolved {
        subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: "DB".to_owned() },
        names: owner("db")?,
        within: Box::new(Subject::Thing { kind: Kind::App, name: Name::try_new("portfolio")? }),
    };
    assert_eq!(broken(apps)?, Some(nev![want]), "decision: `env` maps to a key of that app's `settings`, and `needs` is no such key: {apps}");
    Ok(())
}

#[test]
fn variable_naming_a_setting_of_another_app_is_refused() -> Result<(), Box<dyn core::error::Error>> {
    let apps = r#"[
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}},
        {"id":"app:api","source":{"node":{"folder":"./apps/api"}},"settings":{"apiUrl":{"setting":"<url>"}}}
    ]"#;
    let want = Refusal::Unresolved {
        subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: "API_URL".to_owned() },
        names: owner("apiUrl")?,
        within: Box::new(Subject::Thing { kind: Kind::App, name: Name::try_new("portfolio")? }),
    };
    assert_eq!(broken(apps)?, Some(nev![want]), "`SHAPE.md` section 03.3: a setting value of that app: {apps}");
    Ok(())
}

#[rstest]
#[case::of_node(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_dotnet(r#"{"dotnet":{"project":"./apps/portfolio/Portfolio.csproj","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_the_base_files_builds_from(r#"{"files":{"folder":"dist","from":{"python":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
fn variable_naming_a_plain_setting_of_its_app_is_kept(#[case] source: &str, #[values("<url>", "")] default: &str) -> Result<(), Box<dyn core::error::Error>> {
    let apps = format!(r#"[{{"id":"app:portfolio","source":{source},"settings":{{"apiUrl":{{"setting":"{default}"}}}}}}]"#);
    assert_eq!(broken(&apps)?, None, "apps: {apps}");
    Ok(())
}

#[test]
fn every_broken_rule_of_every_app_is_reported_together() -> Result<(), Box<dyn core::error::Error>> {
    let apps = r#"[
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/public"}}},
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/manual"}}},
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl","SITE_URL":"siteUrl","STRIPE_KEY":"stripeKey"}}},
         "needs":{"db":{"postgres":{}}},"settings":{"db":{"setting":"main"},"dbUrl":{"setting":"<url>"},"stripeKey":"secret"}},
        {"id":"app:tiler","source":{"rust":{"folder":"./apps/tiler","env":{"TILE_SIZE":"tileSize"}}}}
    ]"#;
    let unset = |app: &str, variable: &str, setting: &str| -> Result<Refusal, Refusal> {
        Ok(Refusal::Unresolved {
            subject: Subject::Variable { app: Id { name: Name::try_new(app)? }, name: variable.to_owned() },
            names: Subject::Owner(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(setting)? }),
            within: Box::new(Subject::Thing { kind: Kind::App, name: Name::try_new(app)? }),
        })
    };
    let portfolio = Id { name: Name::try_new("portfolio")? };
    let want = [
        Refusal::Repeated { subject: Subject::Thing { kind: Kind::App, name: Name::try_new("docs")? }, by: BTreeSet::from([Subject::Backend]) },
        Refusal::Repeated { subject: owner("db")?, by: BTreeSet::from([Subject::Thing { kind: Kind::App, name: portfolio.name.clone() }]) },
        Refusal::Repeated { subject: Subject::Variable { app: portfolio.clone(), name: "ZIRBANA_DB_URL".to_owned() }, by: BTreeSet::from([owner("db")?, owner("dbUrl")?]) },
        unset("portfolio", "API_URL", "apiUrl")?,
        unset("portfolio", "SITE_URL", "siteUrl")?,
        Refusal::Unhonored { subject: Subject::Variable { app: portfolio, name: "STRIPE_KEY".to_owned() }, field: Field::Env(Key::try_new("stripeKey")?), by: By::Secret },
        unset("tiler", "TILE_SIZE", "tileSize")?,
    ];
    let got = broken(apps)?.map_or_default(Vec::from);
    assert!(got.len() == want.len() && want.iter().all(|refusal| got.contains(refusal)), "each rule broken, in any order: got {got:?}");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// Every text of a letter, then letters and digits, is a key, kept as written.
    #[test]
    fn every_letter_then_letters_and_digits_is_a_key(key in "[A-Za-z][A-Za-z0-9]{0,80}") {
        prop_assert_eq!(Key::try_new(key.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(key));
    }

    /// Every text holding one printable ASCII character that is neither a letter nor a digit is refused as written, at its start or after a key's
    /// valid opening, so no other rule refuses it first.
    #[test]
    fn every_text_with_a_mark_or_a_space_is_refused_as_a_key(head in "(?:[A-Za-z][A-Za-z0-9]{0,8})?", mark in r"[ -/:-@\[-`{-~]", tail in "[A-Za-z0-9]{0,8}") {
        let key = format!("{head}{mark}{tail}");
        prop_assert_eq!(Key::try_new(key.as_str()).map(|_| ()), Err(Refusal::Value { rule: Rule::Key, found: key }));
    }

    /// Every text that opens with a digit is refused as a key.
    #[test]
    fn every_text_opening_with_a_digit_is_refused_as_a_key(key in "[0-9][A-Za-z0-9]{0,8}") {
        prop_assert_eq!(Key::try_new(key.as_str()).map(|_| ()), Err(Refusal::Value { rule: Rule::Key, found: key }));
    }

    /// Every port from 1 to 65535 is kept as written.
    #[test]
    fn every_port_of_the_range_is_kept(port in 1_u16..=u16::MAX) {
        prop_assert_eq!(stated_processes(&format!(r#"{{"web":{{"port":{port}}}}}"#)), Ok(vec![Process { port: NonZero::new(port), ..PROCESS }]));
    }

    /// Every port above 65535 is refused at its field.
    #[test]
    fn every_port_above_the_range_is_refused(port in 65_536_u64..) {
        prop_assert_eq!(stated_processes(&format!(r#"{{"web":{{"port":{port}}}}}"#)).map(|_| ()), Err("apps[0].processes.web.port".to_owned()));
    }

    /// Every text is a setting's default, kept as written.
    #[test]
    fn every_text_is_a_default_kept_as_written(default in any::<String>()) {
        let written = serde_json::to_string(&default)?;
        prop_assert_eq!(stated_settings(&format!(r#"{{"logLevel":{{"setting":{written}}}}}"#)), Ok(vec![Setting::Plain(default)]));
    }

    /// For every lowercase key of a database and each of its properties, a setting of that key and that property in camel case yields its variable, and is refused by it.
    #[test]
    fn every_setting_of_a_database_key_and_its_property_is_refused_by_their_variable(
        key in "[a-z]{1,12}",
        (property, word) in select(vec![
            ("HOST", "Host"), ("PORT", "Port"), ("USER", "User"), ("PASSWORD", "Password"), ("DATABASE", "Database"), ("URL", "Url"), ("POOL_URL", "PoolUrl"),
        ]),
    ) {
        let setting = format!("{key}{word}");
        let apps = portfolio(&format!(r#""needs":{{"{key}":{{"postgres":{{}}}}}},"settings":{{"{setting}":{{"setting":"<value>"}}}}"#));
        let by = BTreeSet::from([owner(&key)?, owner(&setting)?]);
        let want = Refusal::Repeated { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: format!("ZIRBANA_{}_{property}", key.to_uppercase()) }, by };
        prop_assert_eq!(broken(&apps).map_err(|error| error.to_string()), Ok(Some(nev![want])));
    }
}
