use core::assert_matches;
use core::error::Error;
use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use tokio::runtime::{Builder, Runtime};
use zirbana_faults::cancel_after;
use zirbana_fixtures::{Container, Engine, FailureClass, Fixture, FixtureError, Part, RunningApp};
use zirbana_resources::{App, AppProcess, Channel, Endpoint, Queue, QueueSender, RelationalDatabase, Request, Resource};

// --- [FIXTURES] ------------------------------------------------------------------------

const LOCAL: Option<&str> = Some(r#"{"postgres":{"work_mem":"8MB"}}"#);
const DB: Resource<RelationalDatabase, Request> = Resource::new("shop", "ZIRBANA_DB").with_request(Request { key: "db", declaration: r#"{"postgres":{}}"#, local: LOCAL });
const RECEIPTS: Resource<Channel<QueueSender, Receipt>, Request> =
    Resource::new("shop", "ZIRBANA_RECEIPTS").with_request(Request { key: "receipts", declaration: "{\n  \"queue\": { \"name\": \"receipts\" }\n}", local: LOCAL });

struct Receipt;

const ANSWER: &str = r#"
number=0
answer() {
    printf '%s\n' "$1" >>requests
    number=$((number + 1))
    id=${1#*'"id":'}
    id=${id%%[,\}]*}
    result=null
    case $1 in *'"method":"acquire"'*)
        db='"db":{"HOST":"127.0.0.1","PORT":"5432","USER":"shop","PASSWORD":"word","DATABASE":"f1_db","URL":"u","POOL_URL":"p","READ_URL":"r","TLS":"false"}'
        receipts='"receipts":{"STORE":"postgres","URL":"u","POOL_URL":"p","NAME":"f1-receipts","TLS":"false"}'
        web='"HOST":"127.0.0.1","PORT":"49160","URL":"http://127.0.0.1:49160/","PUBLIC_URL":"http://web.shop.f1.localhost:49160/","TLS":"false"'
        case $1 in *'"key":"db"'*'"key":"receipts"'*) resources=$db,$receipts ;; *'"key":"receipts"'*) resources=$receipts ;; *) resources=$db ;; esac
        variables='"ZIRBANA_DB_DATABASE":"f1_db"'
        result="{\"handle\":${number}0,\"values\":{\"resources\":{$resources},\"processes\":{\"web\":{$web},\"worker\":{}},\"variables\":{$variables}}}" ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$id" "$result"
}
"#;
const EACH: &str = r#"
while read -r line; do answer "$line"; done
"#;

fn engine(folder: &Path, script: &str) -> io::Result<Engine> {
    fs_err::write(folder.join("internal"), format!("{ANSWER}{script}{EACH}"))?;
    Ok(Engine { executable: "sh".into(), directory: folder.to_owned(), ..Engine::default() })
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Received {
    method: String,
    params: serde_json::Value,
}

fn received(folder: &Path) -> Result<Vec<Received>, Box<dyn Error>> {
    fs_err::read_to_string(folder.join("requests"))?.lines().map(|line| Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(line))?)).collect()
}

fn asked(method: &str, params: serde_json::Value) -> Received { Received { method: method.to_owned(), params } }

fn runtime() -> io::Result<Runtime> { Builder::new_current_thread().build() }

#[derive(Debug, Clone, Copy)]
enum Ending {
    Dropped,
    Abandoned,
    Released,
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[tokio::test]
async fn one_request_leases_all_resources_of_a_fixture_and_each_has_a_container_of_its_own() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let shop: Fixture<(Container<RelationalDatabase>, Container<Channel<Queue, Receipt>>)> = engine(folder.path(), "")?.fixture((DB, RECEIPTS.queue())).own().await?;
    let (db, receipts) = &*shop;
    assert_eq!((db.database.as_str(), db.port.get(), receipts.name.as_str()), ("f1_db", 5432, "f1-receipts"));
    receipts.crash().await?;
    db.start().await?;
    let local = json!({ "postgres": { "work_mem": "8MB" } });
    let resources = json!([{ "key": "db", "request": { "postgres": {} }, "local": local }, { "key": "receipts", "request": { "queue": { "name": "receipts" } }, "local": local }]);
    let perform = |resource: &str, operation: &str| asked("perform", json!({ "handle": 10, "action": { "resource": resource, "operation": operation } }));
    assert_eq!(received(folder.path())?, [asked("acquire", json!({ "resources": resources, "instance": "own" })), perform("receipts", "crash"), perform("db", "start")]);
    Ok(())
}

