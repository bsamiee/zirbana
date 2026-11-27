use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use nonempty_collections::{NEVec, nebts, nev};
use rstest::rstest;
use zirbana_catalog::{Base, Crate, Dotnet, Files, Package, Postgres, Structure};
use zirbana_document::{App, Document, Image, Named, Objects, Process, Queue, Receive, Reference, Request, Schema, Setting, Source, Steady, Stream, given};
use zirbana_types::{By, Days, Duration, Field, Folder, Http, HttpPath, HttpProbe, Id, Key, Kind, Name, Owner, Ready, Refusal, Rule, Signal, Size, Stop, Subject};

use crate::document::{assert_refusals, assert_refused_at, checked, golden, thing};

fn document(apps: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":{apps}}}"#) }

fn queue(name: &str) -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::Backend { name: Name::try_new(name)? })) }

// --- [GOLDEN]

#[test]
fn app_with_every_field_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let week = "7d".parse::<Duration>()?;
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
                        extensions: BTreeSet::from(["vector".to_owned()]),
                        structure: Some(Structure { folder: Folder::try_from(PathBuf::from("./sql"))?, allow: vec!["<hazard>".to_owned()] }),
                    }),
                ),
                (Key::try_new("files")?, Request::Bucket(Objects { public: false, cors: Vec::new(), expire: None, versions: false })),
                (
                    Key::try_new("media")?,
                    Request::Bucket(Objects { public: true, cors: vec!["https://example.com".parse()?, "http://localhost:3000".parse()?], expire: NonZero::new(30).map(Days), versions: true }),
                ),
                (Key::try_new("cache")?, Request::Cache),
                (Key::try_new("sessions")?, Request::Kv),
                (Key::try_new("events")?, Request::Stream(Stream { retention: week })),
                (Key::try_new("jobs")?, Request::Queue(Queue { name: None, retention: week, database: None })),
                (Key::try_new("uploads")?, Request::Receive(Receive { queue: Named { name: Name::try_new("uploads")?, retention: week }, database: None })),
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
                        gpus: None,
                        once: false,
                        keep: Steady {
                            ready: Some(Ready::Http(HttpProbe { http: Http { port: NonZero::new(3000), path: HttpPath::try_new("/health")? }, within: "30s".parse::<Duration>()? })),
                            stop: Stop { signal: Some(Signal::Int), within: "20s".parse::<Duration>()? },
                        },
                    },
                ),
                (
                    Name::try_new("work")?,
                    Process {
                        entry: Some(nev!["node".to_owned(), "dist/work.js".to_owned()]),
                        port: None,
                        memory: None,
                        cpus: None,
                        gpus: NonZero::new(1),
                        once: true,
                        keep: Steady { ready: None, stop: Stop { signal: None, within: "10s".parse::<Duration>()? } },
                    },
                ),
            ]),
        }],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/portfolio/document.json"))?, want, "every field of an app stated, each one left out at its stated default");
    Ok(())
}

#[test]
fn app_of_every_other_source_decodes_as_written() -> Result<(), Box<dyn core::error::Error>> {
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
            app("legacy", Source::Image(Image { reference: Reference::try_new("<registry>/legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08")? }), None)?,
        ],
        ..
    };
    assert_eq!(golden(include_str!("../fixtures/sources/document.json"))?, want, "each source value in its form");
    Ok(())
}

