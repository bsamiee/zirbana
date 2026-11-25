//! Shapes of an app: what a writer states under `apps` decodes into the model unchanged, and what a document alone breaks is refused by its subject.

use core::iter;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use jiff::ToSpan as _;
use nonempty_collections::{NEBTreeSet, NEVec, nebts, nev};
use proptest::collection::vec;
use proptest::sample::select;
use proptest::{prop_assert_eq, prop_assume, prop_oneof, proptest};
use rstest::rstest;
use zirbana_catalog::{Base, Crate, Dotnet, Files, Package, Postgres, Structure};
use zirbana_document::{App, Document, DocumentError, Identity, Image, Named, Objects, Process, Queue, Receive, Reference, Request, Schema, Setting, Source, Steady, Stream, given};
use zirbana_types::{By, Days, Duration, Field, Folder, Http, HttpPath, HttpProbe, Id, Key, Kind, Name, Origin, Owner, Ready, Refusal, Rule, Signal, Size, Stop, Subject};

use crate::document::{assert_refusals, assert_refused_at, checked, golden};

/// A digest of SHA-256: 64 lowercase hexadecimal digits.
const DIGEST: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";

/// A document of backend `studio` whose `apps` is this list.
fn document(apps: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":{apps}}}"#) }

/// A document whose one app `portfolio` is on a bare node source, with these fields after its source.
fn portfolio(fields: &str) -> String { document(&format!(r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},{fields}}}]"#)) }

/// The source of each app of a document whose one app states this source.
fn stated_sources(source: &str) -> Result<Vec<Source>, DocumentError> {
    golden(&document(&format!(r#"[{{"id":"app:portfolio","source":{source}}}]"#))).map(|document| document.apps.into_iter().map(|app| app.source).collect())
}

/// The requests of a document whose one app states these `needs`.
fn stated_requests(needs: &str) -> Result<Vec<Request>, DocumentError> {
    golden(&portfolio(&format!(r#""needs":{needs}"#))).map(|document| document.apps.into_iter().flat_map(|app| app.needs.into_values()).collect())
}

/// The settings of a document whose one app states these `settings`.
fn stated_settings(settings: &str) -> Result<Vec<Setting>, DocumentError> {
    golden(&portfolio(&format!(r#""settings":{settings}"#))).map(|document| document.apps.into_iter().flat_map(|app| app.settings.into_values()).collect())
}

/// The process rows of a document whose one app states these `processes`.
fn stated_processes(processes: &str) -> Result<Vec<Process>, DocumentError> {
    golden(&portfolio(&format!(r#""processes":{processes}"#))).map(|document| document.apps.into_iter().flat_map(|app| app.processes.into_values()).collect())
}

/// `portfolio`'s key `key`, as a refusal names it.
fn owner(key: &str) -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new("portfolio")? }, key: Key::try_new(key)? })) }

// --- [GOLDEN]

#[test]
fn app_of_identity_and_source_alone_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
        apps: vec![App {
            id: Id { name: Name::try_new("portfolio")? },
            source: Source::Base(Base::Node(Package { folder: "./apps/portfolio".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() })),
            ..
        }],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/app/document.json"))?, want, "rule [08] of `SHAPE.md` section 02: identity and source alone");
    Ok(())
}

#[test]
fn app_with_every_field_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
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
                    Request::Postgres(Postgres {
                        extensions: vec!["vector".to_owned()],
                        structure: Some(Structure { folder: Folder::try_from(PathBuf::from("./sql"))?, allow: vec!["<hazard>".to_owned()] }),
                    }),
                ),
                (Key::try_new("files")?, Request::Bucket(Objects { .. })),
                (
                    Key::try_new("media")?,
                    Request::Bucket(Objects { public: true, cors: Some(nev!["https://example.com".parse()?, "http://localhost:3000".parse()?]), expire: NonZero::new(30).map(Days), versions: true }),
                ),
                (Key::try_new("cache")?, Request::Cache),
                (Key::try_new("sessions")?, Request::Kv),
                (Key::try_new("events")?, Request::Stream(Stream { .. })),
                (Key::try_new("jobs")?, Request::Queue(Queue { name: None, retention: Duration::try_from(7.days())?, database: None })),
                (Key::try_new("uploads")?, Request::Receive(Receive { queue: Named { name: Name::try_new("uploads")?, retention: Duration::try_from(7.days())? }, database: None })),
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
                        entry: Some(nev!["dist/server.js".to_owned()]),
                        port: NonZero::new(3000),
                        memory: Some(Size(const { NonZero::new(536_870_912).unwrap() })),
                        cpus: NonZero::new(2),
                        keep: Steady {
                            ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(3000), path: HttpPath::try_new("/health")? }, within: Duration::try_from(30.seconds())? })),
                            stop: Stop { signal: Some(Signal::Int), within: Duration::try_from(20.seconds())? },
                        },
                        ..
                    },
                ),
                (Name::try_new("work")?, Process { entry: Some(nev!["node".to_owned(), "dist/work.js".to_owned()]), once: true, gpus: NonZero::new(1), .. }),
            ]),
        }],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/portfolio/document.json"))?, want, "the sketch of `SHAPE.md` section 03.3, every field stated");
    Ok(())
}

#[test]
fn queues_with_and_without_a_retention_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let queue = |name: Option<&str>, retention: Duration| -> Result<Request, Refusal> { Ok(Request::Queue(Queue { name: name.map(Name::try_new).transpose()?, retention, database: None })) };
    let received = |name: &str, retention: Duration| -> Result<Request, Refusal> { Ok(Request::Receive(Receive { queue: Named { name: Name::try_new(name)?, retention }, database: None })) };
    let (day, week, month) = (Duration::try_from(1.day())?, Duration::try_from(7.days())?, Duration::try_from(30.days())?);
    let needs = |entries: Vec<(&str, Request)>| entries.into_iter().map(|(key, request)| Key::try_new(key).map(|key| (key, request))).collect::<Result<BTreeMap<_, _>, _>>();
    let app = |name: &str, requests: BTreeMap<Key, Request>| -> Result<App, Refusal> {
        let source = Source::Base(Base::Node(Package { folder: format!("./apps/{name}"), build: None, cache: Vec::new(), env: BTreeMap::new() }));
        Ok(App { id: Id { name: Name::try_new(name)? }, source, needs: requests, .. })
    };
    let portfolio = needs(vec![("jobs", queue(None, day)?), ("mail", queue(None, week)?), ("uploads", queue(Some("uploads"), month)?)])?;
    let resize = needs(vec![("inbox", received("uploads", month)?), ("thumbs", received("thumbs", week)?)])?;
    let want = Document { schema: Schema, backend: Name::try_new("studio")?, apps: vec![app("portfolio", portfolio)?, app("resize", resize)?], .. };
    assert_eq!(
        golden(include_str!("../fixtures/queue-retention/document.json"))?,
        want,
        "decision [340]: `queue('uploads', {{ retention }})` and `queue({{ retention }})` beside `queue()`, received as `receive(uploads)` and `receive(queue('thumbs'))`"
    );
    Ok(())
}

