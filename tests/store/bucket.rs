use core::assert_matches;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::io;
use std::sync::Arc;

use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use aws_sdk_s3::{Client, Config};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use oci_spec::image::Digest;
use semver::Version;
use serde_json::{Value, json};
use tiny_http::{Header, Method, Response, Server};
use zirbana_document::definition::Project;
use zirbana_document::definition::DocumentError;
use zirbana_document::error::{By, Field, Refusal, Subject};
use zirbana_document::names::Name;
use zirbana_state::bucket::{ObjectKind, StateKey, Store, object};
use zirbana_state::environment::{DeploymentIdentity, ClaimStore};
use zirbana_state::error::StateFailure;
use zirbana_state::journal::{NativeReceipt, OperationAction, OperationOutcome};
use zirbana_state::unit::{Holder, Revision, Scope};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Decoded(#[from] serde_path_to_error::Error<serde_json::Error>),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn ann() -> Result<Holder, jiff::Error> {
    Ok(Holder { user: "ann".into(), host: "ann-mac.local".into(), engine: Version::new(0, 7, 0), command: "zirbana apply production".into(), started: "2026-11-25T09:30:07Z".parse()? })
}

#[test]
fn each_unit_keeps_one_document_under_its_backend_and_own_identity() -> Result<(), Failure> {
    let (tools, shop) = (Name::try_new("tools")?, Name::try_new("shop-api")?);
    let rows = [
        (&tools, Scope::Account, "tools/account/state"),
        (&tools, Scope::Machine(Name::try_new("web-1")?), "tools/machine/web-1/state"),
        (&shop, Scope::Environment(Name::try_new("production")?), "shop-api/environment/production/state"),
        (&tools, Scope::App(Name::try_new("api")?), "tools/app/api/state"),
    ];
    let named = rows.each_ref().map(|(backend, unit, _)| object(backend, unit));
    assert_eq!(named, rows.map(|(_, _, want)| want.to_owned()));
    let now = ann()?.started;
    let first = Revision::new(now);
    let second = Revision::new(now);
    assert_eq!(first.object(&tools, &Scope::Account), format!("tools/account/history/{}.age", first.id));
    assert_ne!(first.object(&tools, &Scope::Account), second.object(&tools, &Scope::Account), "the timestamp can repeat without reusing an immutable object");
    Ok(())
}

#[test]
fn a_backup_cannot_target_the_backends_state_bucket() {
    let document = format!(
        r#"{{"schema":"{}","backend":"tools","state":{{"aws.s3":{{"bucket":"tools-state"}}}},
            "environments":[{{"id":"environment:production","backup":{{"aws.s3":{{"bucket":"tools-state","region":"us-west-2"}}}}}}]}}"#,
        env!("CARGO_PKG_VERSION"),
    );
    assert_matches!(Project::from_json(document.as_bytes()), Err(DocumentError::Rules { diagnostics, .. }) if diagnostics.iter().any(|diagnostic| matches!(
        &diagnostic.refusal, Refusal::Unhonored { subject, field: Field::Backup, by: By::Backup, .. }
            if matches!(subject.as_ref(), Subject::Thing { name, .. } if name.as_ref() == "production")
    )));
}

#[test]
fn a_claim_preserves_its_holder_wire_fields() -> Result<(), Failure> {
    const LOCK: &str = include_str!("../fixtures/store/lock.json");
    assert_eq!(serde_json::to_value(ann()?)?, zirbana_document::wire::read::<Value>(LOCK.as_bytes())?, "user, host, engine version, command, and start, and no expiry");
    Ok(())
}

fn bucket(backend: Name) -> io::Result<(Server, Store)> {
    let server = Server::http((Ipv4Addr::LOCALHOST, 0)).map_err(io::Error::other)?;
    let address = server.server_addr().to_ip().ok_or_else(|| io::Error::other("S3 peer has no TCP address"))?;
    let client = Client::from_conf(
        Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
            .endpoint_url(format!("http://{address}"))
            .region(Region::new("us-west-2"))
            .credentials_provider(Credentials::new("s3-peer", "s3-peer-fixture", None, None, "loopback"))
            .force_path_style(true)
            .build(),
    );
    Ok((server, Store::from_client(backend, "tools-state".into(), &client)))
}