#[tokio::test]
async fn a_running_app_gives_its_addresses_connections_and_variables_and_loses_one_process_at_a_time() -> Result<(), Box<dyn Error>> {
    const WEB: AppProcess<Endpoint> = AppProcess::new("shop", "web");
    const WORKER: AppProcess<()> = AppProcess::new("shop", "worker");
    let folder = tempfile::tempdir()?;
    let shop: Fixture<RunningApp> = engine(folder.path(), "")?.fixture(App { name: "shop" }).await?;
    let web = shop.process(WEB)?;
    assert_eq!((web.port.get(), web.public_url.as_str(), shop.resource(DB)?.database.as_str()), (49160, "http://web.shop.f1.localhost:49160/", "f1_db"));
    assert_eq!(shop.variables(), &BTreeMap::from([("ZIRBANA_DB_DATABASE".to_owned(), "f1_db".to_owned())]));
    assert_matches!(shop.process(AppProcess::<()>::new("shop", "mailer")).err(), Some(FixtureError::Absent { app: "shop", part: Part::Process("mailer") }));
    assert_matches!(shop.resource(RECEIPTS).err(), Some(FixtureError::Absent { app: "shop", part: Part::Resource("receipts") }));
    assert_matches!(shop.process(AppProcess::<Endpoint>::new("mail", "web")).err(), Some(FixtureError::Absent { app: "mail", part: Part::Process("web") }));
    shop.process(WORKER)?.stop().await?;
    let wanted = [asked("acquire", json!({ "app": "shop", "instance": "shared" })), asked("perform", json!({ "handle": 10, "action": { "process": "worker", "operation": "stop" } }))];
    assert_eq!(received(folder.path())?, wanted);
    Ok(())
}

#[tokio::test]
async fn an_engine_that_is_absent_and_a_request_that_is_no_json_are_refused() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let absent = Engine { executable: folder.path().join("absent"), ..Engine::default() };
    assert_matches!(absent.fixture(DB).await, Err(FixtureError::Start { .. }));
    let torn = Resource::<RelationalDatabase>::new("shop", "ZIRBANA_DB").with_request(Request { key: "db", declaration: "{", local: None });
    assert_matches!(engine(folder.path(), "")?.fixture((DB, torn)).await, Err(FixtureError::Request { key: "db", .. }));
    Ok(())
}

#[tokio::test]
async fn answers_in_another_order_reach_the_fixtures_that_asked_for_them() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let engine = engine(folder.path(), r#"read -r first; read -r second; answer "$second"; answer "$first""#)?;
    let (db, receipts) = tokio::join!(engine.fixture(DB).into_future(), engine.fixture(RECEIPTS).into_future());
    assert_eq!((db?.database.as_str(), receipts?.name.as_str()), ("f1_db", "f1-receipts"));
    Ok(())
}

// --- [ENDINGS]

#[rstest]
fn a_lease_ends_with_its_scope_and_the_engine_serves_the_next_runtime(#[values(Ending::Dropped, Ending::Abandoned, Ending::Released)] ending: Ending) -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let engine = engine(folder.path(), "")?;
    runtime()?.block_on(async {
        match ending {
            Ending::Dropped => drop(engine.fixture(DB).await?),
            Ending::Abandoned => drop(cancel_after(0, engine.fixture(DB).into_future()).await),
            Ending::Released => engine.fixture(DB).await?.release().await?,
        }
        Ok::<_, FixtureError>(())
    })?;
    runtime()?.block_on(async { engine.fixture(DB).await?.release().await })?;
    let requests = received(folder.path())?;
    let granted = requests.iter().zip(1..).filter(|(request, _)| request.method == "acquire").map(|(_, number)| json!({ "handle": 10 * number })).collect::<Vec<_>>();
    let released = requests.iter().filter(|request| request.method == "release").map(|request| request.params.clone()).collect::<Vec<_>>();
    assert_eq!((granted.len(), &granted), (2, &released), "leases one engine granted, then released");
    Ok(())
}