#[test]
fn app_of_every_other_source_with_every_field_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let words = |words: &[&str]| NEVec::try_from_vec(words.iter().map(|word| (*word).to_owned()).collect());
    let env = |variable: &str, key: &str| Key::try_new(key).map(|key| BTreeMap::from([(variable.to_owned(), key)]));
    let app = |name: &str, source: Source, setting: Option<(&str, &str)>| -> Result<App, Refusal> {
        let settings = setting.into_iter().map(|(key, default)| Key::try_new(key).map(|key| (key, Setting::Plain(default.to_owned())))).collect::<Result<_, _>>()?;
        Ok(App { id: Id { name: Name::try_new(name)? }, source, settings, .. })
    };
    let ingest = Package { folder: "./apps/ingest".to_owned(), build: words(&["uv", "run", "compile"]), cache: vec![".cache/compile".to_owned()], env: env("INGEST_MODE", "mode")? };
    let api = Dotnet { project: "./apps/api/Api.csproj".to_owned(), build: words(&["dotnet", "publish", "-c", "Release"]), cache: vec!["obj".to_owned()], env: env("API_NAME", "name")? };
    let tiler = Crate {
        folder: "./apps/tiler".to_owned(),
        bin: Some("tiler".to_owned()),
        build: words(&["cargo", "build", "--release", "--bin", "tiler"]),
        cache: vec!["target".to_owned()],
        env: env("TILE_SIZE", "tileSize")?,
    };
    let docs = Package { folder: "./apps/docs".to_owned(), build: words(&["pnpm", "run", "docs"]), cache: vec![".astro".to_owned()], env: env("SITE_URL", "siteUrl")? };
    let want = Document {
        schema: Schema,
        backend: Name::try_new("studio")?,
        apps: vec![
            app("ingest", Source::Base(Base::Python(ingest)), Some(("mode", "batch")))?,
            app("api", Source::Base(Base::Dotnet(api)), Some(("name", "api")))?,
            app("tiler", Source::Base(Base::Rust(tiler)), Some(("tileSize", "512")))?,
            app("docs", Source::Files(Files { folder: "dist".to_owned(), from: Some(Base::Node(docs)) }), Some(("siteUrl", "<url>")))?,
            app("legacy", Source::Image(Image { reference: Reference::try_new(format!("<registry>/legacy@sha256:{DIGEST}"))? }), None)?,
        ],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/sources/document.json"))?, want, "the source values of `SHAPE.md` section 03.3, in the forms of decision [103]");
    Ok(())
}

// --- [ACCEPTED]

#[rstest]
#[case::build_of_one_word(
    r#"{"node":{"folder":"./apps/portfolio","build":["make"]}}"#,
    Source::Base(Base::Node(Package { folder: "./apps/portfolio".to_owned(), build: Some(nev!["make".to_owned()]), cache: Vec::new(), env: BTreeMap::new() }))
)]
#[case::dotnet(
    r#"{"dotnet":{"project":"./apps/api/Api.csproj"}}"#,
    Source::Base(Base::Dotnet(Dotnet { project: "./apps/api/Api.csproj".to_owned(), build: None, cache: Vec::new(), env: BTreeMap::new() }))
)]
#[case::rust_naming_no_binary(
    r#"{"rust":{"folder":"./apps/tiler"}}"#,
    Source::Base(Base::Rust(Crate { folder: "./apps/tiler".to_owned(), bin: None, build: None, cache: Vec::new(), env: BTreeMap::new() }))
)]
#[case::files(r#"{"files":{"folder":"./apps/docs/public"}}"#, Source::Files(Files { folder: "./apps/docs/public".to_owned(), from: None }))]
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
fn stated_source_decodes_as_written(#[case] source: &str, #[case] want: Source) -> Result<(), DocumentError> {
    assert_eq!(stated_sources(source)?, [want], "source: {source}");
    Ok(())
}

#[rstest]
#[case::tag_alone("legacy:1.4")]
#[case::empty("")]
#[case::digest_without_name("@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
#[case::digest_one_digit_short("legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a0")]
#[case::digest_one_digit_long("legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a080")]
#[case::digest_in_capitals("legacy@sha256:9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08")]
#[case::digit_outside_hexadecimal("legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a0g")]
#[case::another_algorithm("legacy@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
#[case::name_of_a_space(" @sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
#[case::name_holding_an_at_sign("legacy@1.4@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
#[case::name_outside_ascii("legäcy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
fn reference_outside_the_rule_is_refused_as_written(#[case] reference: &str) {
    assert_eq!(Reference::try_new(reference).map(|_| ()), Err(Refusal::Value { rule: Rule::Reference, found: reference.to_owned() }), "reference: {reference:?}");
}

#[rstest]
#[case::needs(r#""needs":{"db":"cache","db":{"stream":{}}}"#, "apps[0].needs")]
#[case::settings(r#""settings":{"logLevel":{"setting":"info"},"logLevel":"secret"}"#, "apps[0].settings")]
#[case::processes(r#""processes":{"web":{"port":3000},"web":{}}"#, "apps[0].processes")]
fn key_repeated_in_one_map_of_an_app_is_refused_at_that_map(#[case] map: &str, #[case] path: &str) {
    assert_refused_at(&portfolio(map), golden, path, "decision: a map refuses a repeated key, where serde keeps the last");
}

#[rstest]
#[case::of_node(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl","API_URL":"siteUrl"}}}"#, "apps[0].source.node.env")]
#[case::of_dotnet(r#"{"dotnet":{"project":"./apps/api/Api.csproj","env":{"API_URL":"apiUrl","API_URL":"siteUrl"}}}"#, "apps[0].source.dotnet.env")]
#[case::of_rust(r#"{"rust":{"folder":"./apps/tiler","env":{"API_URL":"apiUrl","API_URL":"siteUrl"}}}"#, "apps[0].source.rust.env")]
fn variable_repeated_in_a_builds_env_is_refused_at_that_env(#[case] source: &str, #[case] path: &str) {
    assert_refused_at(source, stated_sources, path, "decision: `env` refuses a repeated variable");
}

#[rstest]
#[case::postgres_stating_nothing(r#"{"postgres":{}}"#, Request::Postgres(Postgres { extensions: Vec::new(), structure: None }))]
#[case::structure_as_a_folder(
    r#"{"postgres":{"structure":"./sql"}}"#,
    Request::Postgres(Postgres { extensions: Vec::new(), structure: Some(Structure { folder: Folder::try_from(PathBuf::from("./sql"))?, allow: Vec::new() }) })
)]
#[case::structure_of_its_folder_field_alone(
    r#"{"postgres":{"structure":{"folder":"./sql"}}}"#,
    Request::Postgres(Postgres { extensions: Vec::new(), structure: Some(Structure { folder: Folder::try_from(PathBuf::from("./sql"))?, allow: Vec::new() }) })
)]
// Decision 549: a folder inside its app's folder, through `.` and any number of its own folders.
#[case::structure_two_folders_down(
    r#"{"postgres":{"structure":"db/./schema"}}"#,
    Request::Postgres(Postgres { extensions: Vec::new(), structure: Some(Structure { folder: Folder::try_from(PathBuf::from("db/./schema"))?, allow: Vec::new() }) })
)]
// Decisions [465] to [468]: a bucket private, open to no origin, kept forever, and of no versions where it states none.
#[case::bucket_of_no_option(r#"{"bucket":{}}"#, Request::Bucket(Objects { public: false, cors: None, expire: None, versions: false }))]
#[case::bucket_kept_a_day(r#"{"bucket":{"expire":"1d"}}"#, Request::Bucket(Objects { expire: Some(Days(NonZero::<u64>::MIN)), .. }))]
#[case::bucket_kept_in_hours_of_whole_days(r#"{"bucket":{"expire":"48h","versions":false}}"#, Request::Bucket(Objects { expire: NonZero::new(2).map(Days), .. }))]
fn stated_request_decodes_as_written(#[case] request: &str, #[case] want: Request) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(stated_requests(&format!(r#"{{"db":{request}}}"#))?, [want], "request: {request}");
    Ok(())
}