#[test]
fn queues_with_and_without_a_retention_decode_as_written() -> Result<(), Box<dyn core::error::Error>> {
    let queue = |name: Option<&str>, retention: Duration| -> Result<Request, Refusal> { Ok(Request::Queue(Queue { name: name.map(Name::try_new).transpose()?, retention, database: None })) };
    let received = |name: &str, retention: Duration| -> Result<Request, Refusal> { Ok(Request::Receive(Receive { queue: Named { name: Name::try_new(name)?, retention }, database: None })) };
    let (day, week, month) = ("1d".parse::<Duration>()?, "7d".parse::<Duration>()?, "30d".parse::<Duration>()?);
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
        "`queue('uploads', {{ retention }})` and `queue({{ retention }})` beside `queue()`, received as `receive(uploads)` and `receive(queue('thumbs'))`"
    );
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::source_of_two_forms(r#""source":{"node":{"folder":"./web"},"python":{"folder":"./web"}}"#, "apps[0].source")]
#[case::image_by_tag(r#""source":{"image":{"reference":"legacy:1.4"}}"#, "apps[0].source.image.reference")]
#[case::image_digest_of_no_name(r#""source":{"image":{"reference":"@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}"#, "apps[0].source.image.reference")]
#[case::image_digest_one_digit_short(r#""source":{"image":{"reference":"legacy@sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a0"}}"#, "apps[0].source.image.reference")]
#[case::image_digest_in_capitals(r#""source":{"image":{"reference":"legacy@sha256:9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08"}}"#, "apps[0].source.image.reference")]
#[case::image_digest_of_another_algorithm(r#""source":{"image":{"reference":"legacy@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}"#, "apps[0].source.image.reference")]
#[case::word_of_a_request_of_fields(r#""source":{"node":{"folder":"./web"}},"needs":{"db":"postgres"}"#, "apps[0].needs.db")]
#[case::request_of_no_field_holding_fields(r#""source":{"node":{"folder":"./web"}},"needs":{"db":{"cache":{}}}"#, "apps[0].needs.db")]
#[case::queue_stating_nothing(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{}}}"#, "apps[0].needs.jobs.queue")]
#[case::queue_name_of_null(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{"name":null}}}"#, "apps[0].needs.jobs.queue.name")]
#[case::queue_retention_of_null(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{"retention":null}}}"#, "apps[0].needs.jobs.queue.retention")]
#[case::queue_database_of_null(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{"retention":"1d","database":null}}}"#, "apps[0].needs.jobs.queue.database")]
#[case::named_queue_stating_a_database(r#""source":{"node":{"folder":"./web"}},"needs":{"uploads":{"queue":{"name":"uploads","database":"db"}}}"#, "apps[0].needs.uploads.queue")]
#[case::receive_of_a_private_queue(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"receive":{"queue":{"queue":{"retention":"1d"}}}}}"#, "apps[0].needs.jobs.receive.queue")]
#[case::setting_of_no_default(r#""source":{"node":{"folder":"./web"}},"settings":{"logLevel":"setting"}"#, "apps[0].settings.logLevel.setting")]
#[case::secret_holding_a_value(r#""source":{"node":{"folder":"./web"}},"settings":{"logLevel":{"secret":null}}"#, "apps[0].settings.logLevel.secret")]
#[case::process_keep_of_a_start(r#""source":{"node":{"folder":"./web"}},"processes":{"web":{"keep":{"start":"manual"}}}"#, "apps[0].processes.web.keep.start")]
#[case::process_keep_as_a_list(r#""source":{"node":{"folder":"./web"}},"processes":{"web":{"keep":[null,{}]}}"#, "apps[0].processes.web.keep")]
fn refused_app_field_is_named_by_its_path(#[case] fields: &str, #[case] path: &str) {
    assert_refused_at(&document(&format!(r#"[{{"id":"app:portfolio",{fields}}}]"#)), golden, path, "an app's field outside what its schema holds");
}

// --- [RULES]

#[rstest]
#[case::confidential_client_of_a_process("web", &["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS", "CLIENT_ID", "CLIENT_SECRET", "CALLBACK", "SCOPES"])]
#[case::resource_server("api", &["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS"])]
#[case::public_client_of_files("docs", &["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS", "CLIENT_ID", "CALLBACK"])]
fn identity_request_gives_the_variables_of_its_roles(#[case] app: &str, #[case] properties: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let document = golden(include_str!("../fixtures/identity/document.json"))?;
    let stated = document.apps.iter().find(|stated| stated.id.name.as_ref() == app).ok_or("the app of the case")?;
    let given = given(stated).flat_map(|(_, _, _, variables)| variables.into_iter().map(|(_, variable)| variable)).collect::<BTreeSet<_>>();
    let want = properties.iter().map(|property| format!("ZIRBANA_AUTH_{property}")).collect::<BTreeSet<_>>();
    assert_eq!(given, want, "{app}");
    Ok(())
}

#[test]
fn every_broken_rule_of_every_app_is_reported_together() -> Result<(), Refusal> {
    let text = document(
        r#"[
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/public"}}},
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/manual"}}},
        {"id":"app:pg","source":{"files":{"folder":"./apps/pg"}}},
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl","STRIPE_KEY":"stripeKey"}}},
         "needs":{"db":{"postgres":{}},"ledger":{"postgres":{}},"events":{"stream":{}},"cache":"cache","jobs":"queue",
                  "imports":{"queue":{"database":"warehouse"}},"uploads":{"queue":{"name":"uploads","retention":"3d"}}},
         "settings":{"db":{"setting":"main"},"eventsRetention":{"setting":"3d"},"Cache":{"setting":"on"},"stripeKey":"secret"}},
        {"id":"app:resize","source":{"node":{"folder":"./apps/resize"}},
         "needs":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}},"thumbs":{"receive":{"queue":{"queue":{"name":"thumbs"}}}}}},
        {"id":"app:tiler","source":{"rust":{"folder":"./apps/tiler"}},
         "needs":{"thumbs":{"receive":{"queue":{"queue":{"name":"thumbs"}}}},"orders":{"queue":{"name":"orders"}}}}
    ]"#,
    );
    let owner = |app: &str, key: &str| -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id { name: Name::try_new(app)? }, key: Key::try_new(key)? })) };
    let variable = |app: &str, name: &str| -> Result<Subject, Refusal> { Ok(Subject::Variable { app: Id { name: Name::try_new(app)? }, name: name.to_owned() }) };
    let portfolio = thing(Kind::App, "portfolio")?;
    let want = [
        Refusal::Duplicate { subject: thing(Kind::App, "docs")?, by: nebts![Subject::Backend] },
        Refusal::Value { rule: Rule::Identity(Kind::App), found: "app:pg".to_owned() },
        Refusal::Duplicate { subject: owner("portfolio", "db")?, by: nebts![portfolio.clone()] },
        Refusal::Duplicate { subject: variable("portfolio", "ZIRBANA_EVENTS_RETENTION")?, by: nebts![owner("portfolio", "events")?, owner("portfolio", "eventsRetention")?] },
        Refusal::Duplicate { subject: owner("portfolio", "Cache")?, by: nebts![owner("portfolio", "Cache")?, owner("portfolio", "cache")?] },
        Refusal::Unresolved { subject: variable("portfolio", "API_URL")?, names: owner("portfolio", "apiUrl")?, within: Box::new(portfolio.clone()) },
        Refusal::Unhonored { subject: variable("portfolio", "STRIPE_KEY")?, field: Field::Env(Key::try_new("stripeKey")?), by: By::Secret },
        Refusal::Unhonored { subject: owner("portfolio", "jobs")?, field: Field::Database, by: By::Databases },
        Refusal::Unresolved { subject: owner("portfolio", "imports")?, names: owner("portfolio", "warehouse")?, within: Box::new(portfolio) },
        Refusal::Duplicate { subject: queue("uploads")?, by: nebts![owner("portfolio", "uploads")?, owner("resize", "inbox")?] },
        Refusal::Duplicate { subject: queue("thumbs")?, by: nebts![owner("resize", "thumbs")?, owner("tiler", "thumbs")?] },
        Refusal::Unhonored { subject: queue("orders")?, field: Field::Name, by: By::Unreceived },
    ];
    assert_refusals(&text, checked, &want, "each rule broken once, in any order");
    Ok(())
}

