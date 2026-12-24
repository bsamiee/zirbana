use core::num::NonZero;
use std::collections::BTreeMap;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::app::process::{Lifecycle, Once, Process, Stop};
use zirbana::errors::InvalidValue;
use zirbana::names::{Key, Name};
use zirbana::project::{DocumentError, Project};
use zirbana::quantities::Duration;
use zirbana::resource::Request;
use zirbana::resource::bucket::Bucket;
use zirbana::resource::connection::Encoding;
use zirbana::resource::identity::ClientType;
use zirbana::resource::queue::{Named, Queue, Receive};
use zirbana::resource::stream::Stream;
use zirbana_project_tests::{assert_refused, checked, decode, project};

use crate::assert_refused_at;

fn document(apps: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":{apps}}}"#) }

// --- [TESTS] ---------------------------------------------------------------------------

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
#[case::stream_of_no_retention(r#"{"stream":{}}"#, || Ok(Request::Stream(Stream { retention: seven_days(), .. })))]
#[case::bucket_of_no_option(r#"{"bucket":{}}"#, || Ok(Request::Bucket(Bucket { name: None, public: false, expire: None, lock: false })))]
fn request_stating_none_of_its_options_takes_each_default(#[case] request: &str, #[case] want: fn() -> Result<Request, InvalidValue>) -> Result<(), Box<dyn core::error::Error>> {
    let text = document(&format!(r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./web"}}}},"resources":{{"jobs":{request}}}}}]"#));
    let document = decode(&text)?;
    let resources = document.apps.iter().flat_map(|app| app.resources.iter().map(move |(key, binding)| (app.id.name().as_ref(), key.as_ref(), binding))).collect::<Vec<_>>();
    let want = want()?;
    assert_eq!(resources, vec![("portfolio", "jobs", &want)], "{request}");
    Ok(())
}

const fn seven_days() -> Duration { Duration::from_secs(const { NonZero::new(604_800).unwrap() }) }

#[test]
fn process_wire_preserves_continuous_release_and_database_seed_execution() -> Result<(), Box<dyn core::error::Error>> {
    let text = document(
        r#"[{"id":"app:portfolio","source":{"node":{"folder":"./web"}},"resources":{"ledger":{"postgres":{}}},
        "processes":{"work":{},"web":{"once":false,"port":8317},"publish":{"once":true},"initial":{"once":{"seed":{"database":"ledger"}}}}}]"#,
    );
    let project = project(&text)?;
    let portfolio = Name::try_new("portfolio")?;
    let app = project.document().app(&portfolio).ok_or("portfolio")?;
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
    assert_eq!(restored.document().app(&portfolio), Some(app), "{text}");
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
#[case::word_of_a_request_of_fields(r#""source":{"node":{"folder":"./web"}},"resources":{"db":"postgres"}"#, "apps[0].resources.db", "invalid type: string \"postgres\"")]
#[case::request_of_no_field_holding_fields(r#""source":{"node":{"folder":"./web"}},"resources":{"db":{"cache":{}}}"#, "apps[0].resources.db", "invalid type: map")]
#[case::queue_stating_nothing(r#""source":{"node":{"folder":"./web"}},"resources":{"jobs":{"queue":{}}}"#, "apps[0].resources.jobs.queue", "`{}` is not a queue")]
#[case::queue_name_of_null(r#""source":{"node":{"folder":"./web"}},"resources":{"jobs":{"queue":{"name":null}}}"#, "apps[0].resources.jobs.queue.name", "invalid type: null")]
#[case::queue_retention_of_null(r#""source":{"node":{"folder":"./web"}},"resources":{"jobs":{"queue":{"retention":null}}}"#, "apps[0].resources.jobs.queue.retention", "invalid type: null")]
#[case::queue_database_of_null(r#""source":{"node":{"folder":"./web"}},"resources":{"jobs":{"queue":{"retention":"1d","database":null}}}"#, "apps[0].resources.jobs.queue.database", "invalid type: null")]
#[case::stream_explicit_null_publisher(r#""source":{"node":{"folder":"./web"}},"resources":{"events":{"stream":{"from":null}}}"#, "apps[0].resources.events.stream.from", "invalid type: null")]
#[case::identity_callback_query(
    r#""source":{"files":{"folder":"./web"}},"resources":{"login":{"identity":{"callback":"/auth?source=guide"}}}"#,
    "apps[0].resources.login.identity.callback",
    "`/auth?source=guide` is not a route path from `/` without a query string"
)]
#[case::named_queue_stating_a_database(
    r#""source":{"node":{"folder":"./web"}},"resources":{"uploads":{"queue":{"name":"uploads","database":"db"}}}"#,
    "apps[0].resources.uploads.queue",
    "the queue `uploads` takes its `database` from the app receiving it"
)]
#[case::receive_of_a_private_queue(
    r#""source":{"node":{"folder":"./web"}},"resources":{"jobs":{"receive":{"queue":{"queue":{"retention":"1d"}}}}}"#,
    "apps[0].resources.jobs.receive.queue",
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
    let stated = project.document().app(&Name::try_new(app)?).ok_or(app)?;
    assert_eq!(project.document().app(&Name::try_new("edge")?), None);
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
fn name_a_bucket_and_a_queue_share_or_two_buckets_state_apart_is_refused_by_each_app() -> Result<(), DocumentError> {
    let text = document(
        r#"[
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio"}},
         "resources":{"images":{"bucket":{"name":"images","public":true}},"invoices":{"bucket":{"name":"invoices","lock":true}},"uploads":{"bucket":{"name":"uploads"}}}},
        {"id":"app:resize","source":{"node":{"folder":"./apps/resize"}},
         "resources":{"images":{"bucket":{"name":"images"}},"invoices":{"bucket":{"name":"invoices","lock":true}},"uploads":{"receive":{"queue":{"queue":{"name":"uploads"}}}}}}
    ]"#,
    );
    let want = &["`resize.images` <- `portfolio.images`", "`resize.uploads` <- `portfolio.uploads`"];
    assert_refused(checked(&text)?, want, "`images` public in one app alone, `uploads` a bucket and a queue, and `invoices` locked alike in both");
    Ok(())
}

