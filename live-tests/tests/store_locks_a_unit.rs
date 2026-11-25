//! Slice S1 of `docs/research/phase-07-plan.md`, its live half, on the buckets trial 04 ran on. On R2, reached from Cloudflare's API token
//! alone, the store holds a lock: of two runs that take one unit's lock at once one holds it and the other is refused naming it, a third is
//! refused alike, a unit's credentials and state sit in the bucket sealed to the root key and open with it alone, a listing by prefix names
//! each object, and a released lock is taken again. On B2, which answers 501 to every conditional write, the store is refused by name and
//! nothing is written (`ARCHITECTURE.md` section 02.3, decision 548, gaps 04.1 03 to 05, 09, and 10). `zirbana plan <environment>` of a
//! store on R2 checks that store, planning one that holds a lock and refusing one the token does not reach by name (gap 04.1 09).
//!
//! Each case writes under a backend of its own, `trial-<12 hex digits>`, and removes every object under it on every path out, before it
//! asserts, reading and removing through a key of the bucket's own, so no assertion reads the bytes through the code it checks. A person runs
//! it:
//! 1. Makes a private bucket on each vendor, R2's through `POST /accounts/<account>/r2/buckets` of Cloudflare's API, B2's through a
//!    header-signed `CreateBucket`, since both refuse a presigned one (trial 04)
//! 2. Sets `CLOUDFLARE_API_TOKEN`, a token that reads and writes R2's objects, `R2_BUCKET`, and an S3 key of that bucket, `R2_ACCESS_KEY_ID`,
//!    `R2_SECRET_ACCESS_KEY`, and `R2_ENDPOINT`; and `BACKBLAZE_ACCESS_KEY_ID`, `BACKBLAZE_SECRET_ACCESS_KEY`, `BACKBLAZE_S3_ENDPOINT` (the
//!    account's `s3ApiUrl`), and `BACKBLAZE_BUCKET`
//! 3. Sets `DOPPLER_TOKEN`, a token that makes and deletes projects, as `DOPPLER_TOKEN=$(doppler configure get token --plain)` does, since
//!    the plan's case makes its own project, `zirbana-trial-<12 hex digits>`, and deletes it on every path out
//! 4. Runs `cargo nextest run -P live -p zirbana-live-tests -E 'test(/^store_locks_a_unit::/)'`
//! 5. Removes each bucket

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

/// What fails a case before it asserts.
#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    /// An object the case wrote and could not remove, named so a person removes it.
    #[error("`{object}` answered {status} to its removal and is left in the bucket")]
    Left { object: String, status: StatusCode },
    /// A call of the case's own that Doppler refused, which leaves the project in its state at that call.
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

/// A bucket as its own S3 key reaches it, apart from the store: the bucket, its key, and a client.
struct Own {
    bucket: Bucket,
    key: Credentials,
    client: Client<HttpsConnector<HttpConnector>, String>,
}

/// The value of the variable `name`, which the person running the case set.
#[expect(clippy::disallowed_methods, reason = "A vendor's credential reaches a trial through the variables its secret stores hold, which no argument of a test carries")]
fn variable(name: &'static str) -> Result<String, Untried> { std::env::var(name).map_err(|source| Untried::Unset { name, source }) }

/// The bucket of `endpoint` named `bucket` in `region`, reached with its own key.
fn own(endpoint: &str, bucket: String, region: String, key: Credentials) -> Result<Own, Untried> {
    let bucket = Bucket::new(endpoint.parse().map_err(io::Error::other)?, UrlStyle::Path, bucket, region).map_err(io::Error::other)?;
    let client = Client::builder(TokioExecutor::new()).build(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build());
    Ok(Own { bucket, key, client })
}

/// Sends `action` presigned through the bucket's own key, and reads the whole answer.
async fn sent<'action, A>(own: &Own, action: A) -> Result<(StatusCode, Bytes), Untried>
where A: S3Action<'action> {
    let request = Request::builder().method(A::METHOD.to_str()).uri(action.sign(Duration::from_secs(60)).as_str()).body(String::new())?;
    let answer = own.client.request(request).await?;
    let status = answer.status();
    Ok((status, answer.into_body().collect().await?.to_bytes()))
}

/// Removes every object under `backend`, as the store lists them, through the bucket's own key.
async fn removed(store: &Store, own: &Own, backend: &Name) -> Result<(), Untried> {
    for object in listed(store, &format!("{backend}/")).await? {
        let (status, _) = sent(own, own.bucket.delete_object(Some(&own.key), &object)).await?;
        (status.is_success() || status == StatusCode::NOT_FOUND).ok_or_else(|| Untried::Left { object, status })?;
    }
    Ok(())
}

/// A backend of the case's own, under which it writes alone.
fn backend() -> Result<Name, Refusal> { Name::try_new(format!("trial-{}", hex::encode(UnwrapErr(SysRng).random::<[u8; 6]>()))) }

/// A run of `zirbana apply production` by `user`, as its lock names it.
fn run(user: &str) -> Holder {
    Holder { user: user.to_owned(), host: "zirbana-trial".to_owned(), engine: env!("CARGO_PKG_VERSION").to_owned(), command: "zirbana apply production".to_owned(), started: Timestamp::now() }
}

#[tokio::test]
async fn on_r2_two_runs_at_once_hold_one_lock_and_each_object_sits_sealed_to_the_root_key() -> Result<(), Untried> {
    /// The header every sealed object begins with (`age-encryption.org/v1`, `C2SP/C2SP@main:age.md`, "Header").
    const SEALED: &[u8] = b"age-encryption.org/v1\n";
    /// A unit's credentials as the case writes them, which no byte of the bucket may hold.
    const CREDENTIALS: &[u8] = br#"{"instances":{"postgres":{"secrets":{"password":"q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP"}}}}"#;
    /// A unit's state as the case writes it.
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
    // One call of Doppler's API under `path` with `body` as JSON, refused unless Doppler answers 200.
    let called = async |method: Method, path: &str, body: Value| {
        let request = Request::builder().method(method.clone()).uri(format!("{API}{path}")).header("authorization", format!("Bearer {doppler}")).header("content-type", "application/json");
        let answer = client.request(request.body(body.to_string())?).await?;
        let status = answer.status();
        let text = String::from_utf8_lossy(&answer.into_body().collect().await?.to_bytes()).into_owned();
        if status == StatusCode::OK { Ok::<(), Untried>(()) } else { Err(Untried::Doppler { method, path: path.to_owned(), status, body: text }) }
    };
    let (project, absent) = (format!("zirbana-trial-{}", hex::encode(UnwrapErr(SysRng).random::<[u8; 6]>())), format!("{bucket}-absent"));
    let engine = built("zirbana", &["--package", "zirbana-cli"], []).await?;
    // One definition per bucket, in Cargo's folder of this workspace, where its runner finds the declaring package `zirbana` (decision 518).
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
    // The exit code, stdout, and stderr of `zirbana plan production` in `folder`, written to the case's own output for its report.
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