#[rstest]
#[case::any("*")]
#[case::secure_host("https://example.com")]
#[case::host_and_port("http://localhost:3000")]
#[case::highest_port("http://app.example.com:65535")]
#[case::address_of_four_parts("http://203.0.113.7:8080")]
#[case::address_of_six_in_brackets("http://[2001:db8::1]:8080")]
#[case::address_of_six_in_brackets_without_port("http://[2001:db8::1]")]
#[case::scheme_of_an_extension("chrome-extension://abcdef")]
fn origin_by_the_rule_is_kept_as_written(#[case] origin: &str) -> Result<(), Refusal> {
    assert_eq!(origin.parse::<Origin>()?.as_ref(), origin, "decision [466]: `*`, or a scheme, `://`, and a host with an optional port");
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::host_alone("example.com")]
#[case::star_inside("https://*.example.com")]
#[case::path_after_the_host("https://example.com/")]
#[case::port_zero("http://localhost:0")]
#[case::port_past_the_highest("http://localhost:65536")]
#[case::port_with_a_sign("http://localhost:+80")]
#[case::address_of_six_without_brackets("http://2001:db8::1")]
#[case::scheme_from_a_digit("1http://example.com")]
#[case::no_host("https://")]
fn origin_outside_the_rule_is_refused_as_written(#[case] origin: &str) {
    assert_eq!(origin.parse::<Origin>().map(|_| ()), Err(Refusal::Value { rule: Rule::Origin, found: origin.to_owned() }), "decision [466]: {origin:?}");
}

#[rstest]
#[case::hours_of_no_whole_day(36.hours(), "36h")]
#[case::a_day_and_a_nanosecond(1.day().nanoseconds(1), "1d 1ns")]
#[case::no_time(0.days(), "0s")]
#[case::a_day_ago((-1).days(), "1d ago")]
#[case::months(1.month(), "1mo")]
fn time_of_no_whole_days_is_refused_by_its_canonical_text(#[case] span: jiff::Span, #[case] canonical: &str) {
    assert_eq!(Days::try_from(span), Err(Refusal::Value { rule: Rule::Days, found: canonical.to_owned() }), "decision [467]: {canonical}");
}

#[rstest]
// `DESIGN.md` section 08.2 row [05] and decision 629: 10 seconds to stop, no probe, a process that runs continuously with no limit.
#[case::stating_nothing(
    "{}",
    Process {
        entry: None,
        port: None,
        once: false,
        gpus: None,
        memory: None,
        cpus: None,
        keep: Steady { ready: None, stop: Stop { signal: None, within: Duration::try_from(10.seconds())? } },
    }
)]
#[case::highest_port(r#"{"port":65535}"#, Process { port: NonZero::new(65_535), .. })]
#[case::most_gpus_and_cpus(r#"{"gpus":65535,"cpus":65535}"#, Process { gpus: Some(NonZero::<u16>::MAX), cpus: Some(NonZero::<u16>::MAX), .. })]
#[case::entry_of_a_program_and_its_arguments(r#"{"entry":["python","-m","api"]}"#, Process { entry: Some(nev!["python".to_owned(), "-m".to_owned(), "api".to_owned()]), .. })]
#[case::run_once(r#"{"once":true}"#, Process { once: true, .. })]
fn stated_process_decodes_as_written(#[case] process: &str, #[case] want: Process) -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!(stated_processes(&format!(r#"{{"web":{process}}}"#))?, [want], "process: {process}");
    Ok(())
}