#[test]
fn apps_nearest_each_rule_are_kept() {
    let apps = r#"[
        {"id":"app:pg-admin","source":{"files":{"folder":"./apps/pg-admin"}}},
        {"id":"app:pooled","source":{"node":{"folder":"./apps/pooled","env":{"API_URL":"apiUrl"}}},
         "needs":{"db":{"postgres":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads","retention":"7d"}}}},"thumbs":{"queue":{"name":"thumbs","retention":"7d"}}},
         "settings":{"dbPool":{"setting":"8"},"uploadsUrl":{"setting":"<url>"},"apiUrl":{"setting":"<url>"}}},
        {"id":"app:resize","source":{"dotnet":{"project":"./apps/resize/Resize.csproj","env":{"API_URL":"apiUrl"}}},
         "needs":{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"uploads":{"queue":{"name":"uploads"}},
                  "thumbs":{"receive":{"queue":{"queue":{"name":"thumbs","retention":"168h"}},"database":"ledger"}},"imports":{"queue":{"database":"warehouse"}}},
         "settings":{"dbUrl":{"setting":"<url>"},"db":{"setting":"main"},"apiUrl":{"setting":""}}},
        {"id":"app:docs","source":{"files":{"folder":"dist","from":{"python":{"folder":"./apps/docs","env":{"API_URL":"apiUrl"}}}}},
         "needs":{"outbox":{"queue":{"name":"uploads"}},"thumbs":{"queue":{"name":"thumbs","retention":"P7D"}}},"settings":{"apiUrl":{"setting":"<url>"}}}
    ]"#;
    assert_refusals(&document(apps), checked, &[], "no rule broken");
}
