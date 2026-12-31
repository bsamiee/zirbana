use core::assert_matches;
use core::error::Error;
use core::time::Duration;
use std::collections::BTreeMap;
use std::{io, thread};

use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_faults::cancel_after;
use zirbana_fixtures::{Container, Engine, FailureClass, Fixture, FixtureError, Part, RunningApp};
use zirbana_resources::{App, AppProcess, Channel, Endpoint, Queue, QueueSender, RelationalDatabase, Request, Resource};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOCAL: Option<&str> = Some(r#"{"postgres":{"work_mem":"8MB"}}"#);

const DB: Resource<RelationalDatabase, Request> = Resource::new("shop", "ZIRBANA_DB").with_request(Request { key: "db", declaration: r#"{"postgres":{}}"#, local: LOCAL });

const RECEIPTS: Resource<Channel<QueueSender, Receipt>, Request> =
    Resource::new("shop", "ZIRBANA_RECEIPTS").with_request(Request { key: "receipts", declaration: "{\n  \"queue\": { \"name\": \"receipts\" }\n}", local: LOCAL });

struct Receipt;

const SERVING: &str = r#"
call=0
ask() { read -r line && printf '%s\n' "$line" >>requests && call=$((call + 1)); }
answer() { sed "s/<call>/$call/g" answer; }
"#;

const CLOSED: &str = r#"printf '{"method":"closed","params":null}\n' >>requests"#;

const GRANT: &str = r#"{"jsonrpc":"2.0","id":<call>,"result":{"handle":<call>0,"values":{
"resources":{
"db":{"HOST":"127.0.0.1","PORT":"5432","USER":"shop","PASSWORD":"word","DATABASE":"f<call>_db","URL":"u","POOL_URL":"p","READ_URL":"r","TLS":"false"},
"receipts":{"STORE":"postgres","URL":"u","POOL_URL":"p","NAME":"f<call>-receipts","TLS":"false"}},
"processes":{"web":{"HOST":"127.0.0.1","PORT":"49160","URL":"http://127.0.0.1:49160/","PUBLIC_URL":"http://web.shop.f1.localhost:49160/","TLS":"false"},"worker":{}},
"variables":{"ZIRBANA_DB_DATABASE":"f<call>_db"}}}}"#;

struct StandIn {
    folder: TempDir,
    engine: Engine,
}

impl StandIn {
    fn new(answer: &str, turns: &str) -> io::Result<Self> {
        let folder = tempfile::tempdir()?;
        fs_err::write(folder.path().join("internal"), format!("{SERVING}{turns}\nwhile ask; do answer; done\n{CLOSED}\n"))?;
        fs_err::write(folder.path().join("answer"), format!("{}\n", answer.replace('\n', "")))?;
        fs_err::write(folder.path().join("requests"), "")?;
        let engine = Engine { executable: "sh".into(), directory: folder.path().to_owned(), ..Engine::default() };
        Ok(Self { folder, engine })
    }