#[test]
fn process_named_under_the_name_rule_is_kept_by_its_name() -> Result<(), Box<dyn core::error::Error>> {
    let names = golden(&portfolio(r#""processes":{"work-2":{}}"#))?.apps.into_iter().flat_map(|app| app.processes.into_keys()).collect::<Vec<_>>();
    assert_eq!(names, vec![Name::try_new("work-2")?], "decision [104]: a key of `processes` is a name");
    Ok(())
}

#[rstest]
#[case::empty("")]
#[case::the_member_a_printed_record_is_written_by("toJSON")]
#[case::keyword_of_python("class")]
#[case::keyword_of_python_in_another_case("Lambda")]
#[case::name_a_field_of_pythons_resources_shadows("str")]
#[case::function_a_field_of_pythons_resources_shadows("field")]
#[case::strict_keyword_of_rust("type")]
#[case::keyword_no_raw_identifier_spells("self")]
#[case::keyword_reserved_in_rusts_2024_edition("gen")]
#[case::reserved_keyword_of_rust("yield")]
#[case::method_of_csharps_resources("load")]
#[case::member_of_every_object("toString")]
#[case::member_of_every_record("equalityContract")]
#[case::type_holding_it("resources")]
#[case::type_holding_each_fixture("fixtures")]
#[case::record_of_a_category("relationalDatabaseValues")]
#[case::helper_of_its_connection_strings("keywords")]
fn text_no_key_holds_is_refused_as_a_key(#[case] key: &str) {
    let refused = Refusal::Value { rule: Rule::Key, found: key.to_owned() };
    assert_eq!(Key::try_new(key).map(|_| ()), Err(refused), "decision [104]: a key opens with a letter, and decision [500]: one every language's file of an app spells");
}

/// Keys near a reserved word that every language spells: a name C# writes from `global::`, and words holding a keyword or a soft keyword of Python.
#[rstest]
#[case::name_of_a_namespace("system")]
#[case::keyword_inside_a_word("fromAddress")]
#[case::plural_of_a_keyword("types")]
#[case::soft_keyword_of_python("case")]
fn key_every_language_spells_is_kept(#[case] key: &str) -> Result<(), Refusal> {
    assert_eq!(Key::try_new(key)?.as_ref(), key, "decision [104]");
    Ok(())
}

#[rstest]
#[case::of_a_container("container:portfolio", Rule::Identity(Kind::App), "container:portfolio")]
#[case::without_its_kind("portfolio", Rule::Identity(Kind::App), "portfolio")]
#[case::with_its_kind_capitalized("App:portfolio", Rule::Identity(Kind::App), "App:portfolio")]
#[case::with_a_refused_name("app:Portfolio", Rule::Name, "Portfolio")]
// Decision 365: PostgreSQL reserves each role beginning `pg_`, which an unnamed request of app `pg` would spell.
#[case::named_pg("app:pg", Rule::Identity(Kind::App), "app:pg")]
fn identity_of_another_kind_or_none_is_refused_as_written(#[case] id: &str, #[case] rule: Rule, #[case] found: &str) {
    assert_eq!(id.parse::<Id<{ Kind::App }>>().map(|_| ()), Err(Refusal::Value { rule, found: found.to_owned() }), "id: {id}");
}

// --- [REFUSED]

#[rstest]
#[case::apps_as_a_map(r#"{"portfolio":{"source":{"node":{"folder":"./apps/portfolio"}}}}"#, "apps")]
#[case::app_without_identity(r#"[{"source":{"node":{"folder":"./apps/portfolio"}}}]"#, "apps[0]")]
#[case::app_with_a_containers_identity(r#"[{"id":"container:portfolio","source":{"node":{"folder":"./apps/portfolio"}}}]"#, "apps[0].id")]
#[case::app_naming_a_machine(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"machine":"machine:web"}]"#, "apps[0].machine")]
#[case::second_app_at_its_index(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}}},{"id":"app:docs","source":{}}]"#, "apps[1].source")]
#[case::app_as_a_list(r#"[["app:portfolio",{"node":{"folder":"./apps/portfolio"}},{},{},{}]]"#, "apps[0]")]
fn refused_app_is_named_by_its_path(#[case] apps: &str, #[case] path: &str) { assert_refused_at(&document(apps), golden, path, "apps"); }

#[rstest]
#[case::no_form("{}", "apps[0].source")]
#[case::form_outside_its_words(r#"{"java":{"folder":"./apps/portfolio"}}"#, "apps[0].source")]
#[case::form_as_a_bare_word(r#""node""#, "apps[0].source")]
#[case::node_without_folder(r#"{"node":{}}"#, "apps[0].source.node")]
#[case::dotnet_naming_a_folder(r#"{"dotnet":{"project":"./apps/api/Api.csproj","folder":"./apps/api"}}"#, "apps[0].source.dotnet.folder")]
#[case::install_of_rust(r#"{"rust":{"folder":"./apps/tiler","install":["cargo","fetch"]}}"#, "apps[0].source.rust.install")]
#[case::node_as_a_list(r#"{"node":["./apps/portfolio",null,[],{}]}"#, "apps[0].source.node")]
#[case::python_as_a_list(r#"{"python":["./apps/ingest",null,[],{}]}"#, "apps[0].source.python")]
#[case::dotnet_as_a_list(r#"{"dotnet":["./apps/api/Api.csproj",null,[],{}]}"#, "apps[0].source.dotnet")]
#[case::rust_as_a_list(r#"{"rust":["./apps/tiler",null,null,[],{}]}"#, "apps[0].source.rust")]
#[case::files_as_a_list(r#"{"files":["dist",null]}"#, "apps[0].source.files")]
#[case::image_as_a_list(r#"{"image":["legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"]}"#, "apps[0].source.image")]
#[case::node_files_builds_from_as_a_list(r#"{"files":{"folder":"dist","from":{"node":["./apps/docs",null,[],{}]}}}"#, "apps[0].source.files.from.node")]
#[case::python_files_builds_from_as_a_list(r#"{"files":{"folder":"site","from":{"python":["./apps/docs",null,[],{}]}}}"#, "apps[0].source.files.from.python")]
#[case::dotnet_files_builds_from_as_a_list(r#"{"files":{"folder":"wwwroot","from":{"dotnet":["./apps/docs/Docs.csproj",null,[],{}]}}}"#, "apps[0].source.files.from.dotnet")]
#[case::rust_files_builds_from_as_a_list(r#"{"files":{"folder":"pkg","from":{"rust":["./apps/docs",null,null,[],{}]}}}"#, "apps[0].source.files.from.rust")]
#[case::binary_of_node(r#"{"node":{"folder":"./apps/portfolio","bin":"portfolio"}}"#, "apps[0].source.node.bin")]
#[case::build_of_no_word(r#"{"node":{"folder":"./apps/portfolio","build":[]}}"#, "apps[0].source.node.build")]
#[case::variable_naming_no_key(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"api-url"}}}"#, "apps[0].source.node.env.API_URL")]
#[case::build_of_files(r#"{"files":{"folder":"dist","build":["make"]}}"#, "apps[0].source.files.build")]
#[case::cache_of_image(r#"{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08","cache":[".cache"]}}"#, "apps[0].source.image.cache")]
#[case::files_from_files(r#"{"files":{"folder":"dist","from":{"files":{"folder":"public"}}}}"#, "apps[0].source.files.from")]
#[case::files_from_image(r#"{"files":{"folder":"dist","from":{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}}}"#, "apps[0].source.files.from")]
fn refused_source_is_named_by_its_path(#[case] source: &str, #[case] path: &str) { assert_refused_at(source, stated_sources, path, "source"); }

#[rstest]
#[case::request_outside_its_words(r#"{"db":"database"}"#, "apps[0].needs.db")]
#[case::part_outside_its_words(r#"{"db":{"database":{}}}"#, "apps[0].needs.db")]
#[case::cache_holding_fields(r#"{"db":{"cache":{}}}"#, "apps[0].needs.db")]
#[case::postgres_as_a_list(r#"{"db":{"postgres":[[],null]}}"#, "apps[0].needs.db.postgres")]
#[case::shared_queue_as_a_list(r#"{"uploads":{"queue":["uploads"]}}"#, "apps[0].needs.uploads.queue")]
#[case::shared_queue_with_a_field_it_does_not_hold(r#"{"uploads":{"queue":{"name":"uploads","port":5432}}}"#, "apps[0].needs.uploads.queue.port")]
#[case::key_with_a_hyphen(r#"{"db-main":{"postgres":{}}}"#, "apps[0].needs.db-main")]
#[case::structure_as_a_list(r#"{"db":{"postgres":{"structure":["./sql",[]]}}}"#, "apps[0].needs.db.postgres.structure")]
#[case::structure_without_folder(r#"{"db":{"postgres":{"structure":{"allow":["<hazard>"]}}}}"#, "apps[0].needs.db.postgres.structure")]
#[case::structure_with_a_field_it_does_not_hold(r#"{"db":{"postgres":{"structure":{"folder":"./sql","hazards":[]}}}}"#, "apps[0].needs.db.postgres.structure.hazards")]
// Decision 549: a structure folder from `/` or through `..`, in its word form and its fields form, names another app's folder or none.
#[case::structure_from_the_root(r#"{"db":{"postgres":{"structure":"/srv/sql"}}}"#, "apps[0].needs.db.postgres.structure")]
#[case::structure_above_its_app(r#"{"db":{"postgres":{"structure":"../shared/sql"}}}"#, "apps[0].needs.db.postgres.structure")]
#[case::structure_through_a_parent_inside(r#"{"db":{"postgres":{"structure":"sql/../../other"}}}"#, "apps[0].needs.db.postgres.structure")]
#[case::structure_folder_field_above_its_app(r#"{"db":{"postgres":{"structure":{"folder":"../sql","allow":[]}}}}"#, "apps[0].needs.db.postgres.structure.folder")]
#[case::request_with_a_major(r#"{"db":{"postgres":{"major":19}}}"#, "apps[0].needs.db.postgres.major")]
#[case::postgres_as_a_bare_word(r#"{"db":"postgres"}"#, "apps[0].needs.db")]
// A bucket takes options (decision 464), so it is a record as `postgres` is, and a bare word where no form takes no field (decision 101).
#[case::bucket_as_a_bare_word(r#"{"files":"bucket"}"#, "apps[0].needs.files")]
#[case::bucket_with_a_field_it_does_not_hold(r#"{"files":{"bucket":{"region":"eu"}}}"#, "apps[0].needs.files.bucket.region")]
#[case::bucket_as_a_list(r#"{"files":{"bucket":[true]}}"#, "apps[0].needs.files.bucket")]
#[case::cors_of_no_origin(r#"{"files":{"bucket":{"cors":[]}}}"#, "apps[0].needs.files.bucket.cors")]
#[case::origin_with_no_scheme(r#"{"files":{"bucket":{"cors":["*","example.com"]}}}"#, "apps[0].needs.files.bucket.cors[1]")]
#[case::expire_of_no_whole_days(r#"{"files":{"bucket":{"expire":"36h"}}}"#, "apps[0].needs.files.bucket.expire")]
#[case::queue_holding_neither_name_nor_retention(r#"{"jobs":{"queue":{}}}"#, "apps[0].needs.jobs.queue")]
// decision 559: a named queue's home is its receiver's to state, and `receive` takes a named queue's value alone.
#[case::named_queue_stating_a_database(r#"{"uploads":{"queue":{"name":"uploads","database":"db"}}}"#, "apps[0].needs.uploads.queue")]
#[case::receive_of_a_private_queue(r#"{"jobs":{"receive":{"queue":{"queue":{"retention":"1d"}}}}}"#, "apps[0].needs.jobs.receive.queue")]
#[case::receive_of_the_queue_word(r#"{"jobs":{"receive":{"queue":"queue"}}}"#, "apps[0].needs.jobs.receive.queue")]
#[case::receive_of_a_database(r#"{"jobs":{"receive":{"queue":{"postgres":{}}}}}"#, "apps[0].needs.jobs.receive.queue")]
#[case::receive_of_a_name_alone(r#"{"jobs":{"receive":{"queue":"uploads"}}}"#, "apps[0].needs.jobs.receive.queue")]
#[case::receive_with_no_queue(r#"{"jobs":{"receive":{"database":"db"}}}"#, "apps[0].needs.jobs.receive")]
#[case::receive_as_a_bare_word(r#"{"jobs":"receive"}"#, "apps[0].needs.jobs")]
#[case::database_of_no_key_rule(r#"{"jobs":{"queue":{"database":"main-db"}}}"#, "apps[0].needs.jobs.queue.database")]
#[case::retention_of_zero(r#"{"jobs":{"queue":{"retention":"0s"}}}"#, "apps[0].needs.jobs.queue.retention")]
#[case::no_part_under_a_key(r#"{"db":{}}"#, "apps[0].needs.db")]
// Decision 626: an identity request is one key holding its roles, a bare word holding none.
#[case::identity_as_a_bare_word(r#"{"auth":"identity"}"#, "apps[0].needs.auth")]
#[case::callback_of_no_path(r#"{"auth":{"identity":{"callback":"auth/callback"}}}"#, "apps[0].needs.auth.identity.callback")]
#[case::native_of_no_redirect(r#"{"auth":{"identity":{"native":[]}}}"#, "apps[0].needs.auth.identity.native")]
#[case::identity_of_a_field_it_does_not_hold(r#"{"auth":{"identity":{"logins":["passkey"]}}}"#, "apps[0].needs.auth.identity.logins")]
fn refused_request_is_named_by_its_path(#[case] needs: &str, #[case] path: &str) { assert_refused_at(needs, stated_requests, path, "needs"); }

/// Decision 626: a resource server, a sign-in client with a native client, and a sign-in client of a `files` app.
#[test]
fn identity_requests_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let needs = golden(include_str!("../fixtures/identity/document.json"))?.apps.into_iter().flat_map(|app| app.needs.into_values()).collect::<Vec<_>>();
    let want = [
        Request::Identity(Identity { callback: Some(HttpPath::try_new("/auth/callback")?), native: Some(nev!["com.example.tally:/callback".to_owned()]) }),
        Request::Identity(Identity { callback: None, native: None }),
        Request::Identity(Identity { callback: Some(HttpPath::try_new("/callback")?), native: None }),
    ];
    assert_eq!(needs, want, "decision [626]: each role by its field");
    Ok(())
}

/// Decisions 626 and 628: every identity request gives its issuer, discovery and key set URLs, audience, and TLS mode, a callback adds a client's
/// id and callback, and a client's secret where its app is no `files` app, whose public client holds none.
#[rstest]
#[case::sign_in_client_of_a_process("web", &["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS", "CLIENT_ID", "CLIENT_SECRET", "CALLBACK"])]
#[case::resource_server("api", &["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS"])]
#[case::public_client_of_files("docs", &["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS", "CLIENT_ID", "CALLBACK"])]
fn identity_request_gives_the_variables_of_its_roles(#[case] app: &str, #[case] properties: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let document = golden(include_str!("../fixtures/identity/document.json"))?;
    let stated = document.apps.iter().find(|stated| stated.id.name.as_ref() == app).ok_or("the app of the case")?;
    let given = given(stated).flat_map(|(_, _, _, variables)| variables.into_iter().map(|(_, variable)| variable)).collect::<BTreeSet<_>>();
    let want = properties.iter().map(|property| format!("ZIRBANA_AUTH_{property}")).collect::<BTreeSet<_>>();
    assert_eq!(given, want, "decisions [626] and [628]: {app}");
    Ok(())
}

#[rstest]
#[case::default_without_its_word(r#"{"logLevel":"info"}"#, "apps[0].settings.logLevel")]
#[case::setting_outside_its_words(r#"{"logLevel":{"value":"info"}}"#, "apps[0].settings.logLevel")]
#[case::no_form_under_a_key(r#"{"logLevel":{}}"#, "apps[0].settings.logLevel")]
#[case::setting_without_default(r#"{"logLevel":"setting"}"#, "apps[0].settings.logLevel")]
#[case::secret_holding_a_value(r#"{"logLevel":{"secret":null}}"#, "apps[0].settings.logLevel")]
#[case::key_with_an_underscore(r#"{"log_level":{"setting":"info"}}"#, "apps[0].settings.log_level")]
fn refused_setting_is_named_by_its_path(#[case] settings: &str, #[case] path: &str) { assert_refused_at(settings, stated_settings, path, "settings"); }

#[test]
fn second_key_of_a_value_with_forms_is_refused_by_what_the_value_expects() {
    let refused = &golden(&document(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"},"python":{"folder":"./apps/portfolio"}}}]"#));
    assert!(
        matches!(refused, Err(DocumentError::Shape(error)) if error.path().to_string() == "apps[0].source" && error.inner().to_string().starts_with("invalid length 2, expected a source:")),
        "decision [101]: one key holds a form's fields, where serde_json names a second a trailing comma: {refused:?}"
    );
}

#[rstest]
#[case::port_zero(r#"{"web":{"port":0}}"#, "apps[0].processes.web.port")]
#[case::port_above_the_highest(r#"{"web":{"port":65536}}"#, "apps[0].processes.web.port")]
// Decisions 623 and 629: `replicas` sits on a place row, `entry` is an argument list, and a process keeps `ready` and `stop` alone, since it restarts
// whenever it exits.
#[case::replicas(r#"{"work":{"replicas":2}}"#, "apps[0].processes.work.replicas")]
#[case::entry_as_text(r#"{"work":{"entry":"dist/work.js"}}"#, "apps[0].processes.work.entry")]
#[case::entry_of_no_argument(r#"{"work":{"entry":[]}}"#, "apps[0].processes.work.entry")]
#[case::keep_start(r#"{"web":{"keep":{"start":"manual"}}}"#, "apps[0].processes.web.keep.start")]
#[case::keep_restart(r#"{"web":{"keep":{"restart":"on-failure"}}}"#, "apps[0].processes.web.keep.restart")]
#[case::keep_attempts(r#"{"web":{"keep":{"attempts":3}}}"#, "apps[0].processes.web.keep.attempts")]
#[case::no_gpu(r#"{"work":{"gpus":0}}"#, "apps[0].processes.work.gpus")]
#[case::memory_of_no_unit_rule(r#"{"work":{"memory":"lots"}}"#, "apps[0].processes.work.memory")]
#[case::once_as_text(r#"{"work":{"once":"yes"}}"#, "apps[0].processes.work.once")]
#[case::process_as_a_list(r#"{"web":[null,3000,false,null,null,null,{}]}"#, "apps[0].processes.web")]
#[case::keep_as_a_list(r#"{"web":{"keep":[null,{}]}}"#, "apps[0].processes.web.keep")]
#[case::process_on_a_machine(r#"{"web":{"on":"machine:web"}}"#, "apps[0].processes.web.on")]
#[case::name_in_camel_case(r#"{"logLevel":{}}"#, "apps[0].processes.logLevel")]
fn refused_process_is_named_by_its_path(#[case] processes: &str, #[case] path: &str) { assert_refused_at(processes, stated_processes, path, "processes"); }

// --- [RULES]

#[test]
fn one_app_identity_declared_twice_is_refused_by_its_kind_and_name() -> Result<(), Refusal> {
    let text =
        document(&format!(r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}}}},{{"id":"app:portfolio","source":{{"image":{{"reference":"legacy@sha256:{DIGEST}"}}}}}}]"#));
    let want = Refusal::Duplicate { subject: Subject::Thing { kind: Kind::App, name: Name::try_new("portfolio")? }, by: nebts![Subject::Backend] };
    assert_refusals(&text, checked, &[want], "each refusal by its subjects");
    Ok(())
}

#[rstest]
#[case::under_one_key("uploads")]
#[case::under_two_keys("inbox")]
fn one_named_queue_sent_by_one_app_and_received_by_another_is_kept_under_each_key(#[case] second: &str) -> Result<(), Box<dyn core::error::Error>> {
    let text = document(&format!(
        r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"uploads":{{"queue":{{"name":"uploads"}}}}}}}},
            {{"id":"app:resize","source":{{"node":{{"folder":"./apps/resize"}}}},"needs":{{"{second}":{{"receive":{{"queue":{{"queue":{{"name":"uploads"}}}}}}}}}}}}]"#
    ));
    let (name, week) = (Name::try_new("uploads")?, Duration::try_from(7.days())?);
    let sent = Request::Queue(Queue { name: Some(name.clone()), retention: week, database: None });
    let received = Request::Receive(Receive { queue: Named { name, retention: week }, database: None });
    let want = vec![BTreeMap::from([(Key::try_new("uploads")?, sent)]), BTreeMap::from([(Key::try_new(second)?, received)])];
    let got = golden(&text)?.apps.into_iter().map(|app| app.needs).collect::<Vec<_>>();
    assert_eq!(got, want, "`SHAPE.md` section 03.3 and decision 559: one named value, sent by one app and received by another: {text}");
    Ok(())
}

