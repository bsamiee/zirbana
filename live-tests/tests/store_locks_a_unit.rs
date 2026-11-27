use core::assert_matches;
use core::time::Duration;
use std::env::VarError;
use std::io;
use std::path::Path;
use std::process::Stdio;

use age::x25519::Identity;
use http_body_util::BodyExt as _;
use hyper::body::Bytes;
use hyper::{Method, Request, StatusCode};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use jiff::Timestamp;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use zirbana_store::{Holder, Kept, Store, StoreError, Unit, checked, listed, locked, object, opened, r2, reached, released, sealed};
use zirbana_types::{Name, Refusal};

use crate::support::built;

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    #[error("`{object}` answered {status} to its removal and is left in the bucket")]
    Left { object: String, status: StatusCode },
    #[error("Doppler answered {status} to `{method} {path}`: {body}")]
    Doppler { method: Method, path: String, status: StatusCode, body: String },
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Request(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Http(#[from] hyper::http::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

struct Own {
    bucket: Bucket,
    key: Credentials,
    client: Client<HttpsConnector<HttpConnector>, String>,
}

#[expect(clippy::disallowed_methods, reason = "A vendor's credential reaches a trial through the variables its secret stores hold, which no argument of a test carries")]
fn variable(name: &'static str) -> Result<String, Untried> { std::env::var(name).map_err(|source| Untried::Unset { name, source }) }

fn own(endpoint: &str, bucket: String, region: String, key: Credentials) -> Result<Own, Untried> {
    let bucket = Bucket::new(endpoint.parse().map_err(io::Error::other)?, UrlStyle::Path, bucket, region).map_err(io::Error::other)?;
    let client = Client::builder(TokioExecutor::new()).build(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build());
    Ok(Own { bucket, key, client })
}

async fn sent<'action, A>(own: &Own, action: A) -> Result<(StatusCode, Bytes), Untried>
where A: S3Action<'action> {
    let request = Request::builder().method(A::METHOD.to_str()).uri(action.sign(Duration::from_secs(60)).as_str()).body(String::new())?;
    let answer = own.client.request(request).await?;
    let status = answer.status();
    Ok((status, answer.into_body().collect().await?.to_bytes()))
}

async fn removed(store: &Store, own: &Own, backend: &Name) -> Result<(), Untried> {
    for object in listed(store, &format!("{backend}/")).await? {
        let (status, _) = sent(own, own.bucket.delete_object(Some(&own.key), &object)).await?;
        (status.is_success() || status == StatusCode::NOT_FOUND).ok_or_else(|| Untried::Left { object, status })?;
    }
    Ok(())
}

fn backend() -> Result<Name, Refusal> { Name::try_new(format!("trial-{}", hex::encode(UnwrapErr(SysRng).random::<[u8; 6]>()))) }

fn run(user: &str) -> Holder {
    Holder { user: user.to_owned(), host: "zirbana-trial".to_owned(), engine: env!("CARGO_PKG_VERSION").to_owned(), command: "zirbana apply production".to_owned(), started: Timestamp::now() }
}

#[tokio::test]
async fn on_r2_two_runs_at_once_hold_one_lock_and_each_object_sits_sealed_to_the_root_key() -> Result<(), Untried> {
    const SEALED: &[u8] = b"age-encryption.org/v1\n";
    const CREDENTIALS: &[u8] = br#"{"instances":{"postgres":{"secrets":{"password":"q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP"}}}}"#;
    const STATE: &[u8] = br#"{"version":4,"terraform_version":"1.13.10","serial":1,"resources":[]}"#;
    let (name, token) = (variable("R2_BUCKET")?, SecretString::from(variable("CLOUDFLARE_API_TOKEN")?));
    let own = own(&variable("R2_ENDPOINT")?, name.clone(), "auto".to_owned(), Credentials::new(variable("R2_ACCESS_KEY_ID")?, variable("R2_SECRET_ACCESS_KEY")?))?;
    let (store, backend, unit) = (r2(&name, &token).await?, backend()?, Unit::Environment(Name::try_new("production")?));
    let (ann, bob, carl, root) = (run("ann"), run("bob"), run("carl"), Identity::generate());
    let [credentials, state, lock] = [Kept::Credentials, Kept::State, Kept::Lock].map(|kept| object(&backend, &unit, kept));
    let ran = async {
        checked(&store, &backend).await?;
        let raced = tokio::join!(locked(&store, &backend, &unit, &ann), locked(&store, &backend, &unit, &bob));
        let late = locked(&store, &backend, &unit, &carl).await;
        sealed(&store, &credentials, &root, CREDENTIALS).await?;
        sealed(&store, &state, &root, STATE).await?;
        let (_, at_rest) = sent(&own, own.bucket.get_object(Some(&own.key), &credentials)).await?;
        let read = [opened(&store, &credentials, &root).await?, opened(&store, &state, &root).await?];
        let foreign = opened(&store, &credentials, &Identity::generate()).await;
        let unwritten = opened(&store, &object(&backend, &unit, Kept::History(Timestamp::now())), &root).await?;
        let held = listed(&store, &format!("{backend}/{unit}/")).await?;
        released(&store, &backend, &unit).await?;
        let again = locked(&store, &backend, &unit, &carl).await;
        released(&store, &backend, &unit).await?;
        let left = listed(&store, &format!("{backend}/")).await?;
        Ok::<_, Untried>((raced, late, at_rest, read, foreign, unwritten, held, again, left))
    }
    .await;
    let cleaned = removed(&store, &own, &backend).await;
    let ((raced, late, at_rest, read, foreign, unwritten, held, again, left), ()) = (ran?, cleaned?);

    let split = match &raced {
        (Ok(()), Err(refused)) => Some((&ann, refused)),
        (Err(refused), Ok(())) => Some((&bob, refused)),
        (Ok(()), Ok(())) | (Err(_), Err(_)) => None,
    };
    let named = |winner: &Holder, refused: &StoreError| matches!(refused, StoreError::Held { backend: of, unit: locked, holder } if *of == backend && *locked == unit && **holder == *winner);
    assert_matches!(split, Some((winner, refused)) if named(winner, refused), "of two runs at once one holds the lock and the other is refused naming it: {raced:?}");
    assert_matches!((split, &late), (Some((winner, _)), Err(refused)) if named(winner, refused), "a third run refused naming the same holder: {late:?}");
    assert!(at_rest.starts_with(SEALED) && !at_rest.windows(CREDENTIALS.len()).any(|window| window == CREDENTIALS), "the bucket holds the credentials sealed, never their text");
    assert_eq!(read, [Some(CREDENTIALS.to_vec()), Some(STATE.to_vec())], "each object opened by the root key it was sealed to");
    assert_matches!(&foreign, Err(StoreError::Sealed { object, source: _ }) if *object == credentials, "an object another key sealed is refused, never read");
    assert_eq!(unwritten, None, "an object no run wrote reads as none");
    assert_eq!(held, [credentials.clone(), lock, state.clone()], "a listing by prefix names each object of the unit in key order");
    assert_matches!(again, Ok(()), "a released lock is taken by the next run");
    assert_eq!(left, [credentials, state], "a release removes the lock, and the check removes its probe");
    Ok(())
}

#[tokio::test]
async fn on_b2_the_store_is_refused_by_name_and_nothing_is_written() -> Result<(), Untried> {
    let (endpoint, name) = (variable("BACKBLAZE_S3_ENDPOINT")?, variable("BACKBLAZE_BUCKET")?);
    let region = endpoint.split('.').nth(1).ok_or_else(|| io::Error::other(format!("`{endpoint}` names no region as `s3.<region>.backblazeb2.com`")))?.to_owned();
    let key = Credentials::new(variable("BACKBLAZE_ACCESS_KEY_ID")?, variable("BACKBLAZE_SECRET_ACCESS_KEY")?);
    let own = own(&endpoint, name.clone(), region, key.clone())?;
    let (store, backend, unit) = (reached(own.bucket.clone(), key)?, backend()?, Unit::Account);
    let ran = async { Ok::<_, Untried>((checked(&store, &backend).await, locked(&store, &backend, &unit, &run("ann")).await, listed(&store, &format!("{backend}/")).await?)) }.await;
    let cleaned = removed(&store, &own, &backend).await;
    let ((check, lock, left), ()) = (ran?, cleaned?);

    assert_matches!(&check, Err(StoreError::Unlocking { bucket, status: StatusCode::NOT_IMPLEMENTED }) if *bucket == name, "decision 548: refused at the first plan by name");
    assert_matches!(&lock, Err(StoreError::Unlocking { bucket, status: StatusCode::NOT_IMPLEMENTED }) if *bucket == name, "no lock is taken on a bucket that holds none");
    assert_eq!(left, Vec::<String>::new(), "a refused write leaves nothing");
    Ok(())
}

#[tokio::test]
async fn a_named_plan_checks_its_store_on_r2_and_refuses_one_the_token_does_not_reach() -> Result<(), Untried> {
    const API: &str = "https://api.doppler.com/v3";
    let (doppler, token, bucket) = (variable("DOPPLER_TOKEN")?, variable("CLOUDFLARE_API_TOKEN")?, variable("R2_BUCKET")?);
    let client = Client::builder(TokioExecutor::new()).build::<_, String>(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build());
    let called = async |method: Method, path: &str, body: Value| {
        let request = Request::builder().method(method.clone()).uri(format!("{API}{path}")).header("authorization", format!("Bearer {doppler}")).header("content-type", "application/json");
        let answer = client.request(request.body(body.to_string())?).await?;
        let status = answer.status();
        let text = String::from_utf8_lossy(&answer.into_body().collect().await?.to_bytes()).into_owned();
        if status == StatusCode::OK { Ok::<(), Untried>(()) } else { Err(Untried::Doppler { method, path: path.to_owned(), status, body: text }) }
    };
    let (project, absent) = (format!("zirbana-trial-{}", hex::encode(UnwrapErr(SysRng).random::<[u8; 6]>())), format!("{bucket}-absent"));
    let engine = built("zirbana", &["--package", "zirbana-cli"], []).await?;
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let written = async |folder: &str, store: &str| {
        let definition = format!(
            concat!(
                r#"export default {{ schema: "{version}", backend: "tools", "#,
                r#"account: {{ secrets: {{ "doppler.project": {{ name: "{project}" }} }}, store: {{ "cloudflare.r2": {{ bucket: "{store}" }} }} }}, "#,
                r#"environments: [{{ id: "environment:production", machines: [{{ id: "machine:web", capacity: {{ ssh: {{ host: "203.0.113.7" }} }} }}], "#,
                r#"containers: [{{ id: "container:search", image: "busybox@sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6" }}] }}] }};"#,
            ),
            version = env!("CARGO_PKG_VERSION"),
            project = project,
            store = store,
        );
        let folder = root.path().join(folder);
        fs_err::tokio::create_dir_all(&folder).await?;
        fs_err::tokio::write(folder.join("backend.ts"), definition).await?;
        io::Result::Ok(folder)
    };
    let (held, unreached) = (written("held", &bucket).await?, written("unreached", &absent).await?);
    let planned = async |folder: &Path| {
        let output = Command::new(engine.as_std_path()).args(["plan", "production"]).current_dir(folder).env("DOPPLER_TOKEN", &doppler).env_remove("ZIRBANA_LOG").stdin(Stdio::null()).output().await?;
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned());
        tokio::io::stdout().write_all(format!("zirbana plan production ended with {}\n--- stdout\n{stdout}--- stderr\n{stderr}---\n", output.status).as_bytes()).await?;
        io::Result::Ok((output.status.code(), stdout, stderr))
    };
    called(Method::POST, "/projects", json!({ "name": project })).await?;
    let ran = async {
        called(Method::POST, &format!("/environments?project={project}"), json!({ "name": "production", "slug": "production" })).await?;
        let key = Identity::generate().to_string();
        let secrets = json!({ "ZIRBANA_ROOT_KEY": key.expose_secret(), "CLOUDFLARE_API_TOKEN": token, "ZIRBANA_MACHINE_WEB_KEY": "-----BEGIN OPENSSH PRIVATE KEY-----" });
        called(Method::POST, "/configs/config/secrets", json!({ "project": project, "config": "production", "secrets": secrets })).await?;
        Ok::<_, Untried>((planned(&held).await?, planned(&unreached).await?))
    }
    .await;
    let deleted = called(Method::DELETE, "/projects/project", json!({ "project": project })).await;
    let ((holding, refused), ()) = (ran?, deleted?);

    assert_eq!(holding, (Some(0), "container search: on web\n".to_owned(), String::new()), "a store that holds a lock is planned past");
    let (status, stdout, stderr) = refused;
    let named = format!("error: `{absent}` answered 404 Not Found to `PUT tools/check`");
    assert_eq!((status, stdout, stderr.starts_with(&named)), (Some(65), String::new(), true), "a store the token does not reach is refused by name: {stderr}");
    Ok(())
}
