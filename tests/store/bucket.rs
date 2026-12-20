use core::assert_matches;
use core::net::Ipv4Addr;
use core::time::Duration;
use std::io;

use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
use aws_sdk_s3::{Client, Config};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use semver::Version;
use serde_json::{Value, json};
use tiny_http::{Header, Method, Response, Server};
use zirbana_document::definition::Document;
use zirbana_document::error::{By, DocumentError, Field, Refusal, Subject};
use zirbana_document::names::Name;
use zirbana_state::address::StateUnit;
use zirbana_state::bucket::{Holder, ObjectKind, Revision, StateKey, Store, object};
use zirbana_state::error::StateError;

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
        (&tools, StateUnit::Account, "tools/account/state"),
        (&tools, StateUnit::Machine(Name::try_new("web-1")?), "tools/machine/web-1/state"),
        (&shop, StateUnit::Environment(Name::try_new("production")?), "shop-api/environment/production/state"),
        (&tools, StateUnit::App(Name::try_new("api")?), "tools/app/api/state"),
    ];
    let named = rows.each_ref().map(|(backend, unit, _)| object(backend, unit));
    assert_eq!(named, rows.map(|(_, _, want)| want.to_owned()));
    let now = ann()?.started;
    let first = Revision::new(now);
    let second = Revision::new(now);
    assert_eq!(first.object(&tools, &StateUnit::Account), format!("tools/account/history/{}.age", first.id));
    assert_ne!(first.object(&tools, &StateUnit::Account), second.object(&tools, &StateUnit::Account), "the timestamp can repeat without reusing an immutable object");
    Ok(())
}

#[test]
fn a_backup_cannot_target_the_backends_state_bucket() {
    let document = format!(
        r#"{{"schema":"{}","backend":"tools","state":{{"aws.s3":{{"bucket":"tools-state"}}}},
            "environments":[{{"id":"environment:production","backup":{{"aws.s3":{{"bucket":"tools-state","region":"us-west-2"}}}}}}]}}"#,
        env!("CARGO_PKG_VERSION"),
    );
    assert_matches!(Document::validated(document.as_bytes()), Err(DocumentError::Rules { refusals, .. }) if refusals.iter().any(|refusal| matches!(
        refusal, Refusal::Unhonored { subject, field: Field::Backup, by: By::Backup, .. }
            if matches!(subject.as_ref(), Subject::Thing { name, .. } if name.as_ref() == "production")
    )));
}

#[test]
fn a_claim_preserves_its_holder_wire_fields() -> Result<(), Failure> {
    const LOCK: &str = include_str!("../fixtures/store/lock.json");
    assert_eq!(serde_json::to_value(ann()?)?, serde_json::from_str::<Value>(LOCK)?, "user, host, engine version, command, and start, and no expiry");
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
    Ok((server, Store::from_client(backend, "tools-state".into(), client)))
}