#[test]
fn every_broken_rule_of_every_app_is_reported_together() -> Result<(), DocumentError> {
    let text = document(
        r#"[
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/public"}}},
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/manual"}}},
        {"id":"app:portfolio","source":{"node":{"folder":"./apps/portfolio","env":{"API_URL":"apiUrl","STRIPE_KEY":"stripeKey","SOURCE":"eventsApp"}}},
         "resources":{"db":{"postgres":{}},"ledger":{"postgres":{}},"events":{"stream":{"from":"cache"}},"cache":"cache","jobs":"queue",
                  "imports":{"queue":{"database":"warehouse"}},"uploads":{"queue":{"name":"uploads","retention":"3d","from":"db"}}},
         "settings":{"db":{"setting":"main"},"eventsApp":{"setting":"3d"},"Cache":{"setting":"on"},"stripeKey":"secret"},
         "processes":{"seed":{"once":{"seed":{"database":"cache"}},"keep":{"ready":"notify"}}}},
        {"id":"app:resize","source":{"files":{"folder":"dist","from":{"node":{"folder":"./apps/resize","env":{"SOURCE_DATE_EPOCH":"epoch"}}}}},
         "resources":{"inbox":{"receive":{"queue":{"queue":{"name":"uploads"}}}},"thumbs":{"receive":{"queue":{"queue":{"name":"thumbs"}}}}},
         "settings":{"epoch":{"setting":"0"}}},
        {"id":"app:tiler","source":{"rust":{"folder":"./apps/tiler"}},
         "resources":{"thumbs":{"receive":{"queue":{"queue":{"name":"thumbs"}}}},"orders":{"queue":{"name":"orders"}}}}
    ]"#,
    );
    let want = &[
        "the backend apps[1] <- the backend apps[0]",
        "`app:portfolio` settings.db <- `portfolio.db`",
        "`app:portfolio` settings.eventsApp <- `portfolio.events`",
        "`app:portfolio` settings.Cache <- `portfolio.cache`",
        "`app:portfolio` source.node.env.API_URL",
        "`app:portfolio` source.node.env.STRIPE_KEY",
        "`app:portfolio` source.node.env.SOURCE",
        "`app:resize` source.files.from.node.env.SOURCE_DATE_EPOCH",
        "`portfolio.jobs` queue.database",
        "`portfolio.events` stream.from",
        "`portfolio.imports` queue.database",
        "process `seed` of `app:portfolio` once.seed.database",
        "process `seed` of `app:portfolio` keep.ready",
        "`resize.inbox` <- `portfolio.uploads`",
        "`tiler.thumbs` <- `resize.thumbs`",
        "`tiler.orders`",
    ];
    assert_refused(checked(&text)?, want, "each rule broken once, in any order");
    Ok(())
}