    fn requests(&self) -> Result<Vec<Received>, Box<dyn Error>> {
        fs_err::read_to_string(self.folder.path().join("requests"))?.lines().map(|line| Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(line))?)).collect()
    }

    fn methods_until_closed(&self) -> Result<Vec<String>, Box<dyn Error>> {
        loop {
            let methods = self.requests()?.into_iter().map(|request| request.method).collect::<Vec<_>>();
            if methods.last().is_some_and(|last| last == "closed") {
                break Ok(methods);
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Received {
    method: String,
    params: Value,
}

fn asked(method: &str, params: Value) -> Received { Received { method: method.to_owned(), params } }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[tokio::test]
async fn one_request_leases_all_resources_and_each_has_a_container_of_its_own() -> Result<(), Box<dyn Error>> {
    let host = StandIn::new(GRANT, "")?;
    let shop: Fixture<(Container<RelationalDatabase>, Container<Channel<Queue, Receipt>>)> = host.engine.fixture((DB, RECEIPTS.queue())).own().await?;
    let (db, receipts) = &*shop;
    assert_eq!((db.database.as_str(), db.port.get(), receipts.name.as_str()), ("f1_db", 5432, "f1-receipts"));
    receipts.crash().await?;
    db.start().await?;
    let local = json!({ "postgres": { "work_mem": "8MB" } });
    let resources = json!([{ "key": "db", "request": { "postgres": {} }, "local": local }, { "key": "receipts", "request": { "queue": { "name": "receipts" } }, "local": local }]);
    let perform = |resource: &str, operation: &str| asked("perform", json!({ "handle": 10, "action": { "resource": resource, "operation": operation } }));
    assert_eq!(host.requests()?, [asked("acquire", json!({ "resources": resources, "instance": "own" })), perform("receipts", "crash"), perform("db", "start")]);
    Ok(())
}

#[tokio::test]
async fn a_running_app_gives_its_own_parts_alone_and_loses_one_process_at_a_time() -> Result<(), Box<dyn Error>> {
    const LEDGER: Resource<RelationalDatabase, Request> = Resource::new("shop", "ZIRBANA_LEDGER").with_request(Request { key: "ledger", declaration: "{}", local: None });
    let host = StandIn::new(GRANT, "")?;
    let shop: Fixture<RunningApp> = host.engine.fixture(App { name: "shop" }).await?;
    let web = shop.process(AppProcess::<Endpoint>::new("shop", "web"))?;
    assert_eq!((web.port.get(), web.public_url.as_str(), shop.resource(DB)?.database.as_str()), (49160, "http://web.shop.f1.localhost:49160/", "f1_db"));
    assert_eq!(shop.variables(), &BTreeMap::from([("ZIRBANA_DB_DATABASE".to_owned(), "f1_db".to_owned())]));
    assert_matches!(shop.process(AppProcess::<()>::new("shop", "mailer")).err(), Some(FixtureError::Absent { app: "shop", part: Part::Process("mailer") }));
    assert_matches!(shop.resource(LEDGER).err(), Some(FixtureError::Absent { app: "shop", part: Part::Resource("ledger") }));
    assert_matches!(shop.process(AppProcess::<Endpoint>::new("mail", "web")).err(), Some(FixtureError::Absent { app: "mail", part: Part::Process("web") }));
    shop.process(AppProcess::<()>::new("shop", "worker"))?.stop().await?;
    let stopped = json!({ "handle": 10, "action": { "process": "worker", "operation": "stop" } });
    assert_eq!(host.requests()?, [asked("acquire", json!({ "app": "shop", "instance": "shared" })), asked("perform", stopped)]);
    Ok(())
}

// --- [ENDINGS]

#[rstest]
#[case::dropped(async |engine: &Engine| engine.fixture(DB).await.map(drop), &["acquire", "closed"])]
#[case::released(async |engine: &Engine| engine.fixture(DB).await?.release().await, &["acquire", "release", "closed"])]
#[case::abandoned(async |engine: &Engine| cancel_after(0, engine.fixture(DB).into_future()).await.transpose().map(drop), &["acquire", "closed"])]
#[tokio::test]
async fn a_lease_ends_with_its_scope_and_takes_its_engine_along(#[case] end: impl AsyncFn(&Engine) -> Result<(), FixtureError>, #[case] told: &[&str]) -> Result<(), Box<dyn Error>> {
    let host = StandIn::new(GRANT, "")?;
    end(&host.engine).await?;
    assert_eq!(host.methods_until_closed()?, told, "what the engine is asked before its input closes");
    Ok(())
}

#[rstest]
#[case::port_out_of_range(r#""PORT":"5432""#, r#""PORT":"0""#, |error: &FixtureError| matches!(error, FixtureError::Unset(_)))]
#[case::resource_left_out(r#""db":{"#, r#""other":{"#, |error: &FixtureError| matches!(error, FixtureError::Absent { part: Part::Resource("db"), .. }))]
#[tokio::test]
async fn a_lease_whose_values_do_not_fit_is_given_back(#[case] stated: &str, #[case] given: &str, #[case] is_wanted: fn(&FixtureError) -> bool) -> Result<(), Box<dyn Error>> {
    let host = StandIn::new(&GRANT.replace(stated, given), "")?;
    let refused = host.engine.fixture(DB).await;
    assert!(refused.as_ref().is_err_and(is_wanted), "{refused:?}");
    assert_eq!(host.methods_until_closed()?, ["acquire", "closed"]);
    Ok(())
}

// --- [FAILURES]

#[tokio::test]
async fn an_engine_that_is_absent_and_a_request_that_is_no_json_are_refused() -> Result<(), Box<dyn Error>> {
    let StandIn { engine, folder } = StandIn::new(GRANT, "")?;
    let absent = Engine { executable: folder.path().join("absent"), ..Engine::default() };
    assert_matches!(absent.fixture(DB).await, Err(FixtureError::Start { .. }));
    let torn = Resource::<RelationalDatabase>::new("shop", "ZIRBANA_DB").with_request(Request { key: "db", declaration: "{", local: None });
    assert_matches!(engine.fixture((DB, torn)).await, Err(FixtureError::Request { key: "db", .. }));
    Ok(())
}

#[rstest]
#[case::invalid_field(
    r#"{"jsonrpc":"2.0","id":<call>,"error":{"code":-32602,"message":"cause","data":"resources[0].request.postgres"}}"#,
    |error: &FixtureError| matches!(error, FixtureError::Invalid { field, message } if (field.as_str(), message.as_str()) == ("resources[0].request.postgres", "cause"))
)]
#[case::absent_schema(
    r#"{"jsonrpc":"2.0","id":<call>,"error":{"code":-32000,"message":"cause","data":{"class":"refused"}}}"#,
    |error: &FixtureError| matches!(error, FixtureError::Refused { class: FailureClass::Refused, message } if message == "cause")
)]
#[case::no_class(r#"{"jsonrpc":"2.0","id":<call>,"error":{"code":-32603,"message":"cause"}}"#, |error: &FixtureError| matches!(error, FixtureError::Refused { class: FailureClass::Defect, .. }))]
#[case::no_json("half an answ", |error: &FixtureError| matches!(error, FixtureError::Unreadable { line } if line == "half an answ"))]
#[case::no_lease(r#"{"jsonrpc":"2.0","id":99,"result":null}"#, |error: &FixtureError| matches!(error, FixtureError::Unreadable { line } if line.contains("99")))]
#[tokio::test]
async fn an_answer_that_grants_nothing_gives_its_reason(#[case] answer: &str, #[case] is_wanted: fn(&FixtureError) -> bool) -> Result<(), Box<dyn Error>> {
    let StandIn { engine, folder: _folder } = StandIn::new(answer, "")?;
    let refused = engine.fixture(DB).await.err();
    assert!(refused.as_ref().is_some_and(is_wanted), "{refused:?}");
    Ok(())
}

