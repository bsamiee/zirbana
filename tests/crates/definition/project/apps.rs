use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::nebts;
use rstest::rstest;
use serde_json::{Value, json};
use zirbana::app::process::{Lifecycle, Once, Process, Stop};
use zirbana::errors::{By, Field, Refusal, Subject};
use zirbana::names::{Key, Name};
use zirbana::project::Project;
use zirbana::quantities::Duration;
use zirbana::reference::{Id, Kind, Owner, ProcessReference};
use zirbana::resource::Request;
use zirbana::resource::bucket::Bucket;
use zirbana::resource::connection::Encoding;
use zirbana::resource::identity::ClientType;
use zirbana::resource::queue::{Named, Queue, Receive};
use zirbana::resource::stream::Stream;

use crate::assert_refused_at;
use crate::fixtures::{decode, project, thing};
use crate::refusals::{assert_refusals, checked};

fn document(apps: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":{apps}}}"#) }

// --- [DEFAULTS]

#[rstest]
#[case::queue_as_its_word(r#""queue""#, || Ok(Request::Queue(Queue::Private { retention: seven_days(), database: None })))]
#[case::received_queue_of_no_retention(
    r#"{"receive":{"queue":{"queue":{"name":"uploads"}}}}"#,
    || Ok(Request::Receive(Receive { queue: Named { name: Name::try_new("uploads")?, retention: seven_days() }, database: None }))
)]
#[case::receiving_reused_queue_keeps_identity_and_leaves_sender_database_with_sender(
    r#"{"receive":{"queue":{"queue":{"name":"uploads","from":{"postgres":{}}}}}}"#,
    || Ok(Request::Receive(Receive { queue: Named { name: Name::try_new("uploads")?, retention: seven_days() }, database: None }))
)]
#[case::stream_of_no_retention(r#"{"stream":{}}"#, || Ok(Request::Stream(Stream { retention: seven_days(), from: None })))]
#[case::bucket_of_no_option(r#"{"bucket":{}}"#, || Ok(Request::Bucket(Bucket { name: None, public: false, expire: None, lock: false })))]
fn request_stating_none_of_its_options_takes_each_default(#[case] request: &str, #[case] want: fn() -> Result<Request, Refusal>) -> Result<(), Box<dyn core::error::Error>> {
    let text = document(&format!(r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./web"}}}},"needs":{{"jobs":{request}}}}}]"#));
    let document = decode(&text)?;
    let needs = document.apps.iter().flat_map(|app| app.needs.iter().map(move |(key, need)| (app.id.name().as_ref(), key.as_ref(), need))).collect::<Vec<_>>();
    let want = want()?;
    assert_eq!(needs, vec![("portfolio", "jobs", &want)], "{request}");
    Ok(())
}

const fn seven_days() -> Duration { Duration::from_secs(const { NonZero::new(604_800).unwrap() }) }

#[test]
fn process_wire_preserves_continuous_release_and_database_seed_execution() -> Result<(), Box<dyn core::error::Error>> {
    let text = document(
        r#"[{"id":"app:portfolio","source":{"node":{"folder":"./web"}},"needs":{"ledger":{"postgres":{}}},
        "processes":{"work":{},"web":{"once":false,"port":8317},"publish":{"once":true},"initial":{"once":{"seed":{"database":"ledger"}}}}}]"#,
    );
    let project = project(&text)?;
    let portfolio = Name::try_new("portfolio")?;
    let app = project.app(&portfolio).ok_or("portfolio")?;
    let document = project.document();
    let mut written = Vec::new();
    document.write_json(&mut written)?;
    let json: Value = zirbana::decoding::read(&written)?;
    let processes = app.processes().collect::<Vec<_>>();
    let work = Process { once: Once::Continuous, keep: Lifecycle { ready: None, stop: Stop { signal: None, within: Duration::from_secs(const { NonZero::new(10).unwrap() }) } }, .. };
    let expected = [
        ("initial", Once::Seed { database: Key::try_new("ledger")? }, None, Some(json!({"seed":{"database":"ledger"}}))),
        ("publish", Once::Release, None, Some(json!(true))),
        ("web", Once::Continuous, Some(8317), Some(json!(false))),
        ("work", Once::Continuous, None, Some(json!(false))),
    ];
    let states = processes
        .iter()
        .map(|(name, process)| (name.as_ref(), process.once.clone(), app.serving_port(process).map(NonZero::get), json.pointer(&format!("/apps/0/processes/{name}/once")).cloned()))
        .collect::<Vec<_>>();
    assert_eq!(states, expected, "{text}");
    let restored = Project::from_json(&written)?;
    assert_eq!(restored.app(&portfolio), Some(app), "{text}");
    assert_eq!(processes.iter().find(|(name, _)| name.as_ref() == "work").map(|(_, process)| *process), Some(&work));
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::source_of_two_forms(r#""source":{"node":{"folder":"./web"},"python":{"folder":"./web"}}"#, "apps[0].source", "invalid length 2, expected a source")]
#[case::image_digest_in_capitals(
    r#""source":{"image":{"reference":"legacy@sha256:9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08"}}"#,
    "apps[0].source.image.reference",
    "`legacy@sha256:"
)]
#[case::image_digest_of_another_algorithm(
    r#""source":{"image":{"reference":"legacy@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a089f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}"#,
    "apps[0].source.image.reference",
    "`legacy@sha512:"
)]
#[case::word_of_a_request_of_fields(r#""source":{"node":{"folder":"./web"}},"needs":{"db":"postgres"}"#, "apps[0].needs.db", "invalid type: string \"postgres\"")]
#[case::request_of_no_field_holding_fields(r#""source":{"node":{"folder":"./web"}},"needs":{"db":{"cache":{}}}"#, "apps[0].needs.db", "invalid type: map")]
#[case::queue_stating_nothing(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{}}}"#, "apps[0].needs.jobs.queue", "`{}` is not a queue")]
#[case::queue_name_of_null(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{"name":null}}}"#, "apps[0].needs.jobs.queue.name", "invalid type: null")]
#[case::queue_retention_of_null(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{"retention":null}}}"#, "apps[0].needs.jobs.queue.retention", "invalid type: null")]
#[case::queue_database_of_null(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{"retention":"1d","database":null}}}"#, "apps[0].needs.jobs.queue.database", "invalid type: null")]
#[case::stream_explicit_null_publisher(r#""source":{"node":{"folder":"./web"}},"needs":{"events":{"stream":{"from":null}}}"#, "apps[0].needs.events.stream.from", "invalid type: null")]
#[case::identity_callback_query(
    r#""source":{"files":{"folder":"./web"}},"needs":{"login":{"identity":{"callback":"/auth?source=guide"}}}"#,
    "apps[0].needs.login.identity.callback",
    "`/auth?source=guide` is not a route path from `/` without a query string"
)]
#[case::named_queue_stating_a_database(
    r#""source":{"node":{"folder":"./web"}},"needs":{"uploads":{"queue":{"name":"uploads","database":"db"}}}"#,
    "apps[0].needs.uploads.queue",
    "`uploads` holds a `database`, naming a queue, whose home is its receiving app's database"
)]
#[case::receive_of_a_private_queue(
    r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"receive":{"queue":{"queue":{"retention":"1d"}}}}}"#,
    "apps[0].needs.jobs.receive.queue",
    "missing field `name`"
)]
#[case::setting_of_no_default(r#""source":{"node":{"folder":"./web"}},"settings":{"logLevel":"setting"}"#, "apps[0].settings.logLevel.setting", "invalid type: unit variant")]
#[case::setting_value_holding_a_nul(r#""source":{"node":{"folder":"./web"}},"settings":{"logLevel":{"setting":"in\u0000fo"}}"#, "apps[0].settings.logLevel.setting", "`in\0fo` is not text")]
#[case::secret_holding_a_value(r#""source":{"node":{"folder":"./web"}},"settings":{"logLevel":{"secret":null}}"#, "apps[0].settings.logLevel.secret", "invalid type: map")]
#[case::process_entry_word_holding_a_nul(r#""source":{"node":{"folder":"./web"}},"processes":{"web":{"entry":["serve","a\u0000b"]}}"#, "apps[0].processes.web.entry[1]", "`a\0b` is not text")]
#[case::process_keep_of_a_start(r#""source":{"node":{"folder":"./web"}},"processes":{"web":{"keep":{"start":"manual"}}}"#, "apps[0].processes.web.keep.start", "unknown field `start`")]
#[case::process_keep_as_a_list(r#""source":{"node":{"folder":"./web"}},"processes":{"web":{"keep":[null,{}]}}"#, "apps[0].processes.web.keep", "invalid type: sequence")]
#[case::base_folder_holding_a_nul(r#""source":{"node":{"folder":"./w\u0000eb"}}"#, "apps[0].source.node.folder", "`./w\0eb` is not a folder")]
#[case::base_variable_name_holding_a_line_break(r#""source":{"node":{"folder":"./web","env":{"API\nURL":"apiUrl"}}}"#, "apps[0].source.node.env.API\nURL", "`API\nURL` is not a variable name")]
fn invalid_app_field_reports_what_it_rejected(#[case] fields: &str, #[case] path: &str, #[case] reason: &str) {
    assert_refused_at(&document(&format!(r#"[{{"id":"app:portfolio",{fields}}}]"#)), path, reason);
}

// --- [RULES]

#[rstest]
#[case::confidential_client("web", Some(ClientType::ConfidentialClient), &["CLIENT_ID", "CLIENT_SECRET", "CALLBACK", "SCOPES"])]
#[case::resource_server("api", None, &[])]
#[case::public_client("docs", Some(ClientType::PublicClient), &["CLIENT_ID", "CALLBACK"])]
fn identity_connection_exposes_only_its_role_fields(#[case] app: &str, #[case] client: Option<ClientType>, #[case] properties: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let project = project(include_str!("../../../fixtures/definitions/identity/document.json"))?;
    let stated = project.app(&Name::try_new(app)?).ok_or(app)?;
    assert_eq!(project.app(&Name::try_new("edge")?), None);
    let got = stated
        .connections()
        .map(|(key, connection)| {
            let fields = connection.fields.into_iter().map(|field| (field.variable.to_string(), (field.encoding, field.confidential))).collect::<BTreeMap<_, _>>();
            (key.as_ref(), connection.client_type, fields)
        })
        .collect::<Vec<_>>();
    let fields = ["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS"]
        .into_iter()
        .chain(properties.iter().copied())
        .map(|property| {
            let encoding = match property {
                "TLS" => Encoding::Flag,
                _ => Encoding::Text,
            };
            (format!("ZIRBANA_AUTH_{property}"), (encoding, property == "CLIENT_SECRET"))
        })
        .collect();
    assert_eq!(got, [("auth", client, fields)], "{app}");
    Ok(())
}

#[test]
fn name_a_bucket_and_a_queue_share_or_two_buckets_state_apart_is_refused_by_each_app() -> Result<(), Refusal> {
    let owner = |app: &str, key: &str| -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id::try_from(Name::try_new(app)?)?, key: Key::try_new(key)? })) };
    let backend = |name: &str| -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::Backend { name: Name::try_new(name)? })) };
    let text = document(
        r#"[
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},
         "needs":{"images":{"bucket":{"name":"images","public":true}},"invoices":{"bucket":{"name":"invoices","lock":true}},"uploads":{"bucket":{"name":"uploads"}}}},
        {"id":"app:resize","source":{"node":{"folder":"./apps/resize"}},
         "needs":{"images":{"bucket":{"name":"images"}},"invoices":{"bucket":{"name":"invoices","lock":true}},"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}}
    ]"#,
    );
    let want = [
        Refusal::Duplicate { subject: backend("images")?, by: nebts![owner("portfolio", "images")?, owner("resize", "images")?] },
        Refusal::Duplicate { subject: backend("uploads")?, by: nebts![owner("portfolio", "uploads")?, owner("resize", "uploads")?] },
    ];
    assert_refusals(&text, checked, &want, "`images` public in one app alone, `uploads` a bucket and a queue, and `invoices` locked alike in both");
    Ok(())
}

