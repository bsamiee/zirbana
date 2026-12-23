use core::panic::AssertUnwindSafe;
use core::time::Duration;
use core::{assert_matches, iter};
use std::io;
use std::panic::resume_unwind;
use std::process::Stdio;
use std::sync::Arc;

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
use oci_spec::image::Digest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_deployment::record::Deployed;
use zirbana_state::bucket::Store;
use zirbana_state::encryption::StateKey;
use zirbana_state::environment::{ClaimStore, DeploymentIdentity, Holder, Snapshot};
use zirbana_state::errors::{StateFailure, StateLocation};
use zirbana_state::journal::{OperationAction, Revision};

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
    let backend = Name::try_new(format!("zirbana-trial-{}", Uuid::new_v4().simple()))?;
    let bucket = variable("R2_STATE_BUCKET")?;
    let endpoint = variable("R2_ENDPOINT")?;
    let native = client(&endpoint, "auto", Credentials::new(variable("R2_ACCESS_KEY_ID")?, variable("R2_SECRET_ACCESS_KEY")?, std::env::var("R2_SESSION_TOKEN").ok(), None, "trial"));
    let (ann, bob, key) = (holder("ann")?, holder("bob")?, Identity::generate());
    let root = Arc::new(key.to_string().expose_secret().parse::<StateKey>()?);
    let (environment, host) = (Name::try_new("production")?, Name::try_new("web")?);
    let revisions = [2, 3, 1].map(|id| Revision { at: ann.started, id: Uuid::from_u128(id) });
    let guard: Digest = "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".parse()?;
    let store = ClaimStore::Bucket { store: Store::from_client(backend.clone(), bucket.clone(), &native), root };
    let state_key = format!("{backend}/environment/production/state");
    let history_key = |revision: Revision| format!("{backend}/environment/production/history/{}.age", revision.id);

    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let definition = json!({"schema": env!("CARGO_PKG_VERSION"), "backend": backend, "state": {"cloudflare.r2": {"bucket": bucket}}});
    fs_err::tokio::write(project.path().join("backend.ts"), format!("export default {definition};\n")).await?;
    let unlocking = async || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command.args(["state", "unlock", "production"]).current_dir(project.path()).env_remove("CLOUDFLARE_API_TOKEN").env_remove("ZIRBANA_LOG").stdin(Stdio::null()).kill_on_drop(true);
        timeout(DEADLINE, command.output()).await?
    };

    let attempted = AssertUnwindSafe(Box::pin(async {
        let claims = tokio::join!(store.open::<Deployed>(&environment, &ann), store.open::<Deployed>(&environment, &bob));
        let (mut previous, winner, refused) = match claims {
            (Ok(held), Err(other)) => (held, &ann, other),
            (Err(other), Ok(held)) => (held, &bob, other),
            other => return Err(io::Error::other(format!("expected one claim on {environment} of {backend}: {other:?}")).into()),
        };
        assert_matches!(refused, StateFailure::Held { backend: named, environment: held, holder } if named == backend && held == environment && *holder == *winner);

        previous.update(|draft| Ok::<_, StateFailure>(draft.contents.hosts.insert(host.clone(), "predecessor".to_owned()))).await?;
        for revision in revisions {
            let release = DeploymentIdentity { revision, fingerprint: revision.id.to_string() };
            let id = previous.begin_release(release, OperationAction::Apply, None, revision.at).await?;
            previous.update(|draft| draft.commit_release(&id, guard.clone(), revision.at)).await?;
        }
        let stranger = ClaimStore::Bucket { store: Store::from_client(backend.clone(), bucket.clone(), &native), root: Arc::new(StateKey::generate()) };
        assert_matches!(stranger.read::<Deployed>(&environment).await, Err(StateFailure::Unread { at: StateLocation::Object { object, .. }, .. }) if object == state_key);

        let removed = unlocking().await?;
        let expected =
            format!("claim on {environment}: removed\n  user: {}\n  host: {}\n  engine: {}\n  command: {}\n  started: {}\n", winner.user, winner.host, winner.engine, winner.command, winner.started);
        assert_eq!((removed.status.code(), removed.stdout.as_slice(), removed.stderr.as_slice()), (Some(0), expected.as_bytes(), &[][..]));

        let absent = unlocking().await?;
        let unclaimed = format!("claim on {environment}: absent\n");
        assert_eq!((absent.status.code(), absent.stdout.as_slice(), absent.stderr.as_slice()), (Some(0), unclaimed.as_bytes(), &[][..]));

        let mut next = store.open::<Deployed>(&environment, winner).await?;
        assert_eq!(next.state().contents.hosts.get(&host).map(String::as_str), Some("predecessor"), "{environment} state after the CLI cleared its claim");
        let before = native.head_object().bucket(&bucket).key(&state_key).send().await?;
        assert_matches!(previous.update(|draft| Ok(draft.contents.hosts.insert(host.clone(), "stale".to_owned()))).await,
            Err(StateFailure::Changed { at: StateLocation::Object { object, .. } }) if object == state_key);
        assert_matches!(previous.release().await, Err(StateFailure::Changed { at: StateLocation::Object { object, .. } }) if object == state_key);
        let after = native.head_object().bucket(&bucket).key(&state_key).send().await?;
        assert_matches!((before.e_tag(), after.e_tag()), (Some(prior), Some(found)) if found == prior, "stale claim changed {state_key}");
        assert_matches!(store.open::<Deployed>(&environment, &bob).await,
            Err(StateFailure::Held { backend: named, environment: held, holder }) if named == backend && held == environment && *holder == *winner);

        next.update(|draft| Ok::<_, StateFailure>(draft.contents.hosts.insert(host.clone(), "successor".to_owned()))).await?;
        next.release().await?;
        let held = store.inspect::<Deployed>(&environment).await?;
        assert_eq!(held.state.as_ref().and_then(|state| state.contents.hosts.get(&host)).map(String::as_str), Some("successor"), "{environment} state after release");
        assert_eq!((held.revisions, held.holder), (revisions.into_iter().rev().collect::<Vec<_>>(), None), "{environment} revision order");

        let object = native.get_object().bucket(&bucket).key(&state_key).send().await?;
        let stored = timeout(DEADLINE, object.body.collect()).await??.into_bytes();
        let envelope = zirbana::decoding::read::<Value>(&stored)?;
        assert_eq!(envelope.get("claim"), Some(&Value::Null), "{state_key} after release");
        let sealed = envelope.get("state").and_then(Value::as_str).ok_or_else(|| io::Error::other(format!("{state_key} holds no sealed state")))?;
        zirbana::decoding::read::<Snapshot<Deployed>>(&age::decrypt(&key, &BASE64_STANDARD.decode(sealed)?)?)?;
        for revision in revisions {
            let history = native.get_object().bucket(&bucket).key(history_key(revision)).send().await?;
            let raw = timeout(DEADLINE, history.body.collect()).await??.into_bytes();
            assert_eq!(zirbana::decoding::read::<Snapshot<Deployed>>(&age::decrypt(&key, &raw)?)?.applied().map(|applied| applied.revision), Some(revision), "native history object for {revision}");
        }
        Ok::<_, Box<dyn core::error::Error>>(())
    }))
    .catch_unwind()
    .await;

    let keys = iter::once(state_key).chain(revisions.map(history_key));
    let removed = stream::iter(keys).then(async |object| native.delete_object().bucket(&bucket).key(object).send().await).collect::<Vec<_>>().await;
    attempted.unwrap_or_else(|panic| resume_unwind(panic))?;
    for answer in removed {
        answer?;
    }
    Ok(())
}
