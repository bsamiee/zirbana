//! Shapes of an app: what a writer states under `apps` decodes into the model unchanged, and what a document alone breaks is refused by its subject.

use core::num::NonZero;
use core::{assert_matches, iter};
use std::collections::BTreeMap;

use jiff::ToSpan as _;
use nonempty_collections::{NEVec, nebts, nev};
use proptest::collection::vec;
use proptest::sample::select;
use proptest::{prop_assert_eq, prop_oneof, proptest};
use rstest::rstest;
use zirbana_catalog::{Base, Crate, Dotnet, Files, Package, Postgres, Structure};
use zirbana_document::{App, Document, DocumentError, Image, Objects, Process, Queue, Reference, Request, Schema, Setting, Source};
use zirbana_types::{Attempts, By, Days, Duration, Field, Http, HttpPath, HttpProbe, Id, Keep, Key, Kind, Name, Origin, Owner, Ready, Refusal, Restart, Rule, Signal, Start, Stop, Subject};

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
                    Request::Postgres(Postgres { extensions: vec!["vector".to_owned()], structure: Some(Structure { folder: "./sql".to_owned(), allow: vec!["<hazard>".to_owned()] }) }),
                ),
                (Key::try_new("files")?, Request::Bucket(Objects { .. })),
                (
                    Key::try_new("media")?,
                    Request::Bucket(Objects { public: true, cors: Some(nev!["https://example.com".parse()?, "http://localhost:3000".parse()?]), expire: NonZero::new(30).map(Days), versions: true }),
                ),
                (Key::try_new("cache")?, Request::Cache),
                (Key::try_new("sessions")?, Request::Kv),
                (Key::try_new("events")?, Request::Stream),
                (Key::try_new("jobs")?, Request::Queue(Queue { name: None, retention: Duration::try_from(7.days())? })),
                (Key::try_new("uploads")?, Request::Queue(Queue { name: Some(Name::try_new("uploads")?), retention: Duration::try_from(7.days())? })),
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
                            ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(3000), path: HttpPath::try_new("/health")? }, within: Duration::try_from(30.seconds())? })),
                            stop: Stop { signal: Some(Signal::Int), within: Duration::try_from(20.seconds())? },
                        },
                    },
                ),
                (Name::try_new("work")?, Process { entry: Some("dist/work.js".to_owned()), replicas: NonZero::new(2), .. }),
            ]),
        }],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/portfolio/document.json"))?, want, "the sketch of `SHAPE.md` section 03.3, every field stated");
    Ok(())
}