#[test]
fn work_declarations_keep_each_publishing_and_receiving_database() -> Result<(), Box<dyn core::error::Error>> {
    let apps = r#"[
        {"id":"app:pg-admin","source":{"files":{"folder":"./apps/pg-admin"}}},
        {"id":"app:pooled","source":{"node":{"folder":"./apps/pooled","env":{"API_URL":"apiUrl","source":"apiUrl","SOURCE_DATE":"apiUrl"}}},
         "resources":{"db":{"postgres":{}},"events":{"stream":{}},"inbox":{"receive":{"queue":{"queue":{"name":"uploads","retention":"7d"}}}},"thumbs":{"queue":{"name":"thumbs","retention":"7d"}}},
         "settings":{"dbPool":{"setting":"8"},"uploadsUrl":{"setting":"<url>"},"apiUrl":{"setting":"<url>"}}},
        {"id":"app:resize","source":{"dotnet":{"project":"./apps/resize/Resize.csproj","env":{"API_URL":"apiUrl"}}},
         "resources":{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"uploads":{"queue":{"name":"uploads","from":"warehouse"}},
                  "events":{"stream":{"from":"warehouse"}},"history":{"stream":{}},
                  "thumbs":{"receive":{"queue":{"queue":{"name":"thumbs","retention":"168h"}},"database":"ledger"}},"imports":{"queue":{"database":"warehouse"}}},
         "settings":{"dbUrl":{"setting":"<url>"},"db":{"setting":"main"},"apiUrl":{"setting":""}}},
        {"id":"app:docs","source":{"files":{"folder":"dist","from":{"python":{"folder":"./apps/docs","env":{"API_URL":"apiUrl"}}}}},
         "resources":{"events":{"stream":{}},"outbox":{"queue":{"name":"uploads"}},"thumbs":{"queue":{"name":"thumbs","retention":"P7D"}}},"settings":{"apiUrl":{"setting":"<url>"}}}
    ]"#;
    let document = decode(&document(apps))?;
    let assigned = document
        .apps
        .iter()
        .flat_map(|app| {
            app.resources
                .iter()
                .filter(|(_, binding)| matches!(binding, Request::Queue(_) | Request::Receive(_) | Request::Stream(_)))
                .map(move |(key, _)| app.publishing_database(key).map(|home| (app.id.name().as_ref(), key.as_ref(), home.map(Key::as_ref))))
        })
        .collect::<Result<Vec<_>, _>>()?;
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
fn process_requests_distinguish_nonserving_static_and_excluded_targets() -> Result<(), DocumentError> {
    let text = r#"{
        "schema":"<version>","backend":"studio",
        "apps":[
            {"id":"app:index","source":{"node":{"folder":"apps/index"}},"processes":{"api":{"port":8631},"task":{"once":true,"port":9631}}},
            {"id":"app:front","source":{"node":{"folder":"apps/front"}},"processes":{"api":{"port":8097}},
             "resources":{"indexer":{"process":"api","app":"app:index"},"importer":{"app":"app:index","process":"task"},
                      "unknownProcess":{"app":"app:index","process":"worker"},"unknownApp":{"app":"app:scanner","process":"api"}}},
        {"id":"app:guide","source":{"files":{"folder":"apps/guide"}},
             "resources":{"backend":{"app":"app:index","process":"api"}}}
        ],
        "environments":[{"id":"environment:preview","apps":["app:front"]},{"id":"environment:live","apps":["app:index","app:front"]}]
    }"#;
    let want = &["process `task` of `app:index` port", "`front.indexer`", "`front.unknownProcess`", "`front.unknownApp`", "`front.importer`", "`guide.backend`"];
    assert_refused(checked(text)?, want, "the front app's live dependency succeeds, its preview dependency is absent, and a task never serves");
    Ok(())
}

#[test]
fn apps_whose_bases_name_one_folder_are_refused_naming_it() -> Result<(), DocumentError> {
    let apps = r#"[
        {"id":"app:api","source":{"node":{"folder":"./apps/api"}}},
        {"id":"app:worker","source":{"python":{"folder":"apps/api"}}},
        {"id":"app:site","source":{"files":{"folder":"./apps/api"}}},
        {"id":"app:docs","source":{"node":{"folder":"./apps/docs"}}}
    ]"#;
    let want = &["`app:worker` source <- `app:api` source"];
    assert_refused(checked(&document(apps))?, want, "two bases on one folder, written `./apps/api` and `apps/api`, beside a folder of files and a base of its own");
    Ok(())
}
