use core::assert_matches;
use std::env::VarError;
use std::io;
use std::path::Path;
use std::process::Stdio;

use age::x25519::Identity;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, RequestChecksumCalculation};
use aws_sdk_s3::primitives::ByteStreamError;
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use futures::{StreamExt as _, TryStreamExt as _, stream};
use http_body_util::BodyExt as _;
use hyper::body::Bytes;
use hyper::{Method, Request, StatusCode};
use hyper_rustls::HttpsConnectorBuilder;
use hyper_util::client::legacy;
use hyper_util::rt::TokioExecutor;
use jiff::Timestamp;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret as _, SecretString};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use zirbana_document::{Name, Refusal};
use zirbana_plan::StateUnit;
use zirbana_state::{Holder, ObjectKind, StateError, Store, object};
use zirbana_vendors::{VendorsError, cloudflare};

use crate::support::built;

// --- [MODELS] --------------------------------------------------------------------------

struct Own {
    bucket: String,
    client: Client,
}

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    #[error("of two runs at once both took the lock")]
    Doubled,
    #[error("`{method} {url}` answered {status}: {body}")]
    Answered { method: Method, url: String, status: StatusCode, body: String },
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Bucket(#[from] Box<aws_sdk_s3::Error>),
    #[error(transparent)]
    Broken(#[from] ByteStreamError),
    #[error(transparent)]
    Vendors(#[from] VendorsError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Version(#[from] semver::Error),
    #[error(transparent)]
    Request(#[from] legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Http(#[from] hyper::http::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn r2(backend: Name, token: &SecretString) -> Result<Store, Untried> {
    let verified = cloudflare::verify_token(token).await?;
    let (named, secret) = (zirbana_state::bucket(&backend), SecretString::from(hex::encode(hmac_sha256::Hash::hash(token.expose_secret().as_bytes()))));
    Ok(Store::new(backend, named, cloudflare::endpoint(&verified.account), cloudflare::REGION.to_owned(), verified.id, &secret))
}

#[expect(clippy::disallowed_methods, reason = "A vendor's credential reaches a trial through the variables its secret stores hold, which no argument of a test carries")]
fn variable(name: &'static str) -> Result<String, Untried> { std::env::var(name).map_err(|source| Untried::Unset { name, source }) }

fn own(endpoint: &str, bucket: String, region: &str, id: &str, secret: &str) -> Own {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
        .endpoint_url(endpoint)
        .region(Region::new(region.to_owned()))
        .credentials_provider(Credentials::new(id, secret, None, None, "trial"))
        .force_path_style(true)
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .build();
    Own { bucket, client: Client::from_conf(config) }
}

fn state(backend: &Name) -> Result<Own, Untried> {
    Ok(own(&variable("R2_ENDPOINT")?, zirbana_state::bucket(backend), cloudflare::REGION, &variable("R2_ACCESS_KEY_ID")?, &variable("R2_SECRET_ACCESS_KEY")?))
}

async fn cloudflare(method: Method, path: &str, body: String) -> Result<(), Untried> {
    const API: &str = "https://api.cloudflare.com/client/v4";
    let token = variable("CLOUDFLARE_API_TOKEN")?;
    let client = legacy::Client::builder(TokioExecutor::new()).build::<_, String>(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build());
    let url = format!("{API}{path}");
    let request = Request::builder().method(method.clone()).uri(&url).header("authorization", format!("Bearer {token}")).header("content-type", "application/json");
    let answer = client.request(request.body(body)?).await?;
    let status = answer.status();
    let text = String::from_utf8_lossy(&answer.into_body().collect().await?.to_bytes()).into_owned();
    status.is_success().ok_or_else(|| Untried::Answered { method, url, status, body: text })
}

async fn made(own: &Own) -> Result<(), Untried> {
    let path = format!("/accounts/{}/r2/buckets", variable("CLOUDFLARE_ACCOUNT_ID")?);
    cloudflare(Method::POST, &path, json!({ "name": own.bucket }).to_string()).await
}

async fn unmade(own: &Own) -> Result<(), Untried> {
    let path = format!("/accounts/{}/r2/buckets/{}", variable("CLOUDFLARE_ACCOUNT_ID")?, own.bucket);
    cloudflare(Method::DELETE, &path, String::new()).await
}

async fn removed(store: &Store, own: &Own, backend: &Name) -> Result<(), Untried> {
    stream::iter(store.list(&format!("{backend}/")).await?)
        .then(async |object| {
            own.client.delete_object().bucket(&own.bucket).key(object).send().await.map_err(aws_sdk_s3::Error::from).map_err(Box::new)?;
            Ok::<(), Untried>(())
        })
        .try_collect::<()>()
        .await?;
    Ok(())
}

fn backend() -> Result<Name, Refusal> { Name::try_new(format!("zirbana-trial-{}", hex::encode(UnwrapErr(SysRng).random::<[u8; 6]>()))) }

fn run(user: &str) -> Result<Holder, semver::Error> {
    Ok(Holder { user: user.to_owned(), host: "zirbana-trial".to_owned(), engine: env!("CARGO_PKG_VERSION").parse()?, command: "zirbana apply production".to_owned(), started: Timestamp::now() })
}

#[tokio::test]
async fn on_r2_two_runs_at_once_hold_one_lock_and_each_object_sits_sealed_to_the_root_key() -> Result<(), Untried> {
    async fn at_rest(own: &Own, object: &str) -> Result<Bytes, Untried> {
        let answer = own.client.get_object().bucket(&own.bucket).key(object).send().await.map_err(aws_sdk_s3::Error::from).map_err(Box::new)?;
        Ok(answer.body.collect().await?.into_bytes())
    }
    const SEALED: &[u8] = b"age-encryption.org/v1\n";
    const CREDENTIALS: &[u8] = br#"{"instances":{"postgres":{"secrets":{"password":"q8Lr2VxT0bNw5KcZ7mYa3HdJ9sFe1GuP"}}}}"#;
    const STATE: &[u8] = br#"{"version":4,"terraform_version":"1.13.10","serial":1,"resources":[]}"#;
    let (backend, token) = (backend()?, SecretString::from(variable("CLOUDFLARE_API_TOKEN")?));
    let own = state(&backend)?;
    made(&own).await?;
    let (store, unit) = (r2(backend.clone(), &token).await?, StateUnit::Environment(Name::try_new("production")?));
    let (ann, bob, carl, root) = (run("ann")?, run("bob")?, run("carl")?, Identity::generate());
    let [credentials, state, lock] = [ObjectKind::Credentials, ObjectKind::State, ObjectKind::Lock].map(|kept| object(&backend, &unit, kept));
    let ran = Box::pin(async {
        store.check().await?;
        let raced = tokio::join!(store.lock(unit.clone(), &ann), store.lock(unit.clone(), &bob));
        let late = store.lock(unit.clone(), &carl).await;
        store.seal(&credentials, &root, CREDENTIALS).await?;
        store.seal(&state, &root, STATE).await?;
        let at_rest = at_rest(&own, &credentials).await?;
        let read = [store.open(&credentials, &root).await?, store.open(&state, &root).await?];
        let foreign = store.open(&credentials, &Identity::generate()).await;
        let unwritten = store.open(&object(&backend, &unit, ObjectKind::History(Timestamp::now())), &root).await?;
        let held = store.list(&format!("{backend}/{unit}/")).await?;
        let (winner, refused) = match raced {
            (Ok(holding), lost @ Err(_)) => Ok((holding, (&ann, lost))),
            (lost @ Err(_), Ok(holding)) => Ok((holding, (&bob, lost))),
            (Ok(one), Ok(other)) => {
                store.release(one).await?;
                store.release(other).await?;
                Err(Untried::Doubled)
            }
            (Err(one), Err(_)) => Err(one.into()),
        }?;
        let unheld = store.unlock(unit.clone()).await?.transpose()?;
        let next = store.lock(unit.clone(), &carl).await?;
        let outdated = store.release(winner).await;
        store.release(next).await?;
        let left = store.list(&format!("{backend}/")).await?;
        Ok::<_, Untried>((refused, late, at_rest, read, foreign, unwritten, held, unheld, outdated, left))
    })
    .await;
    let cleaned = removed(&store, &own, &backend).await;
    let unbucketed = unmade(&own).await;
    let (((winner, refused), late, at_rest, read, foreign, unwritten, held, unheld, outdated, left), (), ()) = (ran?, cleaned?, unbucketed?);

    let named = |answer: &StateError| matches!(answer, StateError::Held { backend: of, unit: locked, holder } if *of == backend && *locked == unit && **holder == *winner);
    assert_matches!(&refused, Err(answer) if named(answer), "of two runs at once one holds the lock and the other is refused naming it: {refused:?}");
    assert_matches!(&late, Err(answer) if named(answer), "a third run refused naming the same holder: {late:?}");
    assert!(at_rest.starts_with(SEALED) && !at_rest.windows(CREDENTIALS.len()).any(|window| window == CREDENTIALS), "the bucket holds the credentials sealed, never their text");
    assert_eq!(read, [Some(CREDENTIALS.to_vec()), Some(STATE.to_vec())], "each object opened by the root key it was sealed to");
    assert_matches!(&foreign, Err(StateError::Sealed { object, source: _ }) if *object == credentials, "an object another key sealed is refused, never read");
    assert_eq!(unwritten, None, "an object no run wrote reads as none");
    assert_eq!(held, [credentials.clone(), lock, state.clone()], "a listing by prefix names each object of the unit in key order");
    assert_eq!(unheld.as_ref(), Some(winner), "an unlock removes the lock it read and names its holder");
    assert_matches!(
        &outdated,
        Err(StateError::Changed { backend: of, unit: changed }) if *of == backend && *changed == unit,
        "a release under a lock another run took since is refused and leaves it: {outdated:?}"
    );
    assert_eq!(left, [credentials, state], "a release removes the lock, and the check removes its probe");
    Ok(())
}

#[tokio::test]
async fn unlock_removes_a_crashed_run_s_lock_on_r2_and_prints_its_holder_then_finds_none() -> Result<(), Untried> {
    let (backend, token) = (backend()?, variable("CLOUDFLARE_API_TOKEN")?);
    let own = state(&backend)?;
    let engine = built("zirbana", &["--package", "zirbana-cli"], []).await?;
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let definition = format!(
        concat!(
            r#"export default {{ schema: "{version}", backend: "{backend}", network: "tailscale.tailnet", forms: ["cloudflare.r2"], "#,
            r#"environments: [{{ id: "environment:production", machines: [{{ id: "machine:web", capacity: {{ ssh: {{ host: "203.0.113.7" }} }} }}] }}] }};"#,
        ),
        version = env!("CARGO_PKG_VERSION"),
        backend = backend,
    );
    fs_err::tokio::write(root.path().join("backend.ts"), definition).await?;
    let unlocking = async || {
        let mut unlock = Command::new(engine.as_std_path());
        unlock.args(["unlock", "environment/production"]).current_dir(&root).env("CLOUDFLARE_API_TOKEN", &token).env_remove("ZIRBANA_LOG");
        let output = unlock.stdin(Stdio::null()).output().await?;
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned());
        io::Result::Ok((output.status.code(), stdout, stderr))
    };
    let crashed = Holder {
        user: "ann".to_owned(),
        host: "zirbana-trial".to_owned(),
        engine: env!("CARGO_PKG_VERSION").parse()?,
        command: "zirbana apply production".to_owned(),
        started: Timestamp::constant(1_795_772_400, 0),
    };
    made(&own).await?;
    let store = r2(backend.clone(), &SecretString::from(token.clone())).await?;
    let unit = StateUnit::Environment(Name::try_new("production")?);
    let ran = async {
        let left = store.lock(unit.clone(), &crashed).await?;
        let cleared = unlocking().await?;
        let absent = unlocking().await?;
        store.release(store.lock(unit.clone(), &run("bob")?).await?).await?;
        Ok::<_, Untried>((left, cleared, absent))
    }
    .await;
    let emptied = removed(&store, &own, &backend).await;
    let unbucketed = unmade(&own).await;
    let ((_left, cleared, absent), (), ()) = (ran?, emptied?, unbucketed?);

    let report = format!(
        "lock environment/production: removed\n  user: ann\n  host: zirbana-trial\n  engine: {}\n  \
         command: zirbana apply production\n  started: 2026-11-27T09:40:00Z\n",
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(cleared, (Some(0), report, String::new()), "an unlock removes the lock a crashed run left and prints its holder");
    let none = "lock environment/production: absent\n".to_owned();
    assert_eq!(absent, (Some(0), none, String::new()), "a second unlock finds no lock, and the next run takes the unit's lock");
    Ok(())
}

#[tokio::test]
async fn on_b2_the_store_is_refused_by_name_and_nothing_is_written() -> Result<(), Untried> {
    let (endpoint, name) = (variable("BACKBLAZE_S3_ENDPOINT")?, variable("BACKBLAZE_BUCKET")?);
    let region = endpoint.split('.').nth(1).ok_or_else(|| io::Error::other(format!("`{endpoint}` names no region as `s3.<region>.backblazeb2.com`")))?.to_owned();
    let (id, secret) = (variable("BACKBLAZE_ACCESS_KEY_ID")?, variable("BACKBLAZE_SECRET_ACCESS_KEY")?);
    let (own, backend) = (own(&endpoint, name.clone(), &region, &id, &secret), backend()?);
    let store = Store::new(backend.clone(), name.clone(), endpoint, region, id, &SecretString::from(secret));
    let ran = async { Ok::<_, Untried>((store.check().await, store.lock(StateUnit::Account, &run("ann")?).await, store.list(&format!("{backend}/")).await?)) }.await;
    let cleaned = removed(&store, &own, &backend).await;
    let ((check, lock, left), ()) = (ran?, cleaned?);

    assert_matches!(&check, Err(StateError::Unconditional { bucket }) if *bucket == name, "refused at the first plan by name");
    assert_matches!(&lock, Err(StateError::Unconditional { bucket }) if *bucket == name, "no lock is taken on a bucket that holds none");
    assert_eq!(left, Vec::<String>::new(), "a refused write leaves nothing");
    Ok(())
}

#[tokio::test]
async fn a_named_plan_checks_its_store_on_r2_and_refuses_one_the_token_does_not_reach() -> Result<(), Untried> {
    const API: &str = "https://api.doppler.com/v3";
    const PINNED: &str = "sha256:80e38f9a1b39188b8bdb28879178edb322a4402b081a9aedda1924609decd6f6";
    let (doppler, token, backend) = (variable("DOPPLER_TOKEN")?, variable("CLOUDFLARE_API_TOKEN")?, backend()?);
    let own = state(&backend)?;
    let client = legacy::Client::builder(TokioExecutor::new()).build::<_, String>(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build());
    let called = async |method: Method, path: &str, body: Value| {
        let url = format!("{API}{path}");
        let request = Request::builder().method(method.clone()).uri(&url).header("authorization", format!("Bearer {doppler}")).header("content-type", "application/json");
        let answer = client.request(request.body(body.to_string())?).await?;
        let status = answer.status();
        let text = String::from_utf8_lossy(&answer.into_body().collect().await?.to_bytes()).into_owned();
        if status == StatusCode::OK { Ok::<(), Untried>(()) } else { Err(Untried::Answered { method, url, status, body: text }) }
    };
    let engine = built("zirbana", &["--package", "zirbana-cli"], []).await?;
    let root = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let definition = format!(
        concat!(
            r#"export default {{ schema: "{version}", backend: "{backend}", "#,
            r#"network: "tailscale.tailnet", forms: ["doppler.project", "cloudflare.r2"], "#,
            r#"environments: [{{ id: "environment:production", machines: [{{ id: "machine:web", capacity: {{ ssh: {{ host: "203.0.113.7" }} }} }}], "#,
            r#"containers: [{{ id: "container:search", image: "busybox@{pinned}" }}] }}] }};"#,
        ),
        version = env!("CARGO_PKG_VERSION"),
        backend = backend,
        pinned = PINNED,
    );
    fs_err::tokio::write(root.path().join("backend.ts"), definition).await?;
    let planned = async |folder: &Path| {
        let output = Command::new(engine.as_std_path()).args(["plan", "production"]).current_dir(folder).env("DOPPLER_TOKEN", &doppler).env_remove("ZIRBANA_LOG").stdin(Stdio::null()).output().await?;
        let (stdout, stderr) = (String::from_utf8_lossy(&output.stdout).into_owned(), String::from_utf8_lossy(&output.stderr).into_owned());
        tokio::io::stdout().write_all(format!("zirbana plan production ended with {}\n--- stdout\n{stdout}--- stderr\n{stderr}---\n", output.status).as_bytes()).await?;
        io::Result::Ok((output.status.code(), stdout, stderr))
    };
    called(Method::POST, "/projects", json!({ "name": backend.to_string() })).await?;
    let ran = async {
        called(Method::POST, &format!("/environments?project={backend}"), json!({ "name": "production", "slug": "production" })).await?;
        let key = Identity::generate().to_string();
        let secrets = json!({
            "ZIRBANA_ROOT_KEY": key.expose_secret(),
            "TAILSCALE_API_KEY": "tskey-api-trial",
            "CLOUDFLARE_API_TOKEN": token,
            "ZIRBANA_MACHINE_WEB_KEY": "-----BEGIN OPENSSH PRIVATE KEY-----",
        });
        called(Method::POST, "/configs/config/secrets", json!({ "project": backend.to_string(), "config": "production", "secrets": secrets })).await?;
        let refused = planned(root.path()).await?;
        made(&own).await?;
        let holding = planned(root.path()).await;
        let unbucketed = unmade(&own).await;
        Ok::<_, Untried>((refused, holding?, unbucketed?))
    }
    .await;
    let deleted = called(Method::DELETE, "/projects/project", json!({ "project": backend.to_string() })).await;
    let ((refused, holding, ()), ()) = (ran?, deleted?);

    let (status, stdout, stderr) = refused;
    assert_eq!((status, stdout), (Some(65), String::new()), "a store whose bucket the token does not reach is refused as data: {stderr}");
    assert!(stderr.starts_with(&format!("error: `{backend}-state` answered 404 Not Found to `PUT {backend}/check`")), "a store whose bucket the token does not reach is refused by name: {stderr}");
    assert_eq!(
        holding,
        (Some(0), format!("image docker.io/library/busybox@{PINNED}: at {PINNED}\ncontainer search: on web\n"), String::new()),
        "a store that holds a lock is planned past, its image read at the pin"
    );
    Ok(())
}
