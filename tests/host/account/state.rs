use core::assert_matches;
use core::panic::AssertUnwindSafe;
use core::time::Duration;
use std::io;
use std::panic::resume_unwind;
use std::process::Stdio;

use age::pq::Identity;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::timeout::TimeoutConfig;
use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region, RequestChecksumCalculation};
use aws_smithy_http_client::tls::Provider;
use aws_smithy_http_client::tls::rustls_provider::CryptoMode;
use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use futures::{FutureExt, StreamExt, stream};
use jiff::Timestamp;
use reqwest::Url;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana_document::names::Name;
use zirbana_document::provider::cloudflare;
use zirbana_state::bucket::{ObjectKind, StateKey, Store};
use zirbana_state::error::StateFailure;
use zirbana_state::unit::{Holder, Revision, Scope};

use super::variable;

// --- [FIXTURES] -------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);

fn client(endpoint: &str, region: &str, credentials: Credentials) -> Client {
    let config = aws_sdk_s3::Config::builder()
        .behavior_version(BehaviorVersion::latest())
        .http_client(aws_smithy_http_client::Builder::new().tls_provider(Provider::Rustls(CryptoMode::AwsLc)).build_https())
        .endpoint_url(endpoint)
        .region(Region::new(region.to_owned()))
        .credentials_provider(credentials)
        .force_path_style(true)
        .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
        .timeout_config(TimeoutConfig::builder().operation_timeout(DEADLINE).build())
        .build();
    Client::from_conf(config)
}

fn holder(user: &str) -> Result<Holder, semver::Error> {
    Ok(Holder {
        user: user.to_owned(),
        host: "zirbana-trial".to_owned(),
        engine: env!("CARGO_PKG_VERSION").parse()?,
        command: "zirbana apply production".to_owned(),
        started: Timestamp::constant(1_795_772_400, 0),
    })
}

// --- [STATE] ----------------------------------------------------------------------------