#[rstest]
#[case::without_an_answer("exec >&-", |error: &FixtureError| matches!(error, FixtureError::Ended { status: Some(status) } if status.code() == Some(69)))]
#[case::with_a_line_that_is_no_text(r"printf '\377\n'", |error: &FixtureError| matches!(error, FixtureError::Ended { status: Some(status) } if status.code() == Some(69)))]
#[case::with_a_line_that_is_no_answer(r"printf 'half\nan answer\n'", |error: &FixtureError| matches!(error, FixtureError::Unreadable { line } if line == "half"))]
#[tokio::test]
async fn an_engine_that_breaks_off_gives_its_reason_to_every_later_call_and_the_next_fixture_starts_another(
    #[case] last: &str,
    #[case] is_wanted: fn(&FixtureError) -> bool,
) -> Result<(), Box<dyn Error>> {
    let StandIn { engine, folder: _folder } = StandIn::new(GRANT, &format!("ask; answer; ask; {last}; cat >/dev/null; exit 69"))?;
    let lost = engine.fixture(DB).own().await?;
    for operation in [lost.crash().await, lost.start().await, lost.release().await] {
        assert!(operation.as_ref().is_err_and(is_wanted), "{operation:?}");
    }
    assert_eq!(engine.fixture(DB).await?.database, "f1_db", "the first call of an engine");
    Ok(())
}
