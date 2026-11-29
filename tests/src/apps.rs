use std::collections::BTreeSet;

use nonempty_collections::nebts;
use rstest::rstest;
use zirbana_document::{Named, Objects, Process, Queue, Receive, Request, Steady, Stream, given};
use zirbana_types::{By, Field, Id, Key, Kind, Name, Owner, Refusal, Stop, Subject};

use crate::document::{assert_refusals, assert_refused_at, checked, decode, thing};

fn document(apps: &str) -> String { format!(r#"{{"schema":"<version>","backend":"studio","apps":{apps}}}"#) }

// --- [DEFAULTS]

#[rstest]
#[case::queue_as_its_word(r#""queue""#, || Ok(Request::Queue(Queue { name: None, retention: "7d".parse()?, database: None })))]
#[case::received_queue_of_no_retention(
    r#"{"receive":{"queue":{"queue":{"name":"uploads"}}}}"#,
    || Ok(Request::Receive(Receive { queue: Named { name: Name::try_new("uploads")?, retention: "7d".parse()? }, database: None }))
)]
#[case::stream_of_no_retention(r#"{"stream":{}}"#, || Ok(Request::Stream(Stream { retention: "7d".parse()? })))]
#[case::bucket_of_no_option(r#"{"bucket":{}}"#, || Ok(Request::Bucket(Objects { name: None, public: false, expire: None, lock: false })))]
fn request_stating_none_of_its_options_takes_each_default(#[case] request: &str, #[case] want: fn() -> Result<Request, Refusal>) -> Result<(), Box<dyn core::error::Error>> {
    let text = document(&format!(r#"[{{"id":"app:portfolio","source":{{"node":{{"folder":"./web"}}}},"needs":{{"jobs":{request}}}}}]"#));
    let needs = decode(&text)?.apps.into_iter().flat_map(|app| app.needs.into_values()).collect::<Vec<_>>();
    assert_eq!(needs, vec![want()?], "a retention of 7 days, and a bucket unnamed, private, never expiring, and unlocked: {request}");
    Ok(())
}

#[test]
fn process_stating_no_field_runs_continuously_ready_once_started_and_stops_within_10_seconds() -> Result<(), Box<dyn core::error::Error>> {
    let text = document(r#"[{"id":"app:portfolio","source":{"node":{"folder":"./web"}},"processes":{"work":{}}}]"#);
    let processes = decode(&text)?.apps.into_iter().flat_map(|app| app.processes.into_values()).collect::<Vec<_>>();
    let want = Process { once: false, keep: Steady { ready: None, stop: Stop { signal: None, within: "10s".parse()? } }, .. };
    assert_eq!(processes, vec![want], "no `once`, ready once started, and stopped by the supervisor's own signal within 10 seconds");
    Ok(())
}

// --- [REFUSED]

#[rstest]
#[case::source_of_two_forms(r#""source":{"node":{"folder":"./web"},"python":{"folder":"./web"}}"#, "apps[0].source")]
#[case::image_digest_in_capitals(r#""source":{"image":{"reference":"legacy@sha256:9F86D081884C7D659A2FEAA0C55AD015A3BF4F1B2B0B822CD15D6C15B0F00A08"}}"#, "apps[0].source.image.reference")]
#[case::image_digest_of_another_algorithm(
    r#""source":{"image":{"reference":"legacy@sha512:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a089f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"}}"#,
    "apps[0].source.image.reference"
)]
#[case::word_of_a_request_of_fields(r#""source":{"node":{"folder":"./web"}},"needs":{"db":"postgres"}"#, "apps[0].needs.db")]
#[case::request_of_no_field_holding_fields(r#""source":{"node":{"folder":"./web"}},"needs":{"db":{"cache":{}}}"#, "apps[0].needs.db")]
#[case::queue_stating_nothing(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{}}}"#, "apps[0].needs.jobs.queue")]
#[case::queue_name_of_null(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{"name":null}}}"#, "apps[0].needs.jobs.queue.name")]
#[case::queue_retention_of_null(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{"retention":null}}}"#, "apps[0].needs.jobs.queue.retention")]
#[case::queue_database_of_null(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"queue":{"retention":"1d","database":null}}}"#, "apps[0].needs.jobs.queue.database")]
#[case::named_queue_stating_a_database(r#""source":{"node":{"folder":"./web"}},"needs":{"uploads":{"queue":{"name":"uploads","database":"db"}}}"#, "apps[0].needs.uploads.queue")]
#[case::receive_of_a_private_queue(r#""source":{"node":{"folder":"./web"}},"needs":{"jobs":{"receive":{"queue":{"queue":{"retention":"1d"}}}}}"#, "apps[0].needs.jobs.receive.queue")]
#[case::setting_of_no_default(r#""source":{"node":{"folder":"./web"}},"settings":{"logLevel":"setting"}"#, "apps[0].settings.logLevel.setting")]
#[case::setting_value_holding_a_nul(r#""source":{"node":{"folder":"./web"}},"settings":{"logLevel":{"setting":"in\u0000fo"}}"#, "apps[0].settings.logLevel.setting")]
#[case::secret_holding_a_value(r#""source":{"node":{"folder":"./web"}},"settings":{"logLevel":{"secret":null}}"#, "apps[0].settings.logLevel.secret")]
#[case::process_entry_word_holding_a_nul(r#""source":{"node":{"folder":"./web"}},"processes":{"web":{"entry":["serve","a\u0000b"]}}"#, "apps[0].processes.web.entry[1]")]
#[case::process_keep_of_a_start(r#""source":{"node":{"folder":"./web"}},"processes":{"web":{"keep":{"start":"manual"}}}"#, "apps[0].processes.web.keep.start")]
#[case::process_keep_as_a_list(r#""source":{"node":{"folder":"./web"}},"processes":{"web":{"keep":[null,{}]}}"#, "apps[0].processes.web.keep")]
#[case::base_folder_holding_a_nul(r#""source":{"node":{"folder":"./w\u0000eb"}}"#, "apps[0].source.node.folder")]
#[case::base_variable_name_holding_a_line_break(r#""source":{"node":{"folder":"./web","env":{"API\nURL":"apiUrl"}}}"#, "apps[0].source.node.env.API\nURL")]
fn refused_app_field_is_named_by_its_path(#[case] fields: &str, #[case] path: &str) {
    assert_refused_at(&document(&format!(r#"[{{"id":"app:portfolio",{fields}}}]"#)), decode, path, "an app's field outside what its schema holds");
}

// --- [RULES]

#[rstest]
#[case::confidential_client_of_a_process("web", &["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS", "CLIENT_ID", "CLIENT_SECRET", "CALLBACK", "SCOPES"])]
#[case::resource_server("api", &["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS"])]
#[case::public_client_of_files("docs", &["ISSUER", "DISCOVERY_URL", "JWKS_URL", "AUDIENCE", "TLS", "CLIENT_ID", "CALLBACK"])]
fn identity_request_gives_the_variables_of_its_roles(#[case] app: &str, #[case] properties: &[&str]) -> Result<(), Box<dyn core::error::Error>> {
    let document = decode(include_str!("../fixtures/definitions/identity/document.json"))?;
    let stated = document.apps.iter().find(|stated| stated.id.name().as_ref() == app).ok_or("the app of the case")?;
    let needs = given(stated).collect::<Vec<_>>();
    let given = needs.into_iter().flat_map(|(_, need)| need.variables.into_iter().map(|(_, variable)| variable.to_string())).collect::<BTreeSet<_>>();
    let want = properties.iter().map(|property| format!("ZIRBANA_AUTH_{property}")).collect::<BTreeSet<_>>();
    assert_eq!(given, want, "{app}");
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
         "needs":{"db":{"postgres":{}},"ledger":{"postgres":{}},"events":{"stream":{}},"cache":"cache","jobs":"queue",
                  "imports":{"queue":{"database":"warehouse"}},"uploads":{"queue":{"name":"uploads","retention":"3d"}}},
         "settings":{"db":{"setting":"main"},"eventsApp":{"setting":"3d"},"Cache":{"setting":"on"},"stripeKey":"secret"}},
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
    let want = [
        Refusal::Duplicate { subject: thing(Kind::App, "docs")?, by: nebts![Subject::Backend] },
        Refusal::Duplicate { subject: owner("portfolio", "db")?, by: nebts![portfolio.clone()] },
        Refusal::Duplicate { subject: variable("portfolio", "ZIRBANA_EVENTS_APP")?, by: nebts![owner("portfolio", "events")?, owner("portfolio", "eventsApp")?] },
        Refusal::Duplicate { subject: owner("portfolio", "Cache")?, by: nebts![owner("portfolio", "Cache")?, owner("portfolio", "cache")?] },
        Refusal::Unresolved { subject: variable("portfolio", "API_URL")?, names: owner("portfolio", "apiUrl")?, within: Box::new(portfolio.clone()) },
        Refusal::Unhonored { subject: Box::new(variable("portfolio", "STRIPE_KEY")?), field: Field::Env(Key::try_new("stripeKey")?), by: By::Secret, within: Box::new(Subject::Backend) },
        Refusal::Duplicate { subject: variable("portfolio", "SOURCE")?, by: nebts![Subject::Backend, owner("portfolio", "eventsApp")?] },
        Refusal::Duplicate { subject: variable("resize", zirbana_catalog::SOURCE_DATE_EPOCH)?, by: nebts![Subject::Backend, owner("resize", "epoch")?] },
        Refusal::Unhonored { subject: Box::new(owner("portfolio", "jobs")?), field: Field::Database, by: By::Databases, within: Box::new(Subject::Backend) },
        Refusal::Unresolved { subject: owner("portfolio", "imports")?, names: owner("portfolio", "warehouse")?, within: Box::new(portfolio) },
        Refusal::Duplicate { subject: queue("uploads")?, by: nebts![owner("portfolio", "uploads")?, owner("resize", "inbox")?] },
        Refusal::Duplicate { subject: queue("thumbs")?, by: nebts![owner("resize", "thumbs")?, owner("tiler", "thumbs")?] },
        Refusal::Unhonored { subject: Box::new(queue("orders")?), field: Field::Name, by: By::Unreceived, within: Box::new(Subject::Backend) },
    ];
    assert_refusals(&text, checked, &want, "each rule broken once, in any order");
    Ok(())
}

#[test]
fn apps_nearest_each_rule_are_kept() {
    let apps = r#"[
        {"id":"app:pg-admin","source":{"files":{"folder":"./apps/pg-admin"}}},
        {"id":"app:pooled","source":{"node":{"folder":"./apps/pooled","env":{"API_URL":"apiUrl","source":"apiUrl","SOURCE_DATE":"apiUrl"}}},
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