#[tokio::test]
async fn r2_claim_transfer_rejects_the_old_writer_and_keeps_committed_records() -> Result<(), Box<dyn core::error::Error>> {
    const CREDENTIALS: &[u8] = b"fixture database credentials";
    let (original, replacement) = (b"predecessor's state".as_slice(), b"successor's state".as_slice());
    let backend = Name::try_new(format!("zirbana-trial-{}", Uuid::new_v4().simple()))?;
    let bucket = variable("R2_STATE_BUCKET")?;
    let endpoint = variable(cloudflare::ENDPOINT)?;
    let native = client(
        &endpoint,
        cloudflare::REGION,
        Credentials::new(variable(cloudflare::ACCESS_KEY_ID)?, variable(cloudflare::SECRET_ACCESS_KEY)?, std::env::var(cloudflare::SESSION_TOKEN).ok(), None, "trial"),
    );
    let store = Store::from_client(backend.clone(), bucket.clone(), &native);
    let unit = "environment/production".parse::<Scope>()?;
    let (ann, bob, key) = (holder("ann")?, holder("bob")?, Identity::generate());
    let root = key.to_string().expose_secret().parse::<StateKey>()?;
    let [first, second, third] = [2, 3, 1].map(|id| Revision { at: ann.started, id: Uuid::from_u128(id) });
    let records = [(first, b"first revision".as_slice()), (second, b"second revision".as_slice()), (third, b"third revision".as_slice())];
    let state_key = format!("{backend}/environment/production/state");
    let history_key = |revision: Revision| format!("{backend}/environment/production/history/{}.age", revision.id);

    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let definition = json!({"schema": env!("CARGO_PKG_VERSION"), "backend": backend, "state": {"cloudflare.r2": {"bucket": bucket}}});
    fs_err::tokio::write(project.path().join("backend.ts"), format!("export default {definition};\n")).await?;
    let unlocking = async || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command.args(["unlock", "environment/production"]).current_dir(project.path()).env_remove(cloudflare::TOKEN).env_remove("ZIRBANA_LOG").stdin(Stdio::null()).kill_on_drop(true);
        timeout(DEADLINE, command.output()).await?
    };

    let attempted = AssertUnwindSafe(async {
        let claims = tokio::join!(store.lock(unit.clone(), &ann), store.lock(unit.clone(), &bob));
        let (mut previous, winner, refused) = match claims {
            (Ok(held), Err(other)) => (held, &ann, other),
            (Err(other), Ok(held)) => (held, &bob, other),
            other => return Err(io::Error::other(format!("expected one claim on {unit} of {backend}: {other:?}")).into()),
        };
        assert_matches!(refused, StateFailure::Held { backend: named, unit: held_unit, holder } if named == backend && held_unit == unit && *holder == *winner);

        previous.seal(ObjectKind::State, &root, original).await?;
        previous.seal(ObjectKind::Credentials, &root, CREDENTIALS).await?;
        for (revision, bytes) in records {
            previous.seal(ObjectKind::History(revision), &root, bytes).await?;
        }
        assert_matches!(previous.seal(ObjectKind::History(first), &root, b"replacement").await, Err(StateFailure::Recorded { revision }) if revision == first);
        assert_matches!(store.open(&unit, ObjectKind::Credentials, &StateKey::from(Identity::generate())).await,
            Err(StateFailure::Sealed { object, source: age::DecryptError::NoMatchingKeys }) if object == format!("{state_key} (credentials)"));

        let removed = unlocking().await?;
        let expected = format!("lock {unit}: removed\n  user: {}\n  host: {}\n  engine: {}\n  command: {}\n  started: {}\n", winner.user, winner.host, winner.engine, winner.command, winner.started);
        assert_eq!((removed.status.code(), removed.stdout.as_slice(), removed.stderr.as_slice()), (Some(0), expected.as_bytes(), &[][..]));

        let absent = unlocking().await?;
        let expected = format!("lock {unit}: absent\n");
        assert_eq!((absent.status.code(), absent.stdout.as_slice(), absent.stderr.as_slice()), (Some(0), expected.as_bytes(), &[][..]));

        let mut next = store.lock(unit.clone(), winner).await?;
        assert_eq!(store.open(&unit, ObjectKind::State, &root).await?.as_deref(), Some(original), "{unit} state after the CLI cleared its claim");
        let before = native.head_object().bucket(&bucket).key(&state_key).send().await?;
        assert_matches!(previous.seal(ObjectKind::State, &root, b"stale writer").await,
            Err(StateFailure::Changed { backend: named, unit: held_unit }) if named == backend && held_unit == unit);
        assert_matches!(previous.release().await, Err(StateFailure::Changed { backend: named, unit: held_unit }) if named == backend && held_unit == unit);
        let after = native.head_object().bucket(&bucket).key(&state_key).send().await?;
        assert_matches!((before.e_tag(), after.e_tag()), (Some(expected), Some(found)) if found == expected, "stale claim changed {state_key}");
        assert_matches!(store.lock(unit.clone(), &bob).await,
            Err(StateFailure::Held { backend: named, unit: held_unit, holder }) if named == backend && held_unit == unit && *holder == *winner);

        next.seal(ObjectKind::State, &root, replacement).await?;
        next.release().await?;
        assert_eq!(store.open(&unit, ObjectKind::State, &root).await?.as_deref(), Some(replacement), "{unit} state after release");
        assert_eq!(store.open(&unit, ObjectKind::Credentials, &root).await?.as_deref(), Some(CREDENTIALS), "{unit} credentials after release");
        assert_eq!(store.revisions(&unit).await?, [third, second, first], "{unit} revision order");

        let head = native.get_object().bucket(&bucket).key(&state_key).send().await?;
        let body = timeout(DEADLINE, head.body.collect()).await??.into_bytes();
        let envelope = serde_json::from_slice::<Value>(&body)?;
        assert_eq!(envelope.get("claim"), Some(&Value::Null), "{state_key} after release");
        for (field, expected) in [("state", replacement), ("credentials", CREDENTIALS)] {
            let encoded = envelope.get(field).and_then(Value::as_str).ok_or_else(|| io::Error::other(format!("{state_key} has no sealed {field}")))?;
            assert_eq!(age::decrypt(&key, &BASE64_STANDARD.decode(encoded)?)?, expected, "{state_key} {field}");
        }
        for ((revision, bytes), previous) in records.into_iter().zip([None, Some(first), Some(second)]) {
            let history = native.get_object().bucket(&bucket).key(history_key(revision)).send().await?;
            let link = history.metadata().and_then(|metadata| metadata.get("history")).ok_or_else(|| io::Error::other(format!("native object for {revision} has no history link")))?;
            assert_eq!(serde_json::from_str::<Value>(link)?, json!({"revision": revision, "previous": previous}), "native history link for {revision}");
            let raw = timeout(DEADLINE, history.body.collect()).await??.into_bytes();
            assert_eq!(age::decrypt(&key, &raw)?, bytes, "native history object for {revision}");
            assert_eq!(store.open(&unit, ObjectKind::History(revision), &root).await?.as_deref(), Some(bytes), "record for {revision}");
        }
        Ok::<_, Box<dyn core::error::Error>>(())
    })
    .catch_unwind()
    .await;

    let keys = [state_key, history_key(first), history_key(second), history_key(third)];
    let removed = stream::iter(keys).then(async |key| native.delete_object().bucket(&bucket).key(key).send().await).collect::<Vec<_>>().await;
    attempted.unwrap_or_else(|panic| resume_unwind(panic))?;
    removed.into_iter().try_for_each(|answer| answer.map(drop))?;
    Ok(())
}