#[rstest]
#[case::port_out_of_range(r#""PORT":"5432""#, r#""PORT":"0""#, |error: &FixtureError| matches!(error, FixtureError::Unset(_)))]
#[case::resource_left_out(r#"'"db":{"#, r#"'"other":{"#, |error: &FixtureError| matches!(error, FixtureError::Absent { part: Part::Resource("db"), .. }))]
#[tokio::test]
async fn a_lease_whose_values_do_not_fit_is_given_back(#[case] stated: &str, #[case] given: &str, #[case] is_wanted: fn(&FixtureError) -> bool) -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let engine = engine(folder.path(), "")?;
    let script = fs_err::read_to_string(folder.path().join("internal"))?;
    fs_err::write(folder.path().join("internal"), script.replace(stated, given))?;
    let refused = engine.fixture(DB).await;
    assert!(refused.as_ref().is_err_and(is_wanted), "{refused:?}");
    engine.fixture(RECEIPTS).await?.release().await?;
    let methods = received(folder.path())?.into_iter().map(|request| request.method).collect::<Vec<_>>();
    assert_eq!(methods, ["acquire", "release", "acquire", "release"]);
    Ok(())
}

// --- [FAILURES]

#[rstest]
#[case::invalid_field(json!({ "code": -32602, "message": "cause", "data": "resources[0].request.postgres" }), Ok("resources[0].request.postgres"))]
#[case::absent_schema(json!({ "code": -32000, "message": "cause", "data": { "class": "refused" } }), Err(FailureClass::Refused))]
#[case::no_class(json!({ "code": -32603, "message": "cause" }), Err(FailureClass::Defect))]
#[tokio::test]
async fn a_refusal_names_the_field_it_is_about_or_its_class(#[case] error: serde_json::Value, #[case] want: Result<&str, FailureClass>) -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let refusal = json!({ "jsonrpc": "2.0", "id": 1, "error": error });
    let refused = engine(folder.path(), &format!("read -r line; echo '{refusal}'"))?.fixture(DB).await;
    let found = match &refused {
        Err(FixtureError::Invalid { field, message }) => (Ok(field.as_str()), message.as_str()),
        Err(FixtureError::Refused { class, message }) => (Err(*class), message.as_str()),
        other => return Err(format!("{other:?}").into()),
    };
    assert_eq!(found, (want, "cause"));
    Ok(())
}

#[tokio::test]
async fn an_engine_that_ends_gives_its_status_to_every_later_call_and_the_next_fixture_starts_another() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let engine = engine(folder.path(), r#"[ -e ended ] || { read -r line; answer "$line"; read -r line; touch ended; exec >&-; cat >/dev/null; exit 69; }"#)?;
    let lost = engine.fixture(DB).own().await?;
    for operation in [lost.crash().await, lost.start().await, lost.release().await] {
        assert_matches!(operation, Err(FixtureError::Ended { status: Some(status) }) if status.code() == Some(69));
    }
    assert_eq!(engine.fixture(DB).await?.database, "f1_db");
    Ok(())
}

#[rstest]
#[case::no_json("half an answ")]
#[case::answer_to_no_call(r#"{"jsonrpc":"2.0","id":99,"result":null}"#)]
#[tokio::test]
async fn a_line_no_engine_writes_ends_every_call_under_way(#[case] line: &str) -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let engine = engine(folder.path(), &format!("read -r first; read -r second; echo '{line}'"))?;
    let (first, second) = tokio::join!(engine.fixture(DB).into_future(), engine.fixture(RECEIPTS).into_future());
    for error in [first.err(), second.err()] {
        assert_matches!(error, Some(FixtureError::Unreadable { line: found }) if found == line);
    }
    Ok(())
}
