use core::assert_matches;
use std::{env, io};

use async_trait::async_trait;
use http::StatusCode;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use sysexits::ExitCode;
use tokio::process::Command;
use uuid::Uuid;
use zirbana::reference::{Address, Segment};
use zirbana_accounts::{Identity, ObjectReference};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, connected, reply};
use zirbana_deployment::FailureClass;
use zirbana_deployment::requests::backups::BackupRestore;
use zirbana_deployment::requests::{Failure, Operation, OperationResult};
use zirbana_provisioning::{graph::Action, outputs::Outputs, record::Record};

use super::{CommandOutput, Project};

// --- [FIXTURES] ------------------------------------------------------------------------

const OWNER: Uuid = Uuid::from_u128(1);
const SERVER: Uuid = Uuid::max();

#[derive(Debug)]
struct RestrictedCluster(Shelf);

#[async_trait]
impl Cloud for RestrictedCluster {
    async fn reset(&self) -> Outcome { self.0.reset().await }

    async fn answer(&self, request: Request<Bytes>) -> Reply {
        match request.uri().path().rsplit_once('/') {
            Some((_, "ca")) => reply(StatusCode::FORBIDDEN, "{}"),
            _ => self.0.answer(request).await,
        }
    }
}

#[derive(Deserialize)]
struct Listing {
    backups: [Backup; 1],
}

#[derive(Deserialize)]
struct Backup {
    id: String,
}