#[test]
fn every_broken_rule_of_every_app_is_reported_together() -> Result<(), Refusal> {
    fn queue(name: &str) -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::Backend { name: Name::try_new(name)? })) }
    let text = document(
        r#"[
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/public"}}},
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/manual"}}},
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl","STRIPE_KEY":"stripeKey","SOURCE":"eventsApp"}}},
         "needs":{"db":{"postgres":{}},"ledger":{"postgres":{}},"events":{"stream":{"from":"cache"}},"cache":"cache","jobs":"queue",
                  "imports":{"queue":{"database":"warehouse"}},"uploads":{"queue":{"name":"uploads","retention":"3d","from":"db"}}},
         "settings":{"db":{"setting":"main"},"eventsApp":{"setting":"3d"},"Cache":{"setting":"on"},"stripeKey":"secret"},
         "processes":{"seed":{"once":{"seed":{"database":"cache"}},"keep":{"ready":"notify"}}}},
        {"id":"app:resize","source":{"files":{"folder":"dist","from":{"node":{"folder":"./apps/resize","env":{"SOURCE_DATE_EPOCH":"epoch"}}}}},
         "needs":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}},"thumbs":{"receive":{"queue":{"queue":{"name":"thumbs"}}}}},
         "settings":{"epoch":{"setting":"0"}}},
        {"id":"app:tiler","source":{"rust":{"folder":"./apps/tiler"}},
         "needs":{"thumbs":{"receive":{"queue":{"queue":{"name":"thumbs"}}}},"orders":{"queue":{"name":"orders"}}}}
    ]"#,
    );
    let owner = |app: &str, key: &str| -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: Id::try_from(Name::try_new(app)?)?, key: Key::try_new(key)? })) };
    let variable = |app: &str, name: &str| -> Result<Subject, Refusal> { Ok(Subject::Variable { app: Id::try_from(Name::try_new(app)?)?, name: name.to_owned() }) };
    let portfolio = thing(Kind::App, "portfolio")?;
    let seed = Subject::Process(ProcessReference { app: "app:portfolio".parse()?, process: Name::try_new("seed")? });
    let want = [
        Refusal::Duplicate { subject: thing(Kind::App, "docs")?, by: nebts![Subject::Backend] },
        Refusal::Duplicate { subject: owner("portfolio", "db")?, by: nebts![portfolio.clone()] },
        Refusal::Duplicate { subject: variable("portfolio", "ZIRBANA_EVENTS_APP")?, by: nebts![owner("portfolio", "events")?, owner("portfolio", "eventsApp")?] },
        Refusal::Duplicate { subject: owner("portfolio", "Cache")?, by: nebts![owner("portfolio", "Cache")?, owner("portfolio", "cache")?] },
        Refusal::Unresolved { subject: variable("portfolio", "API_URL")?, names: owner("portfolio", "apiUrl")?, within: Box::new(portfolio.clone()) },
        Refusal::Unhonored { subject: Box::new(variable("portfolio", "STRIPE_KEY")?), field: Field::Env(Key::try_new("stripeKey")?), by: By::Secret, within: Box::new(Subject::Backend) },
        Refusal::Duplicate { subject: variable("portfolio", "SOURCE")?, by: nebts![Subject::Backend, owner("portfolio", "eventsApp")?] },
        Refusal::Duplicate { subject: variable("resize", "SOURCE_DATE_EPOCH")?, by: nebts![Subject::Backend, owner("resize", "epoch")?] },
        Refusal::Unhonored { subject: Box::new(owner("portfolio", "jobs")?), field: Field::Database, by: By::Databases, within: Box::new(Subject::Backend) },
        Refusal::Unresolved { subject: owner("portfolio", "events")?, names: owner("portfolio", "cache")?, within: Box::new(portfolio.clone()) },
        Refusal::Unresolved { subject: seed.clone(), names: owner("portfolio", "cache")?, within: Box::new(portfolio.clone()) },
        Refusal::Unhonored { subject: Box::new(seed), field: Field::Ready, by: By::Task, within: Box::new(Subject::Backend) },
        Refusal::Unresolved { subject: owner("portfolio", "imports")?, names: owner("portfolio", "warehouse")?, within: Box::new(portfolio) },
        Refusal::Duplicate { subject: queue("uploads")?, by: nebts![owner("portfolio", "uploads")?, owner("resize", "inbox")?] },
        Refusal::Duplicate { subject: queue("thumbs")?, by: nebts![owner("resize", "thumbs")?, owner("tiler", "thumbs")?] },
        Refusal::Unhonored { subject: Box::new(queue("orders")?), field: Field::Name, by: By::Unreceived, within: Box::new(Subject::Backend) },
    ];
    assert_refusals(&text, checked, &want, "each rule broken once, in any order");
    Ok(())
}