fn header(name: &str, value: &str) -> io::Result<Header> { Header::from_bytes(name.as_bytes(), value.as_bytes()).map_err(|()| io::Error::other(format!("invalid {name} fixture header"))) }

#[tokio::test]
async fn a_bucket_claim_names_the_existing_holder_returned_by_s3() -> Result<(), Failure> {
    let backend = Name::try_new("tools")?;
    let unit = "environment/production".parse::<Scope>()?;
    let (server, store) = bucket(backend.clone())?;
    let holder = ann()?;
    let contender = Holder { user: "bob".into(), ..holder.clone() };
    let later = include_str!("../fixtures/store/lock.json").trim_end().replace('}', r#","pid":4242}"#);
    let held: Value = zirbana_document::wire::read(later.as_bytes())?;
    let body = json!({"version":"ac6c3f25-36c4-4552-9891-fb5e370291f8", "claim":held, "state":null, "credentials":null, "history":null, "archive":null});
    let peer = tokio::task::spawn_blocking(move || {
        let request = server.recv_timeout(Duration::from_secs(15))?.ok_or_else(|| io::Error::other("S3 peer received no request for the active record"))?;
        assert_eq!(
            (request.method(), request.url().split('?').next()),
            (&Method::Get, Some("/tools-state/tools/environment/production/state")),
            "a claim first reads the selected environment's full object key"
        );
        let tag = header("ETag", "\"d3b07384d113edec49eaa6238ad5ff00\"")?;
        request.respond(Response::from_string(body.to_string()).with_header(tag))
    });
    let claim = tokio::time::timeout(Duration::from_secs(15), store.lock(unit.clone(), &contender));
    let (refused, answered) = tokio::join!(claim, peer);
    answered.map_err(io::Error::from)??;
    let refused = refused.map_err(io::Error::other)?;
    assert_matches!(&refused, Err(StateFailure::Held { backend: actual, unit: scope, holder: claimed }) if *actual == backend && *scope == unit && **claimed == holder,
        "the operation returns the existing holder and the requested scope");
    Ok(())
}

#[tokio::test]
async fn releasing_the_claim_cannot_publish_a_refused_state_change() -> Result<(), Box<dyn core::error::Error>> {
    let (server, store) = bucket(Name::try_new("tools")?)?;
    let identity = age::pq::Identity::generate();
    let old = Value::String(STANDARD.encode(age::encrypt(&identity.to_public(), b"previously committed account state")?));
    let original = old.clone();
    let peer = tokio::task::spawn_blocking(move || -> io::Result<Value> {
        let mut stored = json!({ "version": uuid::Uuid::new_v4(), "claim": null, "state": original, "credentials": null, "history": null, "archive": null });
        let mut refused = false;
        loop {
            let mut request = server.recv_timeout(Duration::from_secs(10))?.ok_or_else(|| io::Error::other("state claim was never released"))?;
            assert_eq!(request.url().split('?').next(), Some("/tools-state/tools/account/state"));
            let body = match request.method() {
                Method::Get => stored.to_string(),
                Method::Put => {
                    let tag = stored.get("version").ok_or_else(|| io::Error::other("missing record version"))?.to_string();
                    assert!(request.headers().iter().any(|value| value.field.equiv("If-Match") && value.value.as_str() == tag));
                    let incoming: Value = zirbana_document::wire::read(io::read_to_string(request.as_reader())?.as_bytes()).map_err(io::Error::other)?;
                    if !refused && incoming.get("state") != stored.get("state") {
                        refused = true;
                        request.respond(Response::from_string("<Error><Code>AccessDenied</Code></Error>").with_status_code(403))?;
                        continue;
                    }
                    stored = incoming;
                    String::new()
                }
                method => return Err(io::Error::other(format!("unexpected S3 operation {method}"))),
            };
            let tag = header("ETag", &stored.get("version").ok_or_else(|| io::Error::other("missing record version"))?.to_string())?;
            request.respond(Response::from_string(body).with_header(tag))?;
            if refused && stored.get("claim") == Some(&Value::Null) {
                return Ok(stored);
            }
        }
    });
    let mut claim = store.lock(Scope::Account, &ann()?).await?;
    let root = StateKey::from(identity);
    let refused = claim.seal(ObjectKind::State, &root, b"declined").await;
    assert_matches!(refused, Err(StateFailure::Answered { bucket, method, object, status, .. })
        if bucket == "tools-state" && method.as_str() == "PUT" && object == "tools/account/state" && status.as_u16() == 403);
    claim.release().await?;
    let stored = peer.await??;
    assert_eq!((stored.get("state"), stored.get("claim"), stored.get("owner")), (Some(&old), Some(&Value::Null), None));
    Ok(())
}

#[tokio::test]
async fn a_refused_import_releases_only_the_legacy_claim_it_acquired() -> Result<(), Box<dyn core::error::Error>> {
    let (server, store) = bucket(Name::try_new("tools")?)?;
    let identity = age::pq::Identity::generate();
    let sealed = age::encrypt(&identity.to_public(), b"account")?;
    let root = StateKey::from(identity);
    let peer = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut claim = Vec::new();
        let mut refused = false;
        let tag = header("ETag", "\"original\"")?;
        loop {
            let mut request = server.recv_timeout(Duration::from_secs(5))?.ok_or_else(|| io::Error::other("legacy lock was never released"))?;
            let path = request.url().split('?').next().unwrap_or_default();
            match (request.method(), path) {
                (Method::Get, "/tools-state/tools/account/state" | "/tools-state/tools/account/credentials.age") =>
                    request.respond(Response::from_string("<Error><Code>NoSuchKey</Code></Error>").with_status_code(404))?,
                (Method::Get, "/tools-state/tools/account/state.age") => request.respond(Response::from_data(sealed.clone()).with_header(tag.clone()))?,
                (Method::Get, "/tools-state/" | "/tools-state") => request.respond(Response::from_string("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"))?,
                (Method::Put, "/tools-state/tools/account/lock") => {
                    assert!(request.headers().iter().any(|field| field.field.equiv("If-None-Match") && field.value == "*"));
                    request.as_reader().read_to_end(&mut claim)?;
                    request.respond(Response::empty(200).with_header(tag.clone()))?;
                }
                (Method::Get, "/tools-state/tools/account/lock") => request.respond(Response::from_data(claim.clone()).with_header(tag.clone()))?,
                (Method::Put, "/tools-state/tools/account/state") => {
                    assert!(request.headers().iter().any(|field| field.field.equiv("If-None-Match") && field.value == "*"));
                    refused = true;
                    request.respond(Response::from_string("<Error><Code>AccessDenied</Code></Error>").with_status_code(403))?;
                }
                (Method::Delete, "/tools-state/tools/account/lock") => {
                    assert!(refused && request.headers().iter().any(|header| header.field.equiv("If-Match") && header.value == tag.value));
                    return request.respond(Response::empty(204));
                }
                step => return Err(io::Error::other(format!("unexpected import request {step:?}"))),
            }
        }
    });
    let result = store.import_legacy(&Scope::Account, &root, &ann()?).await;
    assert_matches!(result, Err(StateFailure::Answered { status, bucket, method, object, .. })
        if status.as_u16() == 403 && bucket == "tools-state" && method.as_str() == "PUT" && object == "tools/account/state");
    peer.await??;
    Ok(())
}

