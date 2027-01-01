use core::error::Error;
use core::time::Duration;
use std::{io, thread};

use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::TempDir;
use zirbana_faults::cancel_after;
use zirbana_fixtures::{Engine, FailureClass, FixtureError};
use zirbana_resources::{App, AppProcess, RelationalDatabase, Request, Resource};

// --- [VALUES] --------------------------------------------------------------------------

const DB: Resource<RelationalDatabase, Request> =
    Resource::new("shop", "ZIRBANA_DB").with_request(Request { key: "db", declaration: "{\n  \"postgres\": {}\n}", local: Some(r#"{"postgres":{"work_mem":"8MB"}}"#) });

const LEDGER: Resource<RelationalDatabase, Request> = Resource::new("shop", "ZIRBANA_LEDGER").with_request(Request { key: "ledger", declaration: "{}", local: None });

// --- [TYPES] ---------------------------------------------------------------------------

struct StandIn {
    folder: TempDir,
    engine: Engine,
}

impl StandIn {
    const GRANT: &str = concat!(
        r#"{"handle":17,"values":{"resources":{"db":{"HOST":"127.0.0.1","PORT":"5432","USER":"shop","PASSWORD":"word","DATABASE":"shop","#,
        r#""URL":"u","POOL_URL":"p","READ_URL":"r","TLS":"false"}},"processes":{"web":{}},"variables":{}}}"#
    );

    fn granting(next: &str) -> io::Result<Self> { Self::answering("result", Self::GRANT, next) }

    fn answering(member: &str, answer: &str, next: &str) -> io::Result<Self> {
        let folder = tempfile::tempdir()?;
        let line = format!(r#"{{"jsonrpc":"2.0","id":1,"{member}":{answer}}}"#);
        fs_err::write(folder.path().join("internal"), format!("head -n 1 >requests\nprintf '%s\\n' '{line}'\n{next}\ncat >>requests\nmv requests ended\nexit 69\n"))?;
        let engine = Engine { executable: "sh".into(), directory: folder.path().to_owned(), ..Engine::default() };
        Ok(Self { folder, engine })
    }

    fn requests(&self) -> Result<Vec<Received>, Box<dyn Error>> {
        let ended = self.folder.path().join("ended");
        while !fs_err::exists(&ended)? {
            thread::sleep(Duration::from_millis(5));
        }
        Ok(fs_err::read_to_string(ended)?.lines().map(|line| serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(line))).collect::<Result<_, _>>()?)
    }
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
struct Received {
    method: String,
    params: Value,
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_request_takes_along_what_its_definition_says_for_the_machines_of_a_team() -> Result<(), Box<dyn Error>> {
    let host = StandIn::granting("")?;
    drop(host.engine.fixture(DB).await?);
    let db = json!({ "key": "db", "request": { "postgres": {} }, "local": { "postgres": { "work_mem": "8MB" } } });
    assert_eq!(host.requests()?, [Received { method: "acquire".to_owned(), params: json!({ "resources": [db], "instance": "shared" }) }]);
    Ok(())
}

#[rstest]
#[case::whose_test_stopped_waiting(async |engine: &Engine| cancel_after(0, engine.fixture(DB)).await.transpose().map(drop), None)]
#[case::without_a_resource_it_was_asked_for(async |engine: &Engine| engine.fixture(LEDGER).await.map(drop), Some("no resource `ledger` of app `shop`"))]
#[case::asked_for_a_process_of_another_app(
    async |engine: &Engine| engine.fixture(App { name: "shop" }).await?.process(AppProcess::<()>::new("mail", "web")).map(drop),
    Some("no process `web` of app `mail`")
)]
#[tokio::test]
async fn a_lease_that_its_test_cannot_use_is_given_back(#[case] lease: impl AsyncFn(&Engine) -> Result<(), FixtureError>, #[case] absent: Option<&str>) -> Result<(), Box<dyn Error>> {
    let host = StandIn::granting("")?;
    let refused = lease(&host.engine).await.err();
    let is_named = |error: &FixtureError| absent.is_some_and(|absent| error.reason.contains(absent));
    assert_eq!(refused.as_ref().map(|error| (error.class, is_named(error))), absent.map(|_| (FailureClass::Refused, true)), "{refused:?}");
    let methods = host.requests()?.into_iter().map(|request| request.method).collect::<Vec<_>>();
    assert_eq!(methods, ["acquire"], "what the engine is asked before its input closes");
    Ok(())
}

#[rstest]
#[case::for_a_field(r#"{"code":-32602,"message":"cause","data":"resources[0].request"}"#, FailureClass::Refused, "cause (resources[0].request)")]
#[case::for_a_class(r#"{"code":-32000,"message":"cause","data":{"class":"forbidden"}}"#, FailureClass::Forbidden, "cause")]
#[case::without_a_class(r#"{"code":-32603,"message":"cause"}"#, FailureClass::Defect, "cause")]
#[tokio::test]
async fn a_refused_lease_names_its_field_or_its_class(#[case] error: &str, #[case] class: FailureClass, #[case] reason: &str) -> Result<(), Box<dyn Error>> {
    let StandIn { engine, folder: _folder } = StandIn::answering("error", error, "")?;
    assert_eq!(engine.fixture(DB).await.err(), Some(FixtureError { class, reason: reason.to_owned() }));
    Ok(())
}

#[rstest]
#[case::without_an_answer("exec >&-", FailureClass::Unavailable, "ended with exit status: 69")]
#[case::with_a_line_that_is_no_answer(r"printf 'half\nan answer\n'", FailureClass::Defect, "cannot read: half")]
#[tokio::test]
async fn an_engine_that_breaks_off_gives_its_reason_to_every_later_call(#[case] last: &str, #[case] class: FailureClass, #[case] reason: &str) -> Result<(), Box<dyn Error>> {
    let StandIn { engine, folder: _folder } = StandIn::granting(&format!("head -n 1 >/dev/null\n{last}"))?;
    let lost = engine.own_fixture(DB).await?;
    for operation in [lost.crash().await, lost.release().await] {
        assert!(operation.as_ref().is_err_and(|error| error.class == class && error.reason.contains(reason)), "{operation:?}");
    }
    Ok(())
}