#[tokio::test]
async fn a_bucket_claim_names_the_existing_holder_returned_by_s3() -> Result<(), Failure> {
    let backend = Name::try_new("tools")?;
    let unit = "environment/production".parse::<StateUnit>()?;
    let (server, store) = bucket(backend.clone())?;
    let holder = ann()?;
    let contender = Holder { user: "bob".into(), ..holder.clone() };
    let later = include_str!("../fixtures/store/lock.json").trim_end().replace('}', r#","pid":4242}"#);
    let held: Value = serde_json::from_str(&later)?;
    let body = json!({"version":"ac6c3f25-36c4-4552-9891-fb5e370291f8", "claim":held, "state":null, "credentials":null, "history":null, "archive":null});
    let peer = tokio::task::spawn_blocking(move || {
        let request = server.recv_timeout(Duration::from_secs(15))?.ok_or_else(|| io::Error::other("S3 peer received no request for the active record"))?;
        assert_eq!(
            (request.method(), request.url().split('?').next()),
            (&Method::Get, Some("/tools-state/tools/environment/production/state")),
            "a claim first reads the selected environment's full object key"
        );
        let tag = "ETag: \"d3b07384d113edec49eaa6238ad5ff00\"".parse::<Header>().map_err(|()| io::Error::other("invalid S3 ETag fixture"))?;
        request.respond(Response::from_string(body.to_string()).with_header(tag))
    });
    let claim = tokio::time::timeout(Duration::from_secs(15), store.lock(unit.clone(), &contender));
    let (refused, served) = tokio::join!(claim, peer);
    served.map_err(io::Error::from)??;
    let refused = refused.map_err(io::Error::other)?;
    assert_matches!(&refused, Err(StateError::Held { backend: actual, unit: scope, holder: claimed }) if *actual == backend && *scope == unit && **claimed == holder,
        "the operation returns the existing holder and the requested scope");
    Ok(())
}

#[tokio::test]
async fn releasing_the_claim_cannot_publish_a_refused_state_change() -> Result<(), Box<dyn core::error::Error>> {
    let (server, store) = bucket(Name::try_new("tools")?)?;
    let peer = tokio::task::spawn_blocking(move || -> io::Result<Value> {
        let mut stored = json!({ "version": uuid::Uuid::new_v4(), "claim": null, "state": null, "credentials": null, "history": null, "archive": null });
        let mut refused = false;
        loop {
            let mut request = server.recv_timeout(Duration::from_secs(10))?.ok_or_else(|| io::Error::other("state claim was never released"))?;
            let body = match request.method() {
                Method::Get => stored.to_string(),
                Method::Put => {
                    let incoming: Value = serde_json::from_reader(request.as_reader())?;
                    if !refused && !incoming["state"].is_null() {
                        refused = true;
                        request.respond(Response::from_string("<Error><Code>AccessDenied</Code></Error>").with_status_code(403))?;
                        continue;
                    }
                    stored = incoming;
                    String::new()
                }
                method => panic!("unexpected S3 operation {method}"),
            };
            let tag = format!("ETag: {}", stored["version"]).parse::<Header>().map_err(|()| io::Error::other("invalid ETag"))?;
            request.respond(Response::from_string(body).with_header(tag))?;
            if refused && stored["claim"].is_null() {
                return Ok(stored);
            }
        }
    });
    let mut claim = store.lock(StateUnit::Account, &ann()?).await?;
    let root = StateKey::Hybrid(Box::new(age::pq::Identity::generate()));
    let refused = claim.seal(ObjectKind::State, &root, b"declined").await;
    assert_matches!(refused, Err(StateError::Answered { status, .. }) if status.as_u16() == 403);
    claim.release().await?;
    let stored = peer.await??;
    assert!(stored["state"].is_null(), "release retried the rejected write");
    Ok(())
}

#[tokio::test]
async fn a_refused_import_releases_only_the_legacy_claim_it_acquired() -> Result<(), Box<dyn core::error::Error>> {
    let (server, store) = bucket(Name::try_new("tools")?)?;
    let identity = age::pq::Identity::generate();
    let sealed = age::encrypt(&identity.to_public(), b"account")?;
    let root = StateKey::Hybrid(Box::new(identity));
    let peer = tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut claim = Vec::new();
        let mut refused = false;
        let tag: Header = "ETag: \"original\"".parse().map_err(|()| io::Error::other("invalid ETag"))?;
        loop {
            let mut request = server.recv_timeout(Duration::from_secs(5))?.ok_or_else(|| io::Error::other("legacy lock was never released"))?;
            let path = request.url().split('?').next().unwrap_or_default();
            match (request.method(), path) {
                (Method::Get, "/tools-state/tools/account/state" | "/tools-state/tools/account/credentials.age") =>
                    request.respond(Response::from_string("<Error><Code>NoSuchKey</Code></Error>").with_status_code(404))?,
                (Method::Get, "/tools-state/tools/account/state.age") => request.respond(Response::from_data(sealed.clone()).with_header(tag.clone()))?,
                (Method::Get, "/tools-state/" | "/tools-state") => request.respond(Response::from_string("<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>"))?,
                (Method::Put, "/tools-state/tools/account/lock") => {
                    request.as_reader().read_to_end(&mut claim)?;
                    request.respond(Response::empty(200).with_header(tag.clone()))?;
                }
                (Method::Get, "/tools-state/tools/account/lock") => request.respond(Response::from_data(claim.clone()).with_header(tag.clone()))?,
                (Method::Put, "/tools-state/tools/account/state") => {
                    refused = true;
                    request.respond(Response::from_string("<Error><Code>AccessDenied</Code></Error>").with_status_code(403))?;
                }
                (Method::Delete, "/tools-state/tools/account/lock") => {
                    assert!(refused && request.headers().iter().any(|header| header.field.equiv("If-Match") && header.value == tag.value));
                    return request.respond(Response::empty(204));
                }
                step => panic!("unexpected import request {step:?}"),
            }
        }
    });
    let result = store.import_legacy(&StateUnit::Account, &root, &ann()?).await;
    assert_matches!(result, Err(StateError::Answered { status, .. }) if status.as_u16() == 403);
    peer.await??;
    Ok(())
}
