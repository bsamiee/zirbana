use core::assert_matches;
use core::panic::AssertUnwindSafe;
use std::env::VarError;
use std::io;
use std::panic::resume_unwind;
use std::process::Stdio;

use age::x25519::Identity;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, RequestChecksumCalculation};
use aws_sdk_s3::primitives::ByteStreamError;
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use futures::{FutureExt, StreamExt, stream};
use jiff::Timestamp;
use rand::RngExt;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use secrecy::{ExposeSecret, SecretString};
use tempfile::TempDir;
use tokio::process::Command;
use zirbana_document::{Name, Refusal, cloudflare};
use zirbana_plan::StateUnit;
use zirbana_state::{BucketCredentials, Holder, ObjectKind, Revision, StateError, Store, object};

// --- [ERRORS] --------------------------------------------------------------------------

#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    #[error("two calls did not produce exactly one acquired lock")]
    Race,
    #[error(transparent)]
    Store(#[from] StateError),
    #[error(transparent)]
    Bucket(#[from] Box<aws_sdk_s3::Error>),
    #[error(transparent)]
    Broken(#[from] ByteStreamError),
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Version(#[from] semver::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn variable(name: &'static str) -> Result<String, Untried> { std::env::var(name).map_err(|source| Untried::Unset { name, source }) }

fn own(endpoint: &str, region: &str, native: &BucketCredentials) -> Client {
    let credentials = Credentials::new(&native.id, native.secret.expose_secret(), native.session.as_ref().map(|token| token.expose_secret().to_owned()), None, "trial");
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
        .endpoint_url(endpoint)
        .region(Region::new(region.to_owned()))
        .credentials_provider(credentials)
        .force_path_style(true)
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .build();
    Client::from_conf(config)
}

fn backend() -> Result<Name, Refusal> { Name::try_new(format!("zirbana-trial-{}", hex::encode(UnwrapErr(SysRng).random::<[u8; 6]>()))) }

fn run(user: &str) -> Result<Holder, semver::Error> {
    Ok(Holder {
        user: user.to_owned(),
        host: "zirbana-trial".to_owned(),
        engine: env!("CARGO_PKG_VERSION").parse()?,
        command: "zirbana apply production".to_owned(),
        started: Timestamp::constant(1_795_772_400, 0),
    })
}

#[tokio::test]
async fn conditional_writes_on_r2_keep_one_holder_and_preserve_its_records_after_unlock() -> Result<(), Untried> {
    let backend = backend()?;
    let bucket = variable("R2_STATE_BUCKET")?;
    let endpoint = variable(cloudflare::ENDPOINT)?;
    let native = BucketCredentials {
        id: variable(cloudflare::ACCESS_KEY_ID)?,
        secret: SecretString::from(variable(cloudflare::SECRET_ACCESS_KEY)?),
        session: variable(cloudflare::SESSION_TOKEN).ok().map(SecretString::from),
    };
    let own = own(&endpoint, cloudflare::REGION, &native);
    let store = Store::compatible(backend.clone(), bucket.clone(), endpoint, cloudflare::REGION.to_owned(), &native);
    let unit = StateUnit::Environment(Name::try_new("production")?);
    let key = object(&backend, &unit);
    let (ann, bob, root) = (run("ann")?, run("bob")?, Identity::generate());
    let first = Revision::new(ann.started);
    let second = Revision::new(ann.started);
    let ran = AssertUnwindSafe(Box::pin(async {
        let (mut holder, named, rejected) = match tokio::join!(store.lock(unit.clone(), &ann), store.lock(unit.clone(), &bob)) {
            (Ok(lock), Err(refused)) => (lock, ann, refused),
            (Err(refused), Ok(lock)) => (lock, bob, refused),
            (Err(failure), Err(_)) => return Err(failure.into()),
            (Ok(_), Ok(_)) => return Err(Untried::Race),
        };
        assert_matches!(rejected, StateError::Held { holder: held, .. } if *held == named);
        holder.seal(ObjectKind::Credentials, &root, b"test credentials").await?;
        holder.seal(ObjectKind::History(first), &root, b"first").await?;
        holder.seal(ObjectKind::History(second), &root, b"second").await?;
        assert_eq!(store.open(&unit, ObjectKind::History(first), &root).await?, Some(b"first".to_vec()));
        assert_eq!(store.open(&unit, ObjectKind::History(second), &root).await?, Some(b"second".to_vec()));
        let listed = store.revisions(&unit).await?;
        assert_eq!(listed.len(), 2);
        assert!(listed.contains(&first) && listed.contains(&second));
        assert_matches!(holder.seal(ObjectKind::History(first), &root, b"changed").await, Err(StateError::Recorded { revision }) if revision == first);
        let raw = own.get_object().bucket(&bucket).key(&key).send().await.map_err(aws_sdk_s3::Error::from).map_err(Box::new)?.body.collect().await?.into_bytes();
        assert!(!raw.windows(b"test credentials".len()).any(|bytes| bytes == b"test credentials"));
        assert_matches!(store.open(&unit, ObjectKind::Credentials, &Identity::generate()).await, Err(StateError::Sealed { .. }));

        let definition = format!(r#"export default {{ schema: "{}", backend: "{backend}", state: {{ "cloudflare.r2": {{ bucket: "{bucket}" }} }} }};"#, env!("CARGO_PKG_VERSION"));
        let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
        fs_err::tokio::write(project.path().join("backend.ts"), definition).await?;
        let unlocking = async || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
            command.args(["unlock", "environment/production"]).current_dir(&project).env_remove("CLOUDFLARE_API_TOKEN").env_remove("ZIRBANA_LOG");
            command.stdin(Stdio::null()).output().await
        };
        let removed = unlocking().await?;
        assert!(removed.status.success(), "{}", String::from_utf8_lossy(&removed.stderr));
        assert!(String::from_utf8_lossy(&removed.stdout).contains(&format!("user: {}", named.user)));
        assert_eq!(unlocking().await?.stdout.as_slice(), b"lock environment/production: absent\n");

        let mut next = store.lock(unit.clone(), &named).await?;
        assert_matches!(holder.seal(ObjectKind::State, &root, b"stale").await, Err(StateError::Changed { .. }));
        assert_matches!(holder.release().await, Err(StateError::Changed { .. }));
        next.seal(ObjectKind::State, &root, b"next state").await?;
        next.release().await?;
        assert_eq!(store.open(&unit, ObjectKind::State, &root).await?, Some(b"next state".to_vec()));
        assert_eq!(store.open(&unit, ObjectKind::Credentials, &root).await?, Some(b"test credentials".to_vec()));
        assert_eq!(store.unlock(unit.clone()).await?, None);
        Ok::<_, Untried>(())
    }))
    .catch_unwind()
    .await;
    let cleaned = stream::iter([key, first.object(&backend, &unit), second.object(&backend, &unit)])
        .then(async |record| own.delete_object().bucket(&bucket).key(record).send().await.map_err(aws_sdk_s3::Error::from).map_err(Box::new))
        .collect::<Vec<_>>()
        .await;
    ran.unwrap_or_else(|panic| resume_unwind(panic))?;
    cleaned.into_iter().try_for_each(|removed| removed.map(drop))?;
    Ok(())
}

#[tokio::test]
async fn backblaze_s3_explicitly_refuses_the_conditional_put() -> Result<(), Untried> {
    let (endpoint, bucket) = (variable("BACKBLAZE_S3_ENDPOINT")?, variable("BACKBLAZE_BUCKET")?);
    let region = endpoint.split('.').nth(1).ok_or_else(|| io::Error::other("Backblaze endpoint names no region"))?;
    let native = BucketCredentials { id: variable("BACKBLAZE_ACCESS_KEY_ID")?, secret: SecretString::from(variable("BACKBLAZE_SECRET_ACCESS_KEY")?), session: None };
    let own = own(&endpoint, region, &native);
    let backend = backend()?;
    let key = object(&backend, &StateUnit::Account);
    let store = Store::compatible(backend, bucket.clone(), endpoint.clone(), region.to_owned(), &native);
    let refused = store.lock(StateUnit::Account, &run("ann")?).await;
    let remaining = store.list(&key).await?;
    if !remaining.is_empty() {
        own.delete_object().bucket(&bucket).key(&key).send().await.map_err(aws_sdk_s3::Error::from).map_err(Box::new)?;
    }
    assert_matches!(&refused, Err(StateError::Unconditional { bucket: refused }) if *refused == bucket);
    assert_eq!(remaining, Vec::<String>::new());
    Ok(())
}
