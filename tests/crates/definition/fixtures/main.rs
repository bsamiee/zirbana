use core::assert_matches;
use core::error::Error;
use core::panic::AssertUnwindSafe;
use std::collections::BTreeMap;
use std::io;
use std::panic::{catch_unwind, resume_unwind};
use std::path::Path;

use rstest::rstest;
use serde::Deserialize;
use serde_json::json;
use tokio::runtime::{Builder, Runtime};
use zirbana_faults::abandoned;
use zirbana_fixtures::{Engine, FixtureError};
use zirbana_resources::{App, AppProcess, Channel, Queue, QueueSender, RelationalDatabase, Request, Resource, Value, Variables, record};

// --- [FIXTURES] ------------------------------------------------------------------------

const DATABASE: Request = Request { key: "db", declaration: r#"{"postgres":{}}"#, local: None };
const DB: Resource<RelationalDatabase> = Resource::new("shop", "ZIRBANA_DB").with_request(DATABASE);

record! {
    struct Endpoint {
        port: i64 = "PORT",
        public_url: String = "PUBLIC_URL",
    }
}

struct Receipt;

const ANSWERS: &str = r#"
number=0
while read -r line; do
    printf '%s\n' "$line" >>requests
    number=$((number + 1))
    result=null
    case $line in *'"method":"acquire"'*)
        db='"HOST":"127.0.0.1","PORT":"5432","USER":"shop","PASSWORD":"word","DATABASE":"f1_db","URL":"u","POOL_URL":"p","READ_URL":"r","TLS":"false"'
        receipts='"STORE":"postgres","URL":"u","POOL_URL":"p","NAME":"f1-receipts","TLS":"false"'
        web='"HOST":"127.0.0.1","PORT":"49160","URL":"http://127.0.0.1:49160/","PUBLIC_URL":"http://web.api.f1.localhost:49160/"'
        variables='"ZIRBANA_DB_DATABASE":"f1_db"'
        result="{\"handle\":${number}0,\"values\":{\"resources\":{\"db\":{$db},\"receipts\":{$receipts}},\"processes\":{\"web\":{$web},\"worker\":{}},\"variables\":{$variables}}}" ;;
    esac
    printf '{"jsonrpc":"2.0","id":%s,"result":%s}\n' "$number" "$result"
done
"#;