#[tokio::test]
async fn backblaze_refuses_a_conditional_claim_without_creating_a_version() -> Result<(), Box<dyn core::error::Error>> {
    let endpoint = variable("BACKBLAZE_S3_ENDPOINT")?;
    let bucket = variable("BACKBLAZE_BUCKET")?;
    let url = Url::parse(&endpoint)?;
    let region = url
        .host_str()
        .and_then(|host| host.strip_prefix("s3."))
        .and_then(|host| host.split_once('.'))
        .map(|(region, _)| region)
        .ok_or_else(|| io::Error::other("the Backblaze S3 endpoint names no region"))?;
    let native = client(&endpoint, region, Credentials::new(variable("BACKBLAZE_ACCESS_KEY_ID")?, variable("BACKBLAZE_SECRET_ACCESS_KEY")?, None, None, "trial"));
    let backend = Name::try_new(format!("zirbana-trial-{}", Uuid::new_v4().simple()))?;
    let key = format!("{backend}/account/state");
    let store = Store::from_client(backend, bucket.clone(), &native);
    let refused = store.lock(Scope::Account, &holder("ann")?).await;

    let observed = native.list_object_versions().bucket(&bucket).prefix(&key).send().await?;
    let versions = observed
        .versions()
        .iter()
        .map(|version| (version.key(), version.version_id()))
        .chain(observed.delete_markers().iter().map(|marker| (marker.key(), marker.version_id())))
        .filter(|(found, _)| *found == Some(key.as_str()))
        .collect::<Vec<_>>();
    let removed = stream::iter(versions.iter().filter_map(|(_, version)| *version))
        .then(async |version| native.delete_object().bucket(&bucket).key(&key).version_id(version).send().await)
        .collect::<Vec<_>>()
        .await;
    removed.into_iter().try_for_each(|answer| answer.map(drop))?;
    assert_matches!(refused, Err(StateFailure::Unconditional { bucket: named }) if named == bucket);
    assert_eq!((observed.is_truncated(), versions.as_slice()), (Some(false), &[][..]), "Backblaze version listing for {key}");
    Ok(())
}
