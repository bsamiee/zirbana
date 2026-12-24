use core::num::NonZero;
use std::collections::BTreeMap;

use rstest::rstest;
use serde_json::{Value, json};
use zirbana::app::process::{Lifecycle, Process, Stop, Trigger};
use zirbana::errors::InvalidValue;
use zirbana::names::{Key, Name};
use zirbana::project::{DocumentError, Project};
use zirbana::quantities::Duration;
use zirbana::reference::ResourceOptions;
use zirbana::resource::Request;
use zirbana::resource::bucket::Bucket;
use zirbana::resource::connection::Encoding;
use zirbana::resource::identity::ClientType;
use zirbana::resource::queue::{Private, Queue, Receive, Received};
use zirbana::resource::stream::Stream;
use zirbana_project_tests::{assert_refused, checked, decode, project};

use crate::assert_refused_at;

fn document(apps: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":{apps}}}"#) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DEFAULTS]

#[rstest]
#[case::queue_of_no_option(r#"{"queue":{}}"#, || Ok(Request::Queue(Queue::Private(Private { retention: seven_days(), database: None, .. }))))]
#[case::received_queue_of_no_retention(
    r#"{"receive":{"queue":{"name":"uploads"}}}"#,
    || Ok(Request::Receive(Receive { queue: Received { name: Name::try_new("uploads")?, retention: seven_days(), .. }, database: None }))
)]
#[case::stream_of_no_retention(r#"{"stream":{}}"#, || Ok(Request::Stream(Stream { retention: seven_days(), .. })))]
#[case::bucket_of_no_option(r#"{"bucket":{}}"#, || Ok(Request::Bucket(Bucket { name: None, public: false, expire: None, lock: false, options: ResourceOptions { .. } })))]
fn request_stating_none_of_its_options_takes_each_default(#[case] request: &str, #[case] want: fn() -> Result<Request, InvalidValue>) -> Result<(), Box<dyn core::error::Error>> {
    let text = document(&format!(r#"[{{"id":"app:portfolio","source":{{"node":{{"path":"./web"}}}},"resources":{{"jobs":{request}}}}}]"#));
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
        r#"[{"id":"app:portfolio","source":{"node":{"path":"./web"}},"resources":{"ledger":{"postgres":{}}},
        "processes":{"work":{},"web":{"run":"continuous","port":8317},"publish":{"run": "release"},"initial":{"run": { "seed": "ledger" }}}}]"#,
    );
    let project = project(&text)?;
    let portfolio = Name::try_new("portfolio")?;
    let app = project.document().app(&portfolio).ok_or("portfolio")?;
    let document = project.document();
    let mut written = Vec::new();
    document.write_json(&mut written)?;
    let json: Value = zirbana::decoding::read(&written)?;
    let processes = app.processes().collect::<Vec<_>>();
    let work = Process { run: Trigger::Continuous, keep: Lifecycle { ready: None, stop: Stop { signal: None, within: Duration::from_secs(const { NonZero::new(10).unwrap() }) } }, .. };
    let expected = [
        ("initial", Trigger::Seed(Key::try_new("ledger")?), None, Some(json!({"seed":"ledger"}))),
        ("publish", Trigger::Release, None, Some(json!("release"))),
        ("web", Trigger::Continuous, Some(8317), Some(json!("continuous"))),
        ("work", Trigger::Continuous, None, Some(json!("continuous"))),
    ];
    let states = processes
        .iter()
        .map(|(name, process)| (name.as_ref(), process.run.clone(), app.serving_port(process).map(NonZero::get), json.pointer(&format!("/apps/0/processes/{name}/run")).cloned()))
        .collect::<Vec<_>>();
    assert_eq!(states, expected, "{text}");
    let restored = Project::from_json(&written)?;
    assert_eq!(restored.document().app(&portfolio), Some(app), "{text}");
    assert_eq!(processes.iter().find(|(name, _)| name.as_ref() == "work").map(|(_, process)| *process), Some(&work));
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::source_of_two_forms(r#""source":{"node":{"path":"./web"},"python":{"path":"./web"}}"#, "apps[0].source", "invalid length 2, expected a source")]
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
#[case::word_of_a_request_of_fields(r#""source":{"node":{"path":"./web"}},"resources":{"db":"postgres"}"#, "apps[0].resources.db.postgres", "invalid type: unit variant")]
#[case::queue_retention_of_null(r#""source":{"node":{"path":"./web"}},"resources":{"jobs":{"queue":{"retention":null}}}"#, "apps[0].resources.jobs.queue.retention", "invalid type: null")]
#[case::identity_callback_query(
    r#""source":{"files":{"folder":"./web"}},"resources":{"login":{"identity":{"callback":"/auth?source=guide"}}}"#,
    "apps[0].resources.login.identity.callback",
    "`/auth?source=guide` is not a route path from `/` without a query string"
)]
#[case::named_queue_stating_a_database(
    r#""source":{"node":{"path":"./web"}},"resources":{"uploads":{"queue":{"name":"uploads","database":"db"}}}"#,
    "apps[0].resources.uploads.queue",
    "`uploads` is not a queue its app alone holds"
)]
#[case::receive_of_a_private_queue(
    r#""source":{"node":{"path":"./web"}},"resources":{"jobs":{"receive":{"queue":{"retention":"1d"}}}}"#,
    "apps[0].resources.jobs.receive.queue",
    "missing field `name`"
)]
#[case::setting_value_holding_a_nul(r#""source":{"node":{"path":"./web"}},"settings":{"logLevel":"in\u0000fo"}"#, "apps[0].settings.logLevel", "`in\0fo` is not text")]
#[case::secret_holding_a_value(r#""source":{"node":{"path":"./web"}},"settings":{"logLevel":{"secret":{"value":"visible"}}}"#, "apps[0].settings.logLevel.secret.value", "unknown field `value`")]
#[case::process_entry_word_holding_a_nul(r#""source":{"node":{"path":"./web"}},"processes":{"web":{"entry":["serve","a\u0000b"]}}"#, "apps[0].processes.web.entry[1]", "`a\0b` is not text")]
#[case::process_keep_of_a_start(r#""source":{"node":{"path":"./web"}},"processes":{"web":{"keep":{"start":"manual"}}}"#, "apps[0].processes.web.keep.start", "unknown field `start`")]
#[case::base_folder_holding_a_nul(r#""source":{"node":{"path":"./w\u0000eb"}}"#, "apps[0].source.node.path", "`./w\0eb` is not a folder")]
#[case::base_variable_name_holding_a_line_break(r#""source":{"node":{"path":"./web","env":{"API\nURL":"apiUrl"}}}"#, "apps[0].source.node.env.API\nURL", "`API\nURL` is not a variable name")]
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
fn two_requests_of_one_shared_bucket_state_the_same_options() -> Result<(), DocumentError> {
    let text = document(
        r#"[
        {"id":"app:portfolio","source":{"node":{"path":"./apps/portfolio"}},
         "resources":{"images":{"bucket":{"name":"images","public":true}},"invoices":{"bucket":{"name":"invoices","lock":true}},"uploads":{"bucket":{"name":"uploads"}}}},
        {"id":"app:resize","source":{"node":{"path":"./apps/resize"}},
         "resources":{"images":{"bucket":{"name":"images"}},"invoices":{"bucket":{"name":"invoices","lock":true}},"uploads":{"receive":{"queue":{"name":"uploads"}}}}}
    ]"#,
    );
    let want = &["`app:resize` resources.images <- `app:portfolio` resources.images"];
    assert_refused(checked(&text)?, want, "`images` public in one app alone, `uploads` a bucket and a queue apart, and `invoices` locked alike in both");
    Ok(())
}