fn engine(folder: &Path, script: &str) -> io::Result<Engine> {
    fs_err::write(folder.join("internal"), script)?;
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

fn runtime() -> io::Result<Runtime> { Builder::new_current_thread().build() }

#[derive(Debug, Clone, Copy)]
enum Ending {
    Dropped,
    Panicked,
    Abandoned,
    Released,
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[tokio::test]
async fn one_request_leases_all_resources_of_a_fixture() -> Result<(), Box<dyn Error>> {
    let (folder, local) = (tempfile::tempdir()?, Some(r#"{"postgres":{"work_mem":"8MB"}}"#));
    let db = DB.with_request(Request { local, ..DATABASE });
    let receipts = Resource::<Channel<QueueSender, Receipt>>::new("shop", "ZIRBANA_RECEIPTS").with_request(Request { key: "receipts", declaration: r#"{"queue":{"name":"receipts"}}"#, local });
    let shop = engine(folder.path(), ANSWERS)?.fixture((db, receipts.queue())).own().await?;
    let whole: &Channel<Queue, Receipt> = &shop.1;
    assert_eq!((shop.0.database.as_str(), shop.0.port.get(), whole.name.as_str()), ("f1_db", 5432, "f1-receipts"));
    shop.crash(db).await?;
    let local = json!({ "postgres": { "work_mem": "8MB" } });
    let resources = json!([{ "key": "db", "request": { "postgres": {} }, "local": local }, { "key": "receipts", "request": { "queue": { "name": "receipts" } }, "local": local }]);
    let wanted = [Received { method: "acquire".to_owned(), params: json!({ "resources": resources, "instance": "own" }) }, Received {
        method: "perform".to_owned(),
        params: json!({ "handle": 10, "action": { "resource": "db", "operation": "crash" } }),
    }];
    assert_eq!(received(folder.path())?, wanted);
    Ok(())
}

#[tokio::test]
async fn a_running_app_gives_its_addresses_connections_and_variables_and_loses_one_process_at_a_time() -> Result<(), Box<dyn Error>> {
    const WEB: AppProcess<Endpoint> = AppProcess::new("api", "web");
    const WORKER: AppProcess<()> = AppProcess::new("api", "worker");
    let folder = tempfile::tempdir()?;
    let api = engine(folder.path(), ANSWERS)?.fixture(App { name: "api" }).await?;
    let web = api.process(WEB)?;
    assert_eq!((web.port, web.public_url.as_str(), api.resource(DB)?.database.as_str()), (49160, "http://web.api.f1.localhost:49160/", "f1_db"));
    assert_eq!(api.variables(), &BTreeMap::from([("ZIRBANA_DB_DATABASE".to_owned(), "f1_db".to_owned())]));
    api.process(WORKER)?;
    assert_matches!(api.process(AppProcess::<()>::new("api", "mailer")), Err(FixtureError::Absent { part: "process", key: "mailer" }));
    api.stop(WORKER).await?;
    let wanted = [Received { method: "acquire".to_owned(), params: json!({ "app": "api", "instance": "shared" }) }, Received {
        method: "perform".to_owned(),
        params: json!({ "handle": 10, "action": { "process": "worker", "operation": "stop" } }),
    }];
    assert_eq!(received(folder.path())?, wanted);
    Ok(())
}

#[tokio::test]
async fn a_resource_without_a_request_and_an_absent_engine_are_refused() -> Result<(), Box<dyn Error>> {
    let engine = Engine { executable: "absent".into(), ..Engine::default() };
    let mail = Resource::<RelationalDatabase>::new("mail", "ZIRBANA_DB");
    assert_matches!(engine.fixture((DB, mail)).await, Err(FixtureError::Undeclared { variable: "ZIRBANA_DB" }), "a resource without a request");
    assert_matches!(engine.fixture(DB).await, Err(FixtureError::Start { .. }), "an engine that is absent");
    Ok(())
}

// --- [ENDINGS]

#[rstest]
fn a_lease_ends_with_its_scope_and_the_engine_serves_the_next_runtime(#[values(Ending::Dropped, Ending::Panicked, Ending::Abandoned, Ending::Released)] ending: Ending) -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let engine = engine(folder.path(), ANSWERS)?;
    let first = runtime()?;
    let scope = async {
        match ending {
            Ending::Dropped => drop(engine.fixture(DB).await?),
            Ending::Panicked => {
                let _db = engine.fixture(DB).await?;
                resume_unwind(Box::new("the test failed"))
            }
            Ending::Abandoned => drop(abandoned(0, engine.fixture(DB).into_future()).await),
            Ending::Released => engine.fixture(DB).await?.release().await?,
        }
        Ok::<_, FixtureError>(())
    };
    catch_unwind(AssertUnwindSafe(|| first.block_on(scope))).unwrap_or(Ok(()))?;
    drop(first);
    runtime()?.block_on(async { engine.fixture(DB).await?.release().await })?;
    let requests = received(folder.path())?;
    let granted = requests.iter().zip(1..).filter(|(request, _)| request.method == "acquire").map(|(_, number)| json!({ "handle": 10 * number })).collect::<Vec<_>>();
    let released = requests.iter().filter(|request| request.method == "release").map(|request| request.params.clone()).collect::<Vec<_>>();
    assert_eq!((granted.len(), &granted), (2, &released), "leases one engine granted, then released");
    Ok(())
}

#[tokio::test]
async fn an_engine_that_ends_gives_its_status_and_the_next_fixture_starts_another() -> Result<(), Box<dyn Error>> {
    let folder = tempfile::tempdir()?;
    let engine = engine(folder.path(), &format!("[ -e requests ] || {{ read -r line && touch requests; exit 69; }}\n{ANSWERS}"))?;
    assert_matches!(engine.fixture(DB).await, Err(FixtureError::Ended { status: Some(status) }) if status.code() == Some(69));
    assert_eq!(engine.fixture(DB).await?.database, "f1_db");
    Ok(())
}