/// A document of apps `portfolio`, `resize`, and `docs`, each requesting the named queue `uploads` under its own key with this request's fields beside
/// its name, `resize` receiving it.
fn uploads_in_three_apps(fields: [&str; 3]) -> String {
    let [portfolio, resize, docs] = fields.map(|fields| format!(r#"{{"queue":{{"name":"uploads"{fields}}}}}"#));
    let resize = format!(r#"{{"receive":{{"queue":{resize}}}}}"#);
    document(&format!(
        r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"uploads":{portfolio}}}}},
            {{"id":"app:resize","source":{{"node":{{"folder":"./apps/resize"}}}},"needs":{{"inbox":{resize}}}}},
            {{"id":"app:docs","source":{{"files":{{"folder":"./apps/docs/public"}}}},"needs":{{"outbox":{docs}}}}}]"#
    ))
}

#[rstest]
#[case::second_differs([r#","retention":"7d""#, r#","retention":"3d""#, ""])]
#[case::last_differs([r#","retention":"7d""#, "", r#","retention":"3d""#])]
fn one_named_queue_stated_with_two_retentions_is_refused_by_each_key_that_states_it(#[case] fields: [&str; 3]) -> Result<(), Refusal> {
    let text = uploads_in_three_apps(fields);
    let key = |app: &str, key: &str| -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? })) };
    let by = nebts![key("portfolio", "uploads")?, key("resize", "inbox")?, key("docs", "outbox")?];
    let want = Refusal::Duplicate { subject: Subject::Owner(Owner::Backend { name: Name::try_new("uploads")? }), by };
    assert_refusals(&text, checked, &[want], "`SHAPE.md` section 03.3: one name declared twice with different options fails at check");
    Ok(())
}