#[test]
fn every_broken_rule_of_every_app_is_reported_together() -> Result<(), DocumentError> {
    let text = document(
        r#"[
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/public"}}},
        {"id":"app:docs","source":{"files":{"folder":"./apps/docs/manual"}}},
        {"id":"app:portfolio","source":{"node":{"path":"./apps/portfolio","env":{"API_URL":"https://api.example.com"}}},
         "resources":{"db":{"postgres":{}},"ledger":{"postgres":{}},"events":{"stream":{"from":"cache"}},"cache": { "cache": {} },"jobs": { "queue": {} },
                  "imports":{"queue":{"database":"warehouse"}},"uploads":{"queue":{"name":"uploads","retention":"3d","from":"db"}}},
         "settings":{"db":"main","eventsApp":"3d","Cache":"on","stripeKey":{"secret":{}}},
         "processes":{"seed":{"run":{"seed":"cache"},"keep":{"ready":"notify"}}}},
        {"id":"app:resize","source":{"files":{"folder":"dist","from":{"node":{"path":"./apps/resize","env":{"SOURCE_DATE_EPOCH":"0"}}}}},
         "resources":{"inbox":{"receive":{"queue":{"name":"uploads"}}},"thumbs":{"receive":{"queue":{"name":"thumbs"}}}}},
        {"id":"app:tiler","source":{"rust":{"path":"./apps/tiler"}},
         "resources":{"thumbs":{"receive":{"queue":{"name":"thumbs"}}},"orders":{"queue":{"name":"orders"}}}}
    ]"#,
    );
    let want = &[
        "the backend apps[1] <- the backend apps[0]",
        "`app:portfolio` settings.db <- `app:portfolio` resources.db",
        "`app:portfolio` settings.eventsApp <- `app:portfolio` resources.events",
        "`app:portfolio` settings.Cache <- `app:portfolio` resources.cache",
        "`app:resize` source",
        "`app:portfolio` resources.jobs.queue.database",
        "`app:portfolio` resources.events.stream.from",
        "`app:portfolio` resources.imports.queue.database",
        "`app:portfolio` processes.seed.run.seed",
        "`app:portfolio` processes.seed.keep.ready",
        "`app:resize` resources.inbox <- `app:portfolio` resources.uploads",
        "`app:tiler` resources.thumbs <- `app:resize` resources.thumbs",
        "`app:tiler` resources.orders",
    ];
    assert_refused(checked(&text)?, want, "each rule broken once, in any order");
    Ok(())
}