#[test]
fn work_declarations_keep_each_publishing_and_receiving_database() -> Result<(), Box<dyn core::error::Error>> {
    let apps = r#"[
        {"id":"app:pg-admin","source":{"files":{"folder":"./apps/pg-admin"}}},
        {"id":"app:pooled","source":{"node":{"folder":"./apps/pooled","env":{"API_URL":"apiUrl","source":"apiUrl","SOURCE_DATE":"apiUrl"}}},
         "needs":{"db":{"postgres":{}},"events":{"stream":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads","retention":"7d"}}}},"thumbs":{"queue":{"name":"thumbs","retention":"7d"}}},
         "settings":{"dbPool":{"setting":"8"},"uploadsUrl":{"setting":"<url>"},"apiUrl":{"setting":"<url>"}}},
        {"id":"app:resize","source":{"dotnet":{"project":"./apps/resize/Resize.csproj","env":{"API_URL":"apiUrl"}}},
         "needs":{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"uploads":{"queue":{"name":"uploads","from":"warehouse"}},
                  "events":{"stream":{"from":"warehouse"}},"history":{"stream":{}},
                  "thumbs":{"receive":{"queue":{"queue":{"name":"thumbs","retention":"168h"}},"database":"ledger"}},"imports":{"queue":{"database":"warehouse"}}},
         "settings":{"dbUrl":{"setting":"<url>"},"db":{"setting":"main"},"apiUrl":{"setting":""}}},
        {"id":"app:docs","source":{"files":{"folder":"dist","from":{"python":{"folder":"./apps/docs","env":{"API_URL":"apiUrl"}}}}},
         "needs":{"events":{"stream":{}},"outbox":{"queue":{"name":"uploads"}},"thumbs":{"queue":{"name":"thumbs","retention":"P7D"}}},"settings":{"apiUrl":{"setting":"<url>"}}}
    ]"#;
    let document = decode(&document(apps))?;
    let assigned = document
        .apps
        .iter()
        .flat_map(|app| {
            app.needs.iter().filter_map(move |(key, need)| {
                let selected = match need {
                    Request::Queue(_) | Request::Receive(_) => app.queue_database(key, &Subject::Backend),
                    Request::Stream(_) => app.stream_database(key),
                    _ => return None,
                };
                Some(selected.map(|home| (app.id.name().as_ref(), key.as_ref(), home.map(Key::as_ref))))
            })
        })
        .collect::<Result<Vec<_>, Refusal>>()?;
    assert_eq!(
        assigned,
        [
            ("pooled", "events", Some("db")),
            ("pooled", "inbox", Some("db")),
            ("pooled", "thumbs", Some("db")),
            ("resize", "events", Some("warehouse")),
            ("resize", "history", None),
            ("resize", "imports", Some("warehouse")),
            ("resize", "thumbs", Some("ledger")),
            ("resize", "uploads", Some("warehouse")),
            ("docs", "events", None),
            ("docs", "outbox", None),
            ("docs", "thumbs", None),
        ]
    );
    Ok(())
}

#[test]
fn process_requests_distinguish_nonserving_static_and_excluded_targets() -> Result<(), Refusal> {
    let text = r#"{
        "schema":"<version>","backend":"studio",
        "apps":[
            {"id":"app:index","source":{"node":{"folder":"apps/index"}},"processes":{"api":{"port":8631},"task":{"once":true,"port":9631}}},
            {"id":"app:front","source":{"node":{"folder":"apps/front"}},"processes":{"api":{"port":8097}},
             "needs":{"indexer":{"process":"api","app":"app:index"},"importer":{"app":"app:index","process":"task"},
                      "unknownProcess":{"app":"app:index","process":"worker"},"unknownApp":{"app":"app:scanner","process":"api"}}},
        {"id":"app:guide","source":{"files":{"folder":"apps/guide"}},
             "needs":{"backend":{"app":"app:index","process":"api"}}}
        ],
        "environments":[{"id":"environment:preview","apps":["app:front"]},{"id":"environment:live","apps":["app:index","app:front"]}]
    }"#;
    let owner = |app: &str, key: &str| -> Result<Subject, Refusal> { Ok(Subject::Owner(Owner::App { app: app.parse()?, key: Key::try_new(key)? })) };
    let target = |process: &str| -> Result<ProcessReference, Refusal> { Ok(ProcessReference { app: "app:index".parse()?, process: Name::try_new(process)? }) };
    let want = [
        Refusal::Unhonored { subject: Box::new(Subject::Process(target("task")?)), field: Field::Port, by: By::Task, within: Box::new(Subject::Backend) },
        Refusal::Unresolved { subject: owner("app:front", "indexer")?, names: Subject::Process(target("api")?), within: Box::new(thing(Kind::Environment, "preview")?) },
        Refusal::Unresolved { subject: owner("app:front", "unknownProcess")?, names: Subject::Process(target("worker")?), within: Box::new(thing(Kind::App, "index")?) },
        Refusal::Unresolved { subject: owner("app:front", "unknownApp")?, names: thing(Kind::App, "scanner")?, within: Box::new(Subject::Backend) },
        Refusal::Unhonored { subject: Box::new(owner("app:front", "importer")?), field: Field::Target, by: By::NonServing(target("task")?), within: Box::new(Subject::Backend) },
        Refusal::Unhonored { subject: Box::new(owner("app:guide", "backend")?), field: Field::Target, by: By::PrivateEndpoint, within: Box::new(Subject::Backend) },
    ];
    assert_refusals(text, checked, &want, "the front app's live dependency succeeds, its preview dependency is absent, and a task never serves");
    Ok(())
}

#[test]
fn apps_whose_bases_name_one_folder_are_refused_naming_it() -> Result<(), Refusal> {
    let apps = r#"[
        {"id":"app:api","source":{"node":{"folder":"./apps/api"}}},
        {"id":"app:worker","source":{"python":{"folder":"apps/api"}}},
        {"id":"app:site","source":{"files":{"folder":"./apps/api"}}},
        {"id":"app:docs","source":{"node":{"folder":"./apps/docs"}}}
    ]"#;
    let by = nebts![Subject::Thing { kind: Kind::App, name: Name::try_new("api")? }, Subject::Thing { kind: Kind::App, name: Name::try_new("worker")? }];
    let want = [Refusal::Duplicate { subject: Subject::Folder("apps/api".into()), by }];
    assert_refusals(&document(apps), checked, &want, "two bases on one folder, written `./apps/api` and `apps/api`, beside a folder of files and a base of its own");
    Ok(())
}