/// A named queue's value as a sender's `needs` prints it, and as its receiver's.
const SENT: &str = r#"{"queue":{"name":"uploads"}}"#;
const RECEIVED: &str = r#"{"receive":{"queue":{"queue":{"name":"uploads"}}}}"#;

/// Apps `portfolio`, `resize`, and `docs`, stating `uploads` under these requests.
fn uploads_of(requests: [&str; 3]) -> String {
    let [portfolio, resize, docs] = requests;
    document(&format!(
        r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"uploads":{portfolio}}}}},
            {{"id":"app:resize","source":{{"node":{{"folder":"./apps/resize"}}}},"needs":{{"inbox":{resize}}}}},
            {{"id":"app:docs","source":{{"files":{{"folder":"./apps/docs/public"}}}},"needs":{{"outbox":{docs}}}}}]"#
    ))
}

/// decision 559: a named queue has one home, its one receiver's, so one no app receives is refused by its name, and one two
/// apps receive by both receivers, however many apps send to it.
#[rstest]
#[case::sent_by_three_and_received_by_none([SENT, SENT, SENT], &[])]
#[case::received_by_two([RECEIVED, RECEIVED, SENT], &[("portfolio", "uploads"), ("resize", "inbox")])]
#[case::received_by_all_three([RECEIVED, RECEIVED, RECEIVED], &[("portfolio", "uploads"), ("resize", "inbox"), ("docs", "outbox")])]
fn named_queue_no_app_or_two_apps_receive_is_refused(#[case] requests: [&str; 3], #[case] receivers: &[(&str, &str)]) -> Result<(), Refusal> {
    let key = |&(app, key): &(&str, &str)| -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? })) };
    let queue = Subject::Owner(Owner::Backend { name: Name::try_new("uploads")? });
    let want = match receivers.iter().map(key).collect::<Result<BTreeSet<_>, _>>().map(NEBTreeSet::try_from_set)? {
        None => Refusal::Unhonored { subject: queue, field: Field::Name, by: By::Unreceived },
        Some(by) => Refusal::Duplicate { subject: queue, by },
    };
    assert_refusals(&uploads_of(requests), checked, &[want], "one receiver per named queue");
    Ok(())
}