#[tokio::test]
async fn a_second_claim_finishes_archiving_an_already_published_release() -> Result<(), Box<dyn core::error::Error>> {
    const CURRENT: &str = "/tools-state/tools/environment/production/state";
    let holder = ann()?;
    let identity = DeploymentIdentity { revision: Revision::new(holder.started), fingerprint: "checkout-d".into() };
    let history_key = format!("/tools-state/tools/environment/production/history/{}.age", identity.revision.id);
    let (server, store) = bucket(Name::try_new("tools")?)?;
    let environment = Name::try_new("production")?;
    let store = ClaimStore::Bucket { store, root: Arc::new(StateKey::generate()) };
    let peer_key = history_key.clone();
    let peer = tokio::task::spawn_blocking(move || -> io::Result<Value> {
        let mut current = json!({"version":"ac6c3f25-36c4-4552-9891-fb5e370291f8","claim":null,"state":null,"credentials":null,"history":null,"archive":null});
        let mut tag = header("ETag", "\"0\"")?;
        let mut writes = 0;
        let mut failed_archive = false;
        let mut history: Option<(Vec<u8>, Header)> = None;
        loop {
            let mut request = server.recv_timeout(Duration::from_secs(15))?.ok_or_else(|| io::Error::other("the recovered revision was never read"))?;
            let path = request.url().split('?').next().unwrap_or_default();
            match (request.method(), path) {
                (Method::Get, CURRENT) => request.respond(Response::from_string(current.to_string()).with_header(tag.clone()))?,
                (Method::Put, CURRENT) => {
                    assert!(request.headers().iter().any(|value| value.field.equiv("If-Match") && value.value == tag.value), "a mutable object uses its last observed ETag");
                    current = zirbana_document::wire::read(io::read_to_string(request.as_reader())?.as_bytes()).map_err(io::Error::other)?;
                    writes += 1;
                    tag = header("ETag", &format!("\"{writes}\""))?;
                    request.respond(Response::empty(200).with_header(tag.clone()))?;
                }
                (Method::Head, path) if path == peer_key && history.is_none() => request.respond(Response::empty(404))?,
                (Method::Put, path) if path == peer_key => {
                    assert!(request.headers().iter().any(|value| value.field.equiv("If-None-Match") && value.value == "*"), "an immutable snapshot is created conditionally");
                    match (failed_archive, &history) {
                        (false, _) => {
                            failed_archive = true;
                            request.respond(Response::from_string("<Error><Code>AccessDenied</Code></Error>").with_status_code(403))?;
                        }
                        (true, None) => {
                            let link =
                                request.headers().iter().find(|value| value.field.equiv("x-amz-meta-history")).cloned().ok_or_else(|| io::Error::other("archived snapshot lost its metadata"))?;
                            let mut content = Vec::new();
                            request.as_reader().read_to_end(&mut content)?;
                            history = Some((content, link));
                            request.respond(Response::empty(200).with_header(header("ETag", "\"archived\"")?))?;
                        }
                        (true, Some(_)) => request.respond(Response::from_string("<Error><Code>PreconditionFailed</Code></Error>").with_status_code(412))?,
                    }
                }
                (Method::Get, path) if path == peer_key => {
                    let (body, link) = history.ok_or_else(|| io::Error::other("read an archive that was never committed"))?;
                    assert_eq!(current.get("claim"), Some(&Value::Null));
                    request.respond(Response::from_data(body).with_header(link).with_header(header("ETag", "\"archived\"")?))?;
                    return Ok(current);
                }
                step => return Err(io::Error::other(format!("unexpected S3 request {step:?}"))),
            }
        }
    });

    let exercise = async {
        let mut first = store.open(&environment, &holder).await?;
        let revision = identity.revision;
        let when = holder.started;
        let guard: Digest = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".parse().map_err(io::Error::other)?;
        let intent = first.begin_release(identity.clone(), OperationAction::Apply, None, when).await?;
        let pending = first.state().basis()?;
        let failed = first.update(|draft| draft.commit_release(&intent, guard.clone(), when)).await;
        assert_matches!(failed, Err(StateFailure::Answered { method, bucket, object, status, .. })
            if method.as_str() == "PUT" && bucket == "tools-state" && history_key == format!("/tools-state/{object}") && status.as_u16() == 403);

        let reconciled = first.reconcile().await?;
        assert_ne!(reconciled, pending, "the archive failure followed publication of current state");
        assert_eq!(first.state().applied(), Some(&identity));
        let inline = store.revision(&environment, revision).await?.ok_or_else(|| io::Error::other("published revision is unavailable during archive repair"))?;
        assert_eq!(inline.basis()?, reconciled);
        first.release().await?;

        let second = store.open(&environment, &Holder { user: "bob".into(), ..holder }).await?;
        assert_eq!(second.state().basis()?, reconciled);
        second.release().await?;
        let archived = store.revision(&environment, revision).await?.ok_or_else(|| io::Error::other("the second claim did not archive the published revision"))?;
        let operation = archived.journal().require(&intent)?;
        assert_eq!((archived.applied(), operation.outcome(), operation.receipts()), (Some(&identity), Some(&OperationOutcome::Applied), [NativeReceipt::ReleaseGuard { digest: guard }].as_slice()));
        Ok::<_, Box<dyn core::error::Error>>(())
    };
    let (observed, peer) = tokio::join!(tokio::time::timeout(Duration::from_secs(15), exercise), peer);
    observed??;
    let active = peer??;
    assert_eq!((active.get("history"), active.get("archive")), (Some(&serde_json::to_value(identity.revision)?), Some(&Value::Null)));
    Ok(())
}