#[test]
fn queues_with_and_without_a_retention_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let queue = |name: Option<&str>, retention: Duration| -> Result<Request, Refusal> { Ok(Request::Queue(Queue { name: name.map(Name::try_new).transpose()?, retention })) };
    let (day, week, month) = (Duration::try_from(1.day())?, Duration::try_from(7.days())?, Duration::try_from(30.days())?);
    let needs = |entries: Vec<(&str, Request)>| entries.into_iter().map(|(key, request)| Key::try_new(key).map(|key| (key, request))).collect::<Result<BTreeMap<_, _>, _>>();
    let app = |name: &str, requests: BTreeMap<Key, Request>| -> Result<App, Refusal> {
        let source = Source::Base(Base::Node(Package { folder: format!("./apps/{name}"), build: None, cache: Vec::new(), env: BTreeMap::new() }));
        Ok(App { id: Id { name: Name::try_new(name)? }, source, needs: requests, .. })
    };
    let portfolio = needs(vec![("jobs", queue(None, day)?), ("mail", queue(None, week)?), ("uploads", queue(Some("uploads"), month)?)])?;
    let resize = needs(vec![("inbox", queue(Some("uploads"), month)?), ("thumbs", queue(Some("thumbs"), week)?)])?;
    let want = Document { schema: Schema, backend: Name::try_new("studio")?, apps: vec![app("portfolio", portfolio)?, app("resize", resize)?], .. };
    assert_eq!(
        golden(include_str!("../fixtures/queue-retention/document.json"))?,
        want,
        "decision [340]: `queue('uploads', {{ retention }})` and `queue({{ retention }})` beside `queue()` and `queue('thumbs')`"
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
fn stated_source_decodes_as_written(#[case] source: &str, #[case] want: Source) -> Result<(), DocumentError> {
    assert_eq!(stated_sources(source)?, [want], "source: {source}");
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
#[case::name_outside_ascii("legäcy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")]
fn reference_outside_the_rule_is_refused_as_written(#[case] reference: &str) {
    assert_eq!(Reference::try_new(reference).map(|_| ()), Err(Refusal::Value { rule: Rule::Reference, found: reference.to_owned() }), "reference: {reference:?}");
}

#[test]
fn image_without_a_digest_is_refused_at_its_reference_as_its_refusal_alone() {
    let want = "apps[0].source.image.reference: `legacy:1.4` is not an image by digest: a name, then `@sha256:` and 64 lowercase hexadecimal digits at line ";
    let printed = &golden(&document(r#"[{"id":"app:legacy","source":{"image":{"reference":"legacy:1.4"}}}]"#));
    assert_matches!(printed, Err(error) if error.to_string().starts_with(want), "the path and the refusal, nothing between: {printed:?}");
}

#[test]
fn empty_apps_decodes_as_apps_left_out() -> Result<(), DocumentError> {
    let left_out = golden(r#"{"schema":"<version>","backend":"studio"}"#)?;
    assert_eq!(golden(&document("[]"))?, left_out, "decision: `\"apps\": []` equals `apps` left out");
    assert_eq!(left_out.apps, Vec::new(), "no app");
    Ok(())
}

#[rstest]
#[case::needs(r#"{"db":"cache","db":"stream"}"#, "{}", "{}", "apps[0].needs")]
#[case::settings("{}", r#"{"logLevel":{"setting":"info"},"logLevel":"secret"}"#, "{}", "apps[0].settings")]
#[case::processes("{}", "{}", r#"{"web":{"port":3000},"web":{}}"#, "apps[0].processes")]
fn key_repeated_in_one_map_of_an_app_is_refused_at_that_map(#[case] needs: &str, #[case] settings: &str, #[case] processes: &str, #[case] path: &str) {
    let text = portfolio(&format!(r#""needs":{needs},"settings":{settings},"processes":{processes}"#));
    assert_refused_at(&text, golden, path, "decision: a map refuses a repeated key, where serde keeps the last");
}

#[rstest]
#[case::of_node(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl","API_URL":"siteUrl"}}}"#, "apps[0].source.node.env")]
#[case::of_dotnet(r#"{"dotnet":{"project":"./apps/api/Api.csproj","env":{"API_URL":"apiUrl","API_URL":"siteUrl"}}}"#, "apps[0].source.dotnet.env")]
#[case::of_rust(r#"{"rust":{"folder":"./apps/tiler","env":{"API_URL":"apiUrl","API_URL":"siteUrl"}}}"#, "apps[0].source.rust.env")]
#[case::of_the_base_files_builds_from(r#"{"files":{"folder":"dist","from":{"python":{"folder":"./apps/docs","env":{"A":"apiUrl","A":"siteUrl"}}}}}"#, "apps[0].source.files.from.python.env")]
fn variable_repeated_in_a_builds_env_is_refused_at_that_env(#[case] source: &str, #[case] path: &str) {
    assert_refused_at(source, stated_sources, path, "decision: `env` refuses a repeated variable");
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
#[case::bucket_of_no_option(r#"{"bucket":{}}"#, Request::Bucket(Objects { .. }))]
#[case::public_bucket(r#"{"bucket":{"public":true}}"#, Request::Bucket(Objects { public: true, .. }))]
#[case::bucket_kept_a_day(r#"{"bucket":{"expire":"1d"}}"#, Request::Bucket(Objects { expire: Some(Days(NonZero::<u64>::MIN)), .. }))]
#[case::bucket_kept_in_hours_of_whole_days(r#"{"bucket":{"expire":"48h","versions":false}}"#, Request::Bucket(Objects { expire: NonZero::new(2).map(Days), .. }))]
#[case::bucket_for_any_origin(r#"{"bucket":{"cors":["*"]}}"#, Request::Bucket(Objects { cors: Some(nev![Origin::try_new("*".to_owned())?]), .. }))]
#[case::cache(r#""cache""#, Request::Cache)]
#[case::kept_key_value(r#""kv""#, Request::Kv)]
#[case::stream(r#""stream""#, Request::Stream)]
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
fn time_of_no_whole_days_is_refused_by_its_canonical_text(#[case] span: jiff::Span, #[case] canonical: &str) {
    assert_eq!(Days::try_from(span), Err(Refusal::Value { rule: Rule::Days, found: canonical.to_owned() }), "decision [467]: {canonical}");
}

/// A queue's retention, 7 days where unstated (decisions 99 and 340), on a queue its app alone holds where it states no name, and the backend's under its name.
#[rstest]
#[case::private_at_its_default(r#""queue""#, None, 168)]
#[case::private_with_a_retention(r#"{"queue":{"retention":"1d"}}"#, None, 24)]
#[case::private_with_a_retention_in_hours(r#"{"queue":{"retention":"36h"}}"#, None, 36)]
#[case::named_at_its_default(r#"{"queue":{"name":"uploads"}}"#, Some("uploads"), 168)]
#[case::named_with_a_retention(r#"{"queue":{"name":"uploads","retention":"30d"}}"#, Some("uploads"), 720)]
fn stated_queue_decodes_with_its_retention(#[case] request: &str, #[case] name: Option<&str>, #[case] hours: i64) -> Result<(), Box<dyn core::error::Error>> {
    let want = Request::Queue(Queue { name: name.map(Name::try_new).transpose()?, retention: Duration::try_from(hours.hours())? });
    assert_eq!(stated_requests(&format!(r#"{{"jobs":{request}}}"#))?, [want], "request: {request}");
    Ok(())
}

#[rstest]
#[case::plain(r#"{"setting":"info"}"#, Setting::Plain("info".to_owned()))]
#[case::plain_of_empty_text(r#"{"setting":""}"#, Setting::Plain(String::new()))]
#[case::secret(r#""secret""#, Setting::Secret)]
fn stated_setting_decodes_as_written(#[case] setting: &str, #[case] want: Setting) -> Result<(), DocumentError> {
    assert_eq!(stated_settings(&format!(r#"{{"logLevel":{setting}}}"#))?, [want], "setting: {setting}");
    Ok(())
}

#[rstest]
#[case::stating_nothing("{}", Process { .. })]
#[case::entry(r#"{"entry":"dist/server.js"}"#, Process { entry: Some("dist/server.js".to_owned()), .. })]
#[case::lowest_port(r#"{"port":1}"#, Process { port: NonZero::new(1), .. })]
#[case::highest_port(r#"{"port":65535}"#, Process { port: NonZero::new(65_535), .. })]
#[case::one_replica(r#"{"replicas":1}"#, Process { replicas: NonZero::new(1), .. })]
#[case::three_replicas(r#"{"replicas":3}"#, Process { replicas: NonZero::new(3), .. })]
#[case::most_replicas(r#"{"replicas":65535}"#, Process { replicas: Some(NonZero::<u16>::MAX), .. })]
#[case::kept(r#"{"keep":{"restart":"never"}}"#, Process { keep: Keep { restart: Some(Restart::Never), ..Keep::default() }, .. })]
fn stated_process_decodes_as_written(#[case] process: &str, #[case] want: Process) -> Result<(), DocumentError> {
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

#[test]
fn empty_text_is_refused_as_a_key() {
    assert_eq!(Key::try_new("").map(|_| ()), Err(Refusal::Value { rule: Rule::Key, found: String::new() }), "decision [104]: a key opens with a letter");
}

#[test]
fn identity_of_an_app_reads_its_kind_and_name() -> Result<(), Box<dyn core::error::Error>> {
    assert_eq!("app:portfolio".parse::<Id<{ Kind::App }>>()?.name.as_ref(), "portfolio", "decision [100]: `app:` and the app's name, as written");
    Ok(())
}

#[rstest]
#[case::of_a_container("container:portfolio", Rule::Identity(Kind::App), "container:portfolio")]
#[case::without_its_kind("portfolio", Rule::Identity(Kind::App), "portfolio")]
#[case::with_its_kind_capitalized("App:portfolio", Rule::Identity(Kind::App), "App:portfolio")]
#[case::with_another_separator("app.portfolio", Rule::Identity(Kind::App), "app.portfolio")]
#[case::with_a_refused_name("app:Portfolio", Rule::Name, "Portfolio")]
fn identity_of_another_kind_or_none_is_refused_as_written(#[case] id: &str, #[case] rule: Rule, #[case] found: &str) {
    assert_eq!(id.parse::<Id<{ Kind::App }>>().map(|_| ()), Err(Refusal::Value { rule, found: found.to_owned() }), "id: {id}");
}

// --- [REFUSED]

#[rstest]
#[case::apps_as_a_map(r#"{"portfolio":{"source":{"node":{"folder":"./apps/portfolio"}}}}"#, "apps")]
#[case::app_without_identity(r#"[{"source":{"node":{"folder":"./apps/portfolio"}}}]"#, "apps[0]")]
#[case::app_without_source(r#"[{"id":"app:portfolio"}]"#, "apps[0]")]
#[case::app_with_a_containers_identity(r#"[{"id":"container:portfolio","source":{"node":{"folder":"./apps/portfolio"}}}]"#, "apps[0].id")]
#[case::app_naming_a_machine(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},"machine":"machine:web"}]"#, "apps[0].machine")]
#[case::second_app_at_its_index(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}}},{"id":"app:docs","source":{}}]"#, "apps[1].source")]
#[case::app_as_a_list(r#"[["app:portfolio",{"node":{"folder":"./apps/portfolio"}},{},{},{}]]"#, "apps[0]")]
fn refused_app_is_named_by_its_path(#[case] apps: &str, #[case] path: &str) { assert_refused_at(&document(apps), golden, path, "apps"); }

#[rstest]
#[case::no_form("{}", "apps[0].source")]
#[case::form_outside_its_words(r#"{"java":{"folder":"./apps/portfolio"}}"#, "apps[0].source")]
#[case::form_as_a_bare_word(r#""node""#, "apps[0].source")]
#[case::form_as_a_number("0", "apps[0].source")]
#[case::node_without_folder(r#"{"node":{}}"#, "apps[0].source.node")]
#[case::dotnet_without_project(r#"{"dotnet":{}}"#, "apps[0].source.dotnet")]
#[case::dotnet_naming_a_folder(r#"{"dotnet":{"project":"./apps/api/Api.csproj","folder":"./apps/api"}}"#, "apps[0].source.dotnet.folder")]
#[case::rust_without_folder(r#"{"rust":{"bin":"tiler"}}"#, "apps[0].source.rust")]
#[case::install_of_rust(r#"{"rust":{"folder":"./apps/tiler","install":["cargo","fetch"]}}"#, "apps[0].source.rust.install")]
#[case::build_of_dotnet_of_no_word(r#"{"dotnet":{"project":"./apps/api/Api.csproj","build":[]}}"#, "apps[0].source.dotnet.build")]
#[case::build_of_rust_of_no_word(r#"{"rust":{"folder":"./apps/tiler","build":[]}}"#, "apps[0].source.rust.build")]
#[case::variable_of_dotnet_naming_no_key(r#"{"dotnet":{"project":"./apps/api/Api.csproj","env":{"API_URL":"api-url"}}}"#, "apps[0].source.dotnet.env.API_URL")]
#[case::variable_of_rust_naming_no_key(r#"{"rust":{"folder":"./apps/tiler","env":{"API_URL":"api-url"}}}"#, "apps[0].source.rust.env.API_URL")]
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
#[case::files_without_folder(r#"{"files":{"from":{"node":{"folder":"./apps/docs"}}}}"#, "apps[0].source.files")]
#[case::image_without_reference(r#"{"image":{}}"#, "apps[0].source.image")]
#[case::binary_of_node(r#"{"node":{"folder":"./apps/portfolio","bin":"portfolio"}}"#, "apps[0].source.node.bin")]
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
fn refused_source_is_named_by_its_path(#[case] source: &str, #[case] path: &str) { assert_refused_at(source, stated_sources, path, "source"); }

#[rstest]
#[case::needs_as_a_list(r#"["cache"]"#, "apps[0].needs")]
#[case::request_outside_its_words(r#"{"db":"database"}"#, "apps[0].needs.db")]
#[case::request_of_a_boolean(r#"{"db":true}"#, "apps[0].needs.db")]
#[case::part_outside_its_words(r#"{"db":{"database":{}}}"#, "apps[0].needs.db")]
#[case::cache_holding_fields(r#"{"db":{"cache":{}}}"#, "apps[0].needs.db")]
#[case::stream_holding_fields(r#"{"db":{"stream":{}}}"#, "apps[0].needs.db")]
#[case::kv_holding_fields(r#"{"sessions":{"kv":{}}}"#, "apps[0].needs.sessions")]
#[case::kv_capitalized(r#"{"sessions":"KV"}"#, "apps[0].needs.sessions")]
#[case::postgres_as_a_list(r#"{"db":{"postgres":[[],null]}}"#, "apps[0].needs.db.postgres")]
#[case::shared_queue_as_a_list(r#"{"uploads":{"queue":["uploads"]}}"#, "apps[0].needs.uploads.queue")]
#[case::shared_queue_with_a_field_it_does_not_hold(r#"{"uploads":{"queue":{"name":"uploads","port":5432}}}"#, "apps[0].needs.uploads.queue.port")]
#[case::key_with_a_hyphen(r#"{"db-main":{"postgres":{}}}"#, "apps[0].needs.db-main")]
#[case::extensions_as_one_text(r#"{"db":{"postgres":{"extensions":"vector"}}}"#, "apps[0].needs.db.postgres.extensions")]
#[case::structure_as_a_list(r#"{"db":{"postgres":{"structure":["./sql",[]]}}}"#, "apps[0].needs.db.postgres.structure")]
#[case::structure_without_folder(r#"{"db":{"postgres":{"structure":{"allow":["<hazard>"]}}}}"#, "apps[0].needs.db.postgres.structure")]
#[case::allow_as_one_text(r#"{"db":{"postgres":{"structure":{"folder":"./sql","allow":"<hazard>"}}}}"#, "apps[0].needs.db.postgres.structure.allow")]
#[case::structure_with_a_field_it_does_not_hold(r#"{"db":{"postgres":{"structure":{"folder":"./sql","hazards":[]}}}}"#, "apps[0].needs.db.postgres.structure.hazards")]
#[case::request_with_an_identity(r#"{"db":{"postgres":{"id":"portfolio.db"}}}"#, "apps[0].needs.db.postgres.id")]
#[case::request_with_a_major(r#"{"db":{"postgres":{"major":19}}}"#, "apps[0].needs.db.postgres.major")]
#[case::request_with_a_port(r#"{"db":{"postgres":{"port":5432}}}"#, "apps[0].needs.db.postgres.port")]
#[case::shared_queue_with_a_refused_name(r#"{"uploads":{"queue":{"name":"Uploads"}}}"#, "apps[0].needs.uploads.queue.name")]
#[case::postgres_as_a_bare_word(r#"{"db":"postgres"}"#, "apps[0].needs.db")]
// A bucket takes options (decision 464), so it is a record as `postgres` is, and a bare word where no form takes no field (decision 101).
#[case::bucket_as_a_bare_word(r#"{"files":"bucket"}"#, "apps[0].needs.files")]
#[case::bucket_with_a_field_it_does_not_hold(r#"{"files":{"bucket":{"region":"eu"}}}"#, "apps[0].needs.files.bucket.region")]
#[case::bucket_as_a_list(r#"{"files":{"bucket":[true]}}"#, "apps[0].needs.files.bucket")]
#[case::public_as_text(r#"{"files":{"bucket":{"public":"yes"}}}"#, "apps[0].needs.files.bucket.public")]
#[case::versions_of_null(r#"{"files":{"bucket":{"versions":null}}}"#, "apps[0].needs.files.bucket.versions")]
#[case::cors_of_no_origin(r#"{"files":{"bucket":{"cors":[]}}}"#, "apps[0].needs.files.bucket.cors")]
#[case::cors_as_one_origin(r#"{"files":{"bucket":{"cors":"*"}}}"#, "apps[0].needs.files.bucket.cors")]
#[case::origin_with_no_scheme(r#"{"files":{"bucket":{"cors":["*","example.com"]}}}"#, "apps[0].needs.files.bucket.cors[1]")]
#[case::origin_with_a_path(r#"{"files":{"bucket":{"cors":["https://example.com/app"]}}}"#, "apps[0].needs.files.bucket.cors[0]")]
#[case::origin_of_port_zero(r#"{"files":{"bucket":{"cors":["http://localhost:0"]}}}"#, "apps[0].needs.files.bucket.cors[0]")]
#[case::expire_of_no_whole_days(r#"{"files":{"bucket":{"expire":"36h"}}}"#, "apps[0].needs.files.bucket.expire")]
#[case::expire_of_a_day_and_a_second(r#"{"files":{"bucket":{"expire":"1d 1s"}}}"#, "apps[0].needs.files.bucket.expire")]
#[case::expire_of_zero(r#"{"files":{"bucket":{"expire":"0d"}}}"#, "apps[0].needs.files.bucket.expire")]
#[case::expire_in_months(r#"{"files":{"bucket":{"expire":"1mo"}}}"#, "apps[0].needs.files.bucket.expire")]
#[case::expire_as_a_count_of_days(r#"{"files":{"bucket":{"expire":30}}}"#, "apps[0].needs.files.bucket.expire")]
#[case::queue_holding_neither_name_nor_retention(r#"{"jobs":{"queue":{}}}"#, "apps[0].needs.jobs.queue")]
#[case::retention_of_zero(r#"{"jobs":{"queue":{"retention":"0s"}}}"#, "apps[0].needs.jobs.queue.retention")]
#[case::retention_in_months(r#"{"uploads":{"queue":{"name":"uploads","retention":"1mo"}}}"#, "apps[0].needs.uploads.queue.retention")]
#[case::retention_of_a_number(r#"{"jobs":{"queue":{"retention":7}}}"#, "apps[0].needs.jobs.queue.retention")]
#[case::no_part_under_a_key(r#"{"db":{}}"#, "apps[0].needs.db")]
fn refused_request_is_named_by_its_path(#[case] needs: &str, #[case] path: &str) { assert_refused_at(needs, stated_requests, path, "needs"); }

#[rstest]
#[case::default_without_its_word(r#"{"logLevel":"info"}"#, "apps[0].settings.logLevel")]
#[case::setting_outside_its_words(r#"{"logLevel":{"value":"info"}}"#, "apps[0].settings.logLevel")]
#[case::no_form_under_a_key(r#"{"logLevel":{}}"#, "apps[0].settings.logLevel")]
#[case::setting_without_default(r#"{"logLevel":"setting"}"#, "apps[0].settings.logLevel")]
#[case::secret_in_capitals(r#"{"logLevel":"Secret"}"#, "apps[0].settings.logLevel")]
#[case::secret_holding_a_value(r#"{"logLevel":{"secret":null}}"#, "apps[0].settings.logLevel")]
#[case::default_of_a_number(r#"{"logLevel":{"setting":3}}"#, "apps[0].settings.logLevel.setting")]
#[case::default_of_null(r#"{"logLevel":{"setting":null}}"#, "apps[0].settings.logLevel.setting")]
#[case::key_with_an_underscore(r#"{"log_level":{"setting":"info"}}"#, "apps[0].settings.log_level")]
fn refused_setting_is_named_by_its_path(#[case] settings: &str, #[case] path: &str) { assert_refused_at(settings, stated_settings, path, "settings"); }

#[rstest]
#[case::two_forms_of_a_source(document(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"},"python":{"folder":"./apps/portfolio"}}}]"#), "apps[0].source", "a source:")]
#[case::two_parts_under_one_key(portfolio(r#""needs":{"db":{"postgres":{},"queue":{"name":"jobs"}}}"#), "apps[0].needs.db", "a request:")]
#[case::one_form_of_a_setting_twice(portfolio(r#""settings":{"logLevel":{"setting":"info","setting":"warn"}}"#), "apps[0].settings.logLevel", "a setting:")]
fn second_key_of_a_value_with_forms_is_refused_by_what_the_value_expects(#[case] text: String, #[case] path: &str, #[case] value: &str) {
    let expected = format!("invalid length 2, expected {value}");
    let refused = &golden(&text);
    assert!(
        matches!(refused, Err(DocumentError::Shape(error)) if error.path().to_string() == path && error.inner().to_string().starts_with(&expected)),
        "decision [101]: one key holds a form's fields, where serde_json names a second a trailing comma: {refused:?}"
    );
}

#[rstest]
#[case::port_zero(r#"{"web":{"port":0}}"#, "apps[0].processes.web.port")]
#[case::port_above_the_highest(r#"{"web":{"port":65536}}"#, "apps[0].processes.web.port")]
#[case::negative_port(r#"{"web":{"port":-1}}"#, "apps[0].processes.web.port")]
#[case::no_replicas(r#"{"work":{"replicas":0}}"#, "apps[0].processes.work.replicas")]
#[case::replicas_past_the_most(r#"{"work":{"replicas":65536}}"#, "apps[0].processes.work.replicas")]
#[case::negative_replicas(r#"{"work":{"replicas":-1}}"#, "apps[0].processes.work.replicas")]
#[case::process_as_a_list(r#"{"web":[null,3000,1,null]}"#, "apps[0].processes.web")]
#[case::keep_as_a_list(r#"{"web":{"keep":[null,"always",null,null,null]}}"#, "apps[0].processes.web.keep")]
#[case::process_on_a_machine(r#"{"web":{"on":"machine:web"}}"#, "apps[0].processes.web.on")]
#[case::process_with_a_lifetime(r#"{"web":{"lifetime":"stable"}}"#, "apps[0].processes.web.lifetime")]
#[case::keep_outside_its_words(r#"{"web":{"keep":{"restart":"on_failure"}}}"#, "apps[0].processes.web.keep.restart")]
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
fn one_shared_request_in_two_apps_is_kept_under_each_key(#[case] second: &str) -> Result<(), Box<dyn core::error::Error>> {
    let text = document(&format!(
        r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"uploads":{{"queue":{{"name":"uploads"}}}}}}}},
            {{"id":"app:resize","source":{{"node":{{"folder":"./apps/resize"}}}},"needs":{{"{second}":{{"queue":{{"name":"uploads"}}}}}}}}]"#
    ));
    let uploads = || -> Result<Request, Box<dyn core::error::Error>> { Ok(Request::Queue(Queue { name: Some(Name::try_new("uploads")?), retention: Duration::try_from(7.days())? })) };
    let want = vec![BTreeMap::from([(Key::try_new("uploads")?, uploads()?)]), BTreeMap::from([(Key::try_new(second)?, uploads()?)])];
    let got = golden(&text)?.apps.into_iter().map(|app| app.needs).collect::<Vec<_>>();
    assert_eq!(got, want, "`SHAPE.md` section 03.3: a second app shares a named request by passing that same value: {text}");
    Ok(())
}

/// A document of apps `portfolio`, `resize`, and `docs`, each requesting the named queue `uploads` under its own key with this request's fields beside
/// its name.
fn uploads_in_three_apps(fields: [&str; 3]) -> String {
    let [portfolio, resize, docs] = fields.map(|fields| format!(r#"{{"queue":{{"name":"uploads"{fields}}}}}"#));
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

#[rstest]
#[case::stated_once_and_its_default_twice([r#","retention":"7d""#, "", ""])]
#[case::one_length_in_two_units([r#","retention":"7d""#, r#","retention":"168h""#, r#","retention":"P7D""#])]
fn one_named_queue_stated_with_one_retention_is_kept(#[case] fields: [&str; 3]) {
    assert_refusals(&uploads_in_three_apps(fields), checked, &[], "decision [340]: 7 days where unstated, a day of 24 hours");
}

/// Each setting beside each property of each category is `tests/src/catalog.rs`'s, and these rows hold what it does not: a secret, a shared queue
/// by its key, and two needs whose words join.
#[rstest]
#[case::secret_and_url_of_a_database(r#"{"db":{"postgres":{}}}"#, r#"{"dbUrl":"secret"}"#, "ZIRBANA_DB_URL", ["db", "dbUrl"])]
#[case::setting_and_url_of_a_shared_queue_by_its_key(r#"{"uploads":{"queue":{"name":"inbox"}}}"#, r#"{"uploadsUrl":{"setting":"<url>"}}"#, "ZIRBANA_UPLOADS_URL", ["uploads", "uploadsUrl"])]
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
#[case::pool_without_its_url(r#"{"db":{"postgres":{}}}"#, r#"{"dbPool":{"setting":"8"}}"#)]
#[case::shared_queue_whose_name_is_not_its_key(r#"{"inbox":{"queue":{"name":"uploads"}}}"#, r#"{"uploadsUrl":{"setting":"<url>"}}"#)]
fn keys_of_one_app_that_yield_distinct_variables_are_kept(#[case] needs: &str, #[case] settings: &str) {
    let text = portfolio(&format!(r#""needs":{needs},"settings":{settings}"#));
    assert_refusals(&text, checked, &[], "each refusal by its subjects");
}

#[rstest]
#[case::need_and_setting(r#"{"db":{"postgres":{}}}"#, r#"{"Db":{"setting":"main"}}"#, "Db", ["Db", "db"])]
#[case::two_needs_of_two_categories(r#"{"DB":{"bucket":{}},"Db":"cache"}"#, "{}", "DB", ["DB", "Db"])]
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

#[rstest]
#[case::one_variable("dbUrl")]
#[case::one_key("db")]
fn keys_of_two_apps_that_yield_one_variable_or_share_a_key_are_kept(#[case] setting: &str) {
    let text = document(&format!(
        r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./apps/portfolio"}}}},"needs":{{"db":{{"postgres":{{}}}}}}}},
            {{"id":"app:resize","source":{{"node":{{"folder":"./apps/resize"}}}},"settings":{{"{setting}":{{"setting":"<url>"}}}}}}]"#
    ));
    assert_refusals(&text, checked, &[], "`DESIGN.md` section 05: the namespace of variables and of accessor fields is one app's");
}

#[test]
fn two_keys_of_one_category_are_refused_for_each_variable_they_share() -> Result<(), Refusal> {
    let refused = |variable: &str| -> Result<Refusal, Refusal> {
        Ok(Refusal::Duplicate { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable.to_owned() }, by: nebts![owner("Jobs")?, owner("jobs")?] })
    };
    let cased = Refusal::Duplicate { subject: owner("Jobs")?, by: nebts![owner("Jobs")?, owner("jobs")?] };
    let want = [refused("ZIRBANA_JOBS_STORE")?, refused("ZIRBANA_JOBS_URL")?, refused("ZIRBANA_JOBS_NAME")?, cased];
    let text = portfolio(r#""needs":{"jobs":"queue","Jobs":"queue"}"#);
    assert_refusals(&text, checked, &want, "`DESIGN.md` section 05: a queue gives `STORE`, `URL`, and `NAME`, and decision [272] refuses the two keys, in any order");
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
#[case::of_python(r#"{"python":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_dotnet(r#"{"dotnet":{"project":"./apps/portfolio/Portfolio.csproj","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_rust(r#"{"rust":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_node_files_builds_from(r#"{"files":{"folder":"dist","from":{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
#[case::of_python_files_builds_from(r#"{"files":{"folder":"dist","from":{"python":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
#[case::of_dotnet_files_builds_from(r#"{"files":{"folder":"dist","from":{"dotnet":{"project":"./apps/portfolio/Portfolio.csproj","env":{"API_URL":"apiUrl"}}}}}"#)]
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

#[rstest]
#[case::of_node(r#"{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_dotnet(r#"{"dotnet":{"project":"./apps/portfolio/Portfolio.csproj","env":{"API_URL":"apiUrl"}}}"#)]
#[case::of_the_base_files_builds_from(r#"{"files":{"folder":"dist","from":{"python":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl"}}}}}"#)]
fn variable_naming_a_plain_setting_of_its_app_is_kept(#[case] source: &str, #[values("<url>", "")] default: &str) {
    let text = document(&format!(r#"[{{"id":"app:portfolio","source":{source},"settings":{{"apiUrl":{{"setting":"{default}"}}}}}}]"#));
    assert_refusals(&text, checked, &[], "each refusal by its subjects");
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
    /// Every text of a letter, then letters and digits, is a key, kept as written.
    #[test]
    fn every_letter_then_letters_and_digits_is_a_key(key in "[A-Za-z][A-Za-z0-9]{0,80}") {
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
        (property, word) in select(&[("HOST", "Host"), ("PORT", "Port"), ("USER", "User"), ("PASSWORD", "Password"), ("DATABASE", "Database"), ("URL", "Url"), ("POOL_URL", "PoolUrl")][..]),
    ) {
        let words = iter::once(head).chain(rest).collect::<Vec<_>>();
        let (key, variable) = (words.concat(), format!("ZIRBANA_{}_{property}", words.join("_").to_ascii_uppercase()));
        let setting = format!("{key}{word}");
        let text = portfolio(&format!(r#""needs":{{"{key}":{{"postgres":{{}}}}}},"settings":{{"{setting}":{{"setting":"<value>"}}}}"#));
        let by = nebts![owner(&key)?, owner(&setting)?];
        let want = Refusal::Duplicate { subject: Subject::Variable { app: Id { name: Name::try_new("portfolio")? }, name: variable }, by };
        assert_refusals(&text, checked, &[want], "each refusal by its subjects");
    }
}