/// decision 559: one receiver beside any number of senders is kept, and so is a named queue received with no sender.
#[rstest]
#[case::received_by_the_first([RECEIVED, SENT, SENT])]
#[case::received_by_the_last([SENT, SENT, RECEIVED])]
fn named_queue_one_app_receives_is_kept(#[case] requests: [&str; 3]) { assert_refusals(&uploads_of(requests), checked, &[], "one receiver"); }

/// decision 559: a queue an app receives, its own or a named one, commits in the one PostgreSQL request of its app, in the one
/// `database` names where it holds several, or in a database of its own where it holds none.
#[rstest]
#[case::received_beside_one_database(r#"{"db":{"postgres":{}},"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#)]
#[case::received_with_no_database(r#"{"files":{"bucket":{}},"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#)]
#[case::received_naming_one_of_two(r#"{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}},"database":"ledger"}}}"#)]
#[case::private_naming_one_of_two(r#"{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"imports":{"queue":{"database":"warehouse"}}}"#)]
#[case::private_naming_its_one(r#"{"db":{"postgres":{}},"jobs":{"queue":{"database":"db","retention":"1d"}}}"#)]
#[case::private_beside_one_database(r#"{"db":{"postgres":{}},"jobs":"queue"}"#)]
fn queue_an_app_receives_with_one_home_is_kept(#[case] needs: &str) { assert_refusals(&portfolio(&format!(r#""needs":{needs}"#)), checked, &[], needs); }

/// decision 559: a `database` that names no PostgreSQL request of its app is refused as naming what the app does not hold,
/// and one left out among several by the queue's key.
#[rstest]
#[case::received_among_two_naming_none(r#"{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}"#, "uploads", None)]
#[case::private_word_among_two(r#"{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"jobs":"queue"}"#, "jobs", None)]
#[case::private_retained_among_three(r#"{"a":{"postgres":{}},"b":{"postgres":{}},"c":{"postgres":{}},"jobs":{"queue":{"retention":"1d"}}}"#, "jobs", None)]
#[case::received_naming_an_absent_key(r#"{"db":{"postgres":{}},"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}},"database":"ledger"}}}"#, "uploads", Some("ledger"))]
#[case::private_naming_a_bucket(r#"{"db":{"postgres":{}},"files":{"bucket":{}},"jobs":{"queue":{"database":"files"}}}"#, "jobs", Some("files"))]
#[case::private_naming_itself(r#"{"jobs":{"queue":{"database":"jobs"}}}"#, "jobs", Some("jobs"))]
fn queue_an_app_receives_with_no_one_home_is_refused_by_its_key(#[case] needs: &str, #[case] key: &str, #[case] named: Option<&str>) -> Result<(), Refusal> {
    let app = Subject::Thing { kind: Kind::App, name: Name::try_new("portfolio")? };
    let want = match named {
        None => Refusal::Unhonored { subject: owner(key)?, field: Field::Database, by: By::Databases },
        Some(named) => Refusal::Unresolved { subject: owner(key)?, names: owner(named)?, within: Box::new(app) },
    };
    assert_refusals(&portfolio(&format!(r#""needs":{needs}"#)), checked, &[want], needs);
    Ok(())
}

/// Each setting beside each property of each category is `tests/src/catalog.rs`'s, and these rows hold what it does not: a secret, a shared queue
/// by its key, and two needs whose words join.
#[rstest]
#[case::secret_and_url_of_a_database(r#"{"db":{"postgres":{}}}"#, r#"{"dbUrl":"secret"}"#, "ZIRBANA_DB_URL", ["db", "dbUrl"])]
#[case::received_queue_by_its_key(r#"{"uploads":{"receive":{"queue":{"queue":{"name":"inbox"}}}}}"#, r#"{"uploadsUrl":{"setting":"<url>"}}"#, "ZIRBANA_UPLOADS_URL", ["uploads", "uploadsUrl"])]
#[case::pooled_url_of_a_database_and_url_of_a_queue(r#"{"db":{"postgres":{}},"dbPool":"queue"}"#, "{}", "ZIRBANA_DB_POOL_URL", ["db", "dbPool"])]
fn keys_of_one_app_that_yield_one_variable_are_refused_by_it(#[case] needs: &str, #[case] settings: &str, #[case] variable: &str, #[case] keys: [&str; 2]) -> Result<(), Refusal> {
    let text = portfolio(&format!(r#""needs":{needs},"settings":{settings}"#));
    let [one, two] = keys;
    let by = nebts![owner(one)?, owner(two)?];
    let want = Refusal::Duplicate { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable.to_owned() }, by };
    assert_refusals(&text, checked, &[want], "each refusal by its subjects");
    Ok(())
}

#[rstest]
#[case::need_and_setting(r#"{"db":{"postgres":{}}}"#, r#"{"Db":{"setting":"main"}}"#, "Db", ["Db", "db"])]
// Keys whose variables differ, `ZIRBANA_D_B_<PROPERTY>` and `ZIRBANA_DB_<PROPERTY>`, since every category gives `TLS` (decision [628]).
#[case::two_needs_of_two_categories(r#"{"dB":{"bucket":{}},"Db":"cache"}"#, "{}", "Db", ["Db", "dB"])]
fn keys_of_one_app_equal_but_for_case_are_refused_by_the_first_of_them(#[case] needs: &str, #[case] settings: &str, #[case] first: &str, #[case] keys: [&str; 2]) -> Result<(), Refusal> {
    let text = portfolio(&format!(r#""needs":{needs},"settings":{settings}"#));
    let [one, two] = keys;
    let want = Refusal::Duplicate { subject: owner(first)?, by: nebts![owner(one)?, owner(two)?] };
    assert_refusals(&text, checked, &[want], "decisions [271] and [272]: their shares would take one spelling, so both keys are named");
    Ok(())
}

#[rstest]
#[case::database_and_setting(r#"{"db":{"postgres":{}}}"#, r#"{"db":{"setting":"main"}}"#, "db")]
#[case::queue_and_secret(r#"{"jobs":"queue","files":{"bucket":{}}}"#, r#"{"jobs":"secret","logLevel":{"setting":"info"}}"#, "jobs")]
fn key_under_both_needs_and_settings_is_refused_by_app_and_key(#[case] needs: &str, #[case] settings: &str, #[case] key: &str) -> Result<(), Refusal> {
    let text = portfolio(&format!(r#""needs":{needs},"settings":{settings}"#));
    let want = Refusal::Duplicate { subject: owner(key)?, by: nebts![Subject::Thing { kind: Kind::App, name: Name::try_new("portfolio")? }] };
    assert_refusals(&text, checked, &[want], "decision: one accessor field holds a need or a setting, never both");
    Ok(())
}

#[test]
fn two_keys_of_one_category_are_refused_for_each_variable_they_share() -> Result<(), Refusal> {
    let refused = |variable: &str| -> Result<Refusal, Refusal> {
        Ok(Refusal::Duplicate { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable.to_owned() }, by: nebts![owner("Jobs")?, owner("jobs")?] })
    };
    let cased = Refusal::Duplicate { subject: owner("Jobs")?, by: nebts![owner("Jobs")?, owner("jobs")?] };
    let want = [refused("ZIRBANA_JOBS_STORE")?, refused("ZIRBANA_JOBS_URL")?, refused("ZIRBANA_JOBS_NAME")?, refused("ZIRBANA_JOBS_TLS")?, cased];
    let text = portfolio(r#""needs":{"jobs":"queue","Jobs":"queue"}"#);
    assert_refusals(&text, checked, &want, "decisions [564] and [628]: a queue gives `STORE`, `URL`, `NAME`, and `TLS`, and decision [272] refuses the two keys, in any order");
    Ok(())
}

#[test]
fn every_key_that_yields_one_variable_is_named_in_its_one_refusal() -> Result<(), Refusal> {
    let text = portfolio(r#""needs":{"db":{"postgres":{}},"dbPool":"queue"},"settings":{"dbPoolUrl":{"setting":"<url>"}}"#);
    let by = nebts![owner("db")?, owner("dbPool")?, owner("dbPoolUrl")?];
    let want = Refusal::Duplicate { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: "ZIRBANA_DB_POOL_URL".to_owned() }, by };
    assert_refusals(&text, checked, &[want], "each refusal by its subjects");
    Ok(())
}

#[rstest]
#[case::of_node(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_rust_files_builds_from(r#"{"files":{"folder":"dist","from":{"rust":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
fn variable_naming_no_setting_of_its_app_is_refused(#[case] source: &str, #[values("{}", r#"{"ApiUrl":{"setting":"<url>"}}"#)] settings: &str) -> Result<(), Refusal> {
    let text = document(&format!(r#"[{{"id":"app:portfolio","source":{source},"settings":{settings}}}]"#));
    let (app, name) = (Id { name: Name::try_new("portfolio")? }, Name::try_new("portfolio")?);
    let want = Refusal::Unresolved { subject: Subject::Variable { app, name: "API_URL".to_owned() }, names: owner("apiUrl")?, within: Box::new(Subject::Thing { kind: Kind::App, name }) };
    assert_refusals(&text, checked, &[want], "`SHAPE.md` section 03.3: `env` names a setting of that app");
    Ok(())
}

#[rstest]
#[case::of_node(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_rust_files_builds_from(r#"{"files":{"folder":"dist","from":{"rust":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
fn variable_naming_a_secret_of_its_app_is_refused(#[case] source: &str) -> Result<(), Refusal> {
    let text = document(&format!(r#"[{{"id":"app:portfolio","source":{source},"settings":{{"apiUrl":"secret"}}}}]"#));
    let subject = Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: "API_URL".to_owned() };
    let want = Refusal::Unhonored { subject, field: Field::Env(Key::try_new("apiUrl")?), by: By::Secret };
    assert_refusals(&text, checked, &[want], "`SHAPE.md` section 03.3: what a build bakes in is public, so `env` names no secret");
    Ok(())
}

#[rstest]
// Decision: `env` maps to a key of that app's `settings`, and `needs` is no such key.
#[case::key_of_its_needs(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","env":{"DB":"db"}}},"needs":{"db":{"postgres":{}}}}]"#, "DB", "db")]
// `SHAPE.md` section 03.3: a setting value of that app.
#[case::setting_of_another_app(
    r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}},
        {"id":"app:api","source":{"node":{"folder":"./apps/api"}},"settings":{"apiUrl":{"setting":"<url>"}}}]"#,
    "API_URL",
    "apiUrl"
)]
fn variable_naming_a_key_that_is_no_setting_of_its_app_is_refused(#[case] apps: &str, #[case] variable: &str, #[case] key: &str) -> Result<(), Refusal> {
    let want = Refusal::Unresolved {
        subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable.to_owned() },
        names: owner(key)?,
        within: Box::new(Subject::Thing { kind: Kind::App, name: Name::try_new("portfolio")? }),
    };
    assert_refusals(&document(apps), checked, &[want], apps);
    Ok(())
}

/// Apps that come nearest a rule of decisions 271, 272, and 340 and of `DESIGN.md` section 05 and break none:
/// - `pooled`: a setting `dbPool` beside a database `db`, whose `ZIRBANA_DB_POOL` is no variable of `db`, and a setting `uploadsUrl` beside a queue
///   named `uploads` under the key `inbox`, since a queue's variables follow its key
/// - `resize`: settings `dbUrl` and `db`, the variable and the key of `pooled`'s database, since each app's names are its own
/// - All three: the named queue `uploads` stated at 7 days once and at its default twice, and `thumbs` at one length in three units, a day of 24
///   hours, each received by one app, `pooled` receiving among one database with no `database`, and `env` naming a plain setting of its app from a
///   node build, a .NET build of an empty default, and a Python build `files` builds from
#[test]
fn apps_nearest_each_rule_are_kept() {
    let apps = r#"[
        {"id":"app:pooled","source":{"node":{"folder":"./apps/pooled","env":{"API_URL":"apiUrl"}}},
         "needs":{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads","retention":"7d"}}}},"thumbs":{"queue":{"name":"thumbs","retention":"7d"}}},
         "settings":{"dbPool":{"setting":"8"},"uploadsUrl":{"setting":"<url>"},"apiUrl":{"setting":"<url>"}}},
        {"id":"app:resize","source":{"dotnet":{"project":"./apps/resize/Resize.csproj","env":{"API_URL":"apiUrl"}}},
         "needs":{"uploads":{"queue":{"name":"uploads"}},"thumbs":{"receive":{"queue":{"queue":{"name":"thumbs","retention":"168h"}}}}},
         "settings":{"dbUrl":{"setting":"<url>"},"db":{"setting":"main"},"apiUrl":{"setting":""}}},
        {"id":"app:docs","source":{"files":{"folder":"dist","from":{"python":{"folder":"./apps/docs","env":{"API_URL":"apiUrl"}}}}},
         "needs":{"outbox":{"queue":{"name":"uploads"}},"thumbs":{"queue":{"name":"thumbs","retention":"P7D"}}},"settings":{"apiUrl":{"setting":"<url>"}}}
    ]"#;
    assert_refusals(&document(apps), checked, &[], "no rule broken");
}

#[test]
fn every_broken_rule_of_every_app_is_reported_together() -> Result<(), Refusal> {
    let text = document(
        r#"[
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/public"}}},
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/manual"}}},
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl","SITE_URL":"siteUrl","STRIPE_KEY":"stripeKey"}}},
         "needs":{"db":{"postgres":{}}},"settings":{"db":{"setting":"main"},"dbUrl":{"setting":"<url>"},"stripeKey":"secret"}},
        {"id":"app:tiler","source":{"rust":{"folder":"./apps/tiler","env":{"TILE_SIZE":"tileSize"}}}}
    ]"#,
    );
    let unset = |app: &str, variable: &str, setting: &str| -> Result<Refusal, Refusal> {
        Ok(Refusal::Unresolved {
            subject: Subject::Variable { app: Id { name: Name::try_new(app)? }, name: variable.to_owned() },
            names: Subject::Owner(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(setting)? }),
            within: Box::new(Subject::Thing { kind: Kind::App, name: Name::try_new(app)? }),
        })
    };
    let portfolio = Id { name: Name::try_new("portfolio")? };
    let want = [
        Refusal::Duplicate { subject: Subject::Thing { kind: Kind::App, name: Name::try_new("docs")? }, by: nebts![Subject::Backend] },
        Refusal::Duplicate { subject: owner("db")?, by: nebts![Subject::Thing { kind: Kind::App, name: portfolio.name.clone() }] },
        Refusal::Duplicate { subject: Subject::Variable { app: portfolio.clone(), name: "ZIRBANA_DB_URL".to_owned() }, by: nebts![owner("db")?, owner("dbUrl")?] },
        unset("portfolio", "API_URL", "apiUrl")?,
        unset("portfolio", "SITE_URL", "siteUrl")?,
        Refusal::Unhonored { subject: Subject::Variable { app: portfolio, name: "STRIPE_KEY".to_owned() }, field: Field::Env(Key::try_new("stripeKey")?), by: By::Secret },
        unset("tiler", "TILE_SIZE", "tileSize")?,
    ];
    assert_refusals(&text, checked, &want, "each rule broken, in any order");
    Ok(())
}

// --- [PROPERTIES]

proptest! {
    /// Every text of a letter, then letters and digits, of any length to past a thousand characters, is a key, kept as written (decision 104).
    #[test]
    fn every_letter_then_letters_and_digits_is_a_key(key in "[A-Za-z][A-Za-z0-9]{0,1100}") {
        // A key that is a keyword or a member of a file (`or`, `toString`) is refused as a key, which `text_no_key_holds_is_refused_as_a_key` holds.
        prop_assume!(!iter::once(key.as_str()).any(|text| matches!(Key::try_new(text), Err(Refusal::Value { .. }))));
        prop_assert_eq!(Key::try_new(key.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(key));
    }

    /// Every text holding one character that is neither an ASCII letter nor an ASCII digit, a control character, a mark, a space, or a character past
    /// ASCII, is refused as written, at its start or after a key's valid opening, so no other rule refuses it first.
    #[test]
    fn every_text_with_a_mark_or_a_space_is_refused_as_a_key(
        head in "(?:[A-Za-z][A-Za-z0-9]{0,8})?",
        mark in prop_oneof![r"[\x00-/:-@\[-`{-\x7f]", r"[\x{80}-\x{10FFFF}]"],
        tail in "[A-Za-z0-9]{0,8}",
    ) {
        let key = format!("{head}{mark}{tail}");
        prop_assert_eq!(Key::try_new(key.as_str()).map(|_| ()), Err(Refusal::Value { rule: Rule::Key, found: key }));
    }

    /// Every text that opens with a digit is refused as a key.
    #[test]
    fn every_text_opening_with_a_digit_is_refused_as_a_key(key in "[0-9][A-Za-z0-9]{0,8}") {
        prop_assert_eq!(Key::try_new(key.as_str()).map(|_| ()), Err(Refusal::Value { rule: Rule::Key, found: key }));
    }

    /// Every name of printable ASCII but `@`, then `@sha256:` and 64 lowercase hexadecimal digits, is a reference, kept as written.
    #[test]
    fn every_name_of_printable_ascii_then_a_sha256_digest_is_a_reference(name in "[!-?A-~]{1,64}", digest in "[0-9a-f]{64}") {
        let reference = format!("{name}@sha256:{digest}");
        prop_assert_eq!(Reference::try_new(reference.as_str()).map(|kept| kept.as_ref().to_owned()), Ok(reference));
    }

    /// For every key of a database in camel case and each of its properties, a setting of that key and that property in camel case yields their
    /// variable, its words joined by `_`, and is refused by it.
    #[test]
    fn every_setting_of_a_database_key_and_its_property_is_refused_by_their_variable(
        head in "[a-z]{1,6}",
        rest in vec("[A-Z][a-z]{1,5}", 0..=2),
        (property, word) in select(&[
            ("HOST", "Host"),
            ("PORT", "Port"),
            ("USER", "User"),
            ("PASSWORD", "Password"),
            ("DATABASE", "Database"),
            ("URL", "Url"),
            ("POOL_URL", "PoolUrl"),
            ("READ_URL", "ReadUrl"),
            ("TLS", "Tls"),
        ][..]),
    ) {
        let words = iter::once(head).chain(rest).collect::<Vec<_>>();
        let (key, variable) = (words.concat(), format!("ZIRBANA_{}_{property}", words.join("_").to_ascii_uppercase()));
        let setting = format!("{key}{word}");
        // A key that is a keyword or a member of a file (`or`, `toString`) is refused as a key, which `text_no_key_holds_is_refused_as_a_key` holds.
        prop_assume!(![key.as_str(), setting.as_str()].into_iter().any(|text| matches!(Key::try_new(text), Err(Refusal::Value { .. }))));
        let text = portfolio(&format!(r#""needs":{{"{key}":{{"postgres":{{}}}}}},"settings":{{"{setting}":{{"setting":"<value>"}}}}"#));
        let by = nebts![owner(&key)?, owner(&setting)?];
        let want = Refusal::Duplicate { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable }, by };
        prop_assert_eq!(checked(&text)?.err(), Some(nev![want]));
    }
}
