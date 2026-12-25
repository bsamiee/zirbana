use core::error::Error;
use std::sync::Arc;

use hyper::Method;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana_accounts::aws_sdk::AccessKey;
use zirbana_docker_tests::{Store, store};
use zirbana_faults::{Fault, Line, wire};
use zirbana_object_storage::{AddressingStyle, ObjectStorage};

use crate::support::machine::{Machine, app};
use crate::support::succeeded;

// --- [VALUES] --------------------------------------------------------------------------

const KEY: AccessKey<'static> = AccessKey { id: "archive", secret: "archive-secret", session_token: None };

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct Archived {
    archives: Vec<Kept>,
}

#[derive(Deserialize)]
struct Kept {
    id: Uuid,
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_backup_after_one_whose_answer_was_lost_captures_the_database_again() -> Result<(), Box<dyn Error>> {
    let (machine, line, endpoint) = (Machine::start("archived").await?, Arc::new(Line::new(Fault::KilledAfter, 0)), store(Store::Seaweedfs, KEY.id, KEY.secret)?);
    ObjectStorage::compatible(&endpoint, "us-east-1", KEY, AddressingStyle::Path).s3().create_bucket().bucket("archives").send().await?;
    let (relayed, _relay) = wire::http_over_tcp(endpoint.trim_start_matches("http://").parse()?, &line, |method, _| *method == Method::PUT).await?;
    let define = |at: &str| {
        let kept = json!({ "s3Compatible": { "bucket": "archives", "endpoint": at, "region": "us-east-1" } });
        machine.define(
            &json!([app("web", &json!({ "db": { "postgres": {} } }), &json!({ "serve": { "entry": ["sleep", "infinity"], "keep": { "stop": { "signal": "KILL" } } } }))]),
            &json!({ "backup": { "store": kept } }),
        )
    };
    let backup = |command: &str| {
        let mut engine = machine.engine(&["backup", command, "--json", "production"]);
        engine.envs([("S3_ACCESS_KEY_ID", KEY.id), ("S3_SECRET_ACCESS_KEY", KEY.secret)]);
        engine
    };
    let archived =
        async |command: &str| -> Result<Vec<Uuid>, Box<dyn Error>> { Ok(read::<Archived>(succeeded(backup(command).output().await?)?.as_bytes())?.archives.into_iter().map(|kept| kept.id).collect()) };
    define(&format!("http://{relayed}"))?;
    machine.converge().await?;
    let ended = line.until_killed(backup("create").output()).await;
    assert!(ended.is_none(), "the command ends before it hears of its upload: {ended:?}");

    define(&endpoint)?;
    let lost = archived("list").await?;
    let created = archived("create").await?;
    assert_eq!((lost.len(), created.len(), archived("list").await?), (1, 1, [created, lost].concat()), "a new archive beside the one whose answer was lost, the newest first");
    Ok(())
}