fn declared(hosted: &Value) -> Value {
    json!({
        "apps": [{ "id": "app:web", "source": { "node": { "path": "./web" } }, "resources": { "db": { "postgres": {} } }, "processes": { "web": { "entry": ["node", "server.ts"] } } }],
        "environments": [{
            "id": "environment:production",
            "machines": [{ "id": "machine:web", "capacity": { "ssh": { "host": "127.0.0.1", "port": 1 } } }],
            "instances": [{ "id": "instance:rows", "service": "postgres", "serves": ["app:web"], "hosted": hosted }]
        }]
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::archive_without_source("archive", &Uuid::nil().to_string())]
#[case::unrestorable_resource("resource", "machine:web")]
#[case::machine_bucket("resource", "machine:web/bucket:media")]
#[case::shared_bucket_with_a_resource_key("resource", "bucket:product_images")]
#[case::app_bucket_with_a_shared_name("resource", "app:shop/bucket:product-images")]
fn an_invalid_restore_is_refused_before_evaluating_the_project(#[case] field: &str, #[case] value: &str) -> io::Result<()> {
    let project = Project::new(&[("backend.ts", r#"import { writeFileSync } from "node:fs"; writeFileSync("evaluated", "");"#)])?;
    let preview = project.invoke::<Value>(BackupRestore::NAME, json!({ "environment": "production", (field): value }))?;
    let apply = CommandOutput::capture(&mut project.engine(&["backup", "restore", "production", &format!("--{field}"), value, "--apply"]))?;
    assert_matches!(
        (preview, &apply.status, fs_err::exists(project.path("evaluated"))?),
        (OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, partial: None, run: None, .. }) }, Ok(ExitCode::DataErr), false),
        "{apply:?}"
    );
    Ok(())
}

#[test]
fn a_limit_on_a_saved_removal_is_refused_before_its_run_is_recorded() -> io::Result<()> {
    let project = Project::declaring(&json!({ "environments": [{ "id": "environment:production" }] }))?;
    let saved = CommandOutput::capture(&mut project.engine(&["destroy", "production", "--out", "removal.json"]))?;
    assert_eq!(saved.status, Ok(ExitCode::Ok), "{saved:?}");
    let limited = project.invoke::<Value>("apply", json!({ "plan": "removal.json", "parallel": 2 }))?;
    assert_matches!(limited, OperationResult::Failed { failure: deref!(Failure { class: FailureClass::Refused, run: None, .. }) });
    Ok(())
}

#[test]
#[cfg_attr(target_os = "macos", ignore = "macOS trusts the authorities of its keychain alone")]
fn a_hosted_restore_reuses_its_order_and_keeps_the_original_until_administrator_access() -> Outcome {
    let provider = json!({ "digitalocean.postgres": { "region": "nyc3", "size": "db-s-2vcpu-4gb" } });
    let project = Project::declaring(&declared(&provider))?;
    let instance = "instance:rows".parse::<Address>()?;
    let [runtime, order] = [Segment::Runtime, Segment::Backup].map(|part| instance.child(part));
    let source = ObjectReference { identity: Identity { id: SERVER.to_string(), immutable: SERVER.to_string() }, owner: Some(OWNER), account: None, scope: None };
    let recording = project.update_state("production", |state| {
        let held = state.records.entry(runtime.clone()).or_default();
        held.intend(&runtime, Action::Create, json!({ "instance": "rows", "resource": "db-rows", "provider": provider, "major": 18, "machines": [], "origin": {} }), Value::Null, None)?;
        held.complete(Outputs::default().with("object", &source)?);
        Ok(())
    });
    let servers = Shelf::digitalocean(|objects| {
        objects.publish("databases", &json!({ "region": "nyc3", "status": "online", "version": "18", "rules": [] }));
        objects.stock("databases", &format!("databases/{SERVER}"), &json!({ "id": SERVER, "tags": [format!("owning-request:{OWNER}")] }));
        objects.stock("backups", &format!("databases/{SERVER}/backups/1"), &json!({ "created_at": "2026-12-24T03:00:00Z", "size_gigabytes": 1.5 }));
    });
    connected(RestrictedCluster(servers), |internet, serving| {
        serving.block_on(recording)?;
        let trusted = env::var_os("SSL_CERT_FILE").ok_or("the internet states its authority")?;
        let run = |operation: &[&str], arguments: &[&str]| -> Outcome<_> {
            let mut command = Command::from(project.engine(operation));
            command.args(arguments).arg("--json").env("HTTPS_PROXY", &internet.address).env("SSL_CERT_FILE", &trusted).env("DIGITALOCEAN_TOKEN", "token");
            Ok((CommandOutput::from(serving.block_on(async { command.output().await })?), internet.written()))
        };
        let restore = &["backup", "restore", "production", "rows"];
        let (listed, listing) = run(restore, &[])?;
        let Listing { backups: [Backup { id }] } = listed.report(ExitCode::Ok)?;
        let (planned, sent) = run(restore, &[&id, "--out", "restore.json"])?;
        assert_eq!((&planned.status, listing, sent), (&Ok(ExitCode::Ok), 0, 0), "{planned:?}");
        let (unknown, writes) = run(restore, &["2026-12-23T03:00:00Z", "--apply"])?;
        assert_eq!((&unknown.status, writes), (&Ok(ExitCode::DataErr), 0), "{unknown:?}");

        let store = project.store("production")?;
        let environment = "production".parse()?;
        let state = || serving.block_on(store.read(&environment));
        let (first, ordered) = run(restore, &[&id, "--apply"])?;
        let pending = state()?;
        let replacement = pending.held(&order)?.ok_or("missing replacement after ordering")?;
        assert_ne!(replacement.identity, source.identity);
        assert_eq!((pending.held(&runtime)?.as_ref(), replacement.owner), (Some(&source), pending.record(&order).and_then(Record::basis)));

        let (again, repeated) = run(&["apply"], &["--plan", "restore.json"])?;
        let retried = state()?;
        let former = retried.record(&order).and_then(|record| record.outputs()?.values.get("former")).ok_or("missing former server")?;
        let former: ObjectReference = serde_path_to_error::deserialize(former)?;
        let refused = Ok(ExitCode::NoPerm);
        assert_eq!((&first.status, ordered, &again.status, repeated), (&refused, 1, &refused, 0), "{first:?}, then {again:?}");
        assert_eq!((retried.held(&runtime)?.as_ref(), retried.held(&order)?, &former), (Some(&source), Some(replacement), &source));
        Ok(())
    })
}