#[test]
fn work_declarations_keep_each_publishing_and_receiving_database() -> Result<(), Box<dyn core::error::Error>> {
    let apps = r#"[
        {"id":"app:pg-admin","source":{"files":{"folder":"./apps/pg-admin"}}},
        {"id":"app:pooled","source":{"node":{"path":"./apps/pooled","env":{"API_URL":"apiUrl","source":"apiUrl","SOURCE_DATE":"apiUrl"}}},
         "resources":{"db":{"postgres":{}},"events":{"stream":{}},"inbox":{"receive":{"queue":{"name":"uploads","retention":"7d"}}},"thumbs":{"queue":{"name":"thumbs","retention":"7d"}}},
         "settings":{"dbPool":"8","uploadsUrl":"<url>","apiUrl":"<url>"}},
        {"id":"app:resize","source":{"dotnet":{"path":"./apps/resize/Resize.csproj","env":{"API_URL":"apiUrl"}}},
         "resources":{"ledger":{"postgres":{}},"warehouse":{"postgres":{}},"uploads":{"queue":{"name":"uploads","from":"warehouse"}},
                  "events":{"stream":{"from":"warehouse"}},"history":{"stream":{}},
                  "thumbs":{"receive":{"queue":{"name":"thumbs","retention":"168h"},"database":"ledger"}},"imports":{"queue":{"database":"warehouse"}}},
         "settings":{"dbUrl":"<url>","db":"main","apiUrl":""}},
        {"id":"app:docs","source":{"files":{"folder":"dist","from":{"python":{"path":"./apps/docs","env":{"API_URL":"apiUrl"}}}}},
         "resources":{"events":{"stream":{}},"outbox":{"queue":{"name":"uploads"}},"thumbs":{"queue":{"name":"thumbs","retention":"P7D"}}},"settings":{"apiUrl":"<url>"}}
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
            {"id":"app:index","source":{"node":{"path":"apps/index"}},"processes":{"api":{"port":8631},"task":{"run": "release","port":9631}}},
            {"id":"app:front","source":{"node":{"path":"apps/front"}},"processes":{"api":{"port":8097}},
             "resources":{"indexer":{"process":"app:index/process:api"},"importer":{ "process": "app:index/process:task" },
                      "unknownProcess":{ "process": "app:index/process:worker" },"unknownApp":{ "process": "app:scanner/process:api" }}},
        {"id":"app:guide","source":{"files":{"folder":"apps/guide"}},
             "resources":{"backend":{ "process": "app:index/process:api" }}}
        ],
        "environments":[{"id":"environment:preview","apps":["app:front"]},{"id":"environment:live","apps":["app:index","app:front"]}]
    }"#;
    let want = &[
        "`app:index` processes.task.port",
        "`app:front` resources.indexer",
        "`app:front` resources.unknownProcess",
        "`app:front` resources.unknownApp",
        "`app:front` resources.importer",
        "`app:guide` resources.backend",
    ];
    assert_refused(checked(text)?, want, "the front app's live dependency succeeds, its preview dependency is absent, and a task never serves");
    Ok(())
}

#[test]
fn apps_whose_bases_name_one_folder_are_refused_naming_it() -> Result<(), DocumentError> {
    let apps = r#"[
        {"id":"app:api","source":{"node":{"path":"./apps/api"}}},
        {"id":"app:worker","source":{"python":{"path":"apps/api"}}},
        {"id":"app:site","source":{"files":{"folder":"./apps/api"}}},
        {"id":"app:docs","source":{"node":{"path":"./apps/docs"}}}
    ]"#;
    let want = &["`app:worker` source <- `app:api` source"];
    assert_refused(checked(&document(apps))?, want, "two bases on one folder, written `./apps/api` and `apps/api`, beside a folder of files and a base of its own");
    Ok(())
}
