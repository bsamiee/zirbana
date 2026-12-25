use core::assert_matches;
use core::panic::AssertUnwindSafe;
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;
use std::panic::resume_unwind;
use std::process::Stdio;
use std::sync::Arc;

use futures::{FutureExt, TryStreamExt};
use jiff::Timestamp;
use object_store::aws::{AmazonS3, AmazonS3Builder};
use object_store::path::Path;
use object_store::{ObjectStore, ObjectStoreExt};
use secrecy::ExposeSecret;
use serde_json::json;
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::names::Name;
use zirbana::reference::Address;
use zirbana_deployment::state::{ClaimStore, DeploymentIdentity};
use zirbana_state::records::{Fingerprint, Revision};
use zirbana_state::{Holder, Scope, StateFailure, StateKey};

use super::variable;

// --- [FIXTURES] ------------------------------------------------------------------------

const DEADLINE: Duration = Duration::from_secs(30);

fn holder(user: &str) -> Holder {
    Holder {
        user: user.to_owned(),
        host: "zirbana-trial".to_owned(),
        program: concat!("zirbana ", env!("CARGO_PKG_VERSION")).to_owned(),
        command: "zirbana apply production".to_owned(),
        started: Timestamp::constant(1_795_772_400, 0),
    }
}

fn bucket(name: &str) -> Result<AmazonS3, Box<dyn core::error::Error>> {
    let builder = AmazonS3Builder::new().with_endpoint(variable("R2_ENDPOINT")?).with_region("auto").with_bucket_name(name);
    let builder = builder.with_access_key_id(variable("R2_ACCESS_KEY_ID")?).with_secret_access_key(variable("R2_SECRET_ACCESS_KEY")?);
    Ok(std::env::var("R2_SESSION_TOKEN").into_iter().fold(builder, AmazonS3Builder::with_token).build()?)
}

// --- [STATE] ---------------------------------------------------------------------------

#[tokio::test]
async fn r2_claim_transfer_rejects_the_old_writer_and_keeps_committed_records() -> Result<(), Box<dyn core::error::Error>> {
    let backend = Name::try_new(format!("zirbana-trial-{}", Uuid::new_v4().simple()))?;
    let name = variable("R2_STATE_BUCKET")?;
    let native = Arc::new(bucket(&name)?);
    let (ann, bob, key) = (holder("ann"), holder("bob"), StateKey::generate());
    let opened = |identity: &str| Ok::<_, StateFailure>(ClaimStore::new(Arc::clone(&native), &backend, Some(identity.parse()?)));
    let (environment, host) = (Name::try_new("production")?, Name::try_new("web")?);
    let revisions = [2, 3, 1].map(|id| Revision { at: ann.started, id: Uuid::from_u128(id) });
    let store = opened(key.expose_secret())?;

    let project = TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?;
    let definition = json!({"schema": env!("CARGO_PKG_VERSION"), "backend": backend, "state": {"cloudflare.r2": {"bucket": name}}});
    fs_err::tokio::write(project.path().join("backend.ts"), format!("export default {definition};\n")).await?;
    let unlocking = async || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command.args(["state", "unlock", "production"]).current_dir(project.path()).env_remove("CLOUDFLARE_API_TOKEN").env_remove("ZIRBANA_LOG").stdin(Stdio::null()).kill_on_drop(true);
        timeout(DEADLINE, command.output()).await?
    };

    let attempted = AssertUnwindSafe(Box::pin(async {
        let (previous, winner, refused) = match tokio::join!(store.open(&environment, Scope::everything(), &ann), store.open(&environment, Scope::everything(), &bob)) {
            (Ok(held), Err(other)) => (held, &ann, other),
            (Err(other), Ok(held)) => (held, &bob, other),
            other => return Err(io::Error::other(format!("expected one claim on {environment} of {backend}: {other:?}")).into()),
        };
        assert_matches!(refused, StateFailure::Held { environment: named, holder, .. } if named == environment.as_ref() && *holder == *winner);

        previous.update(|draft| Ok::<_, StateFailure>(draft.contents.hosts.insert(host.clone(), "predecessor".to_owned()))).await?;
        let whole = BTreeSet::from(["release".parse::<Address>()?]);
        for revision in revisions {
            let fingerprint = Fingerprint::of(&revision)?;
            previous.update(|draft| draft.begin_release(&DeploymentIdentity { revision, fingerprint, source: None }, &whole)).await?;
            previous.update(|draft| draft.commit_release(&whole)).await?;
        }
        assert_matches!(opened(StateKey::generate().expose_secret())?.read(&environment).await, Err(StateFailure::Key { .. }));

        let removed = unlocking().await?;
        let expected =
            format!("claim on {environment}: removed\n  user: {}\n  host: {}\n  program: {}\n  command: {}\n  started: {}\n", winner.user, winner.host, winner.program, winner.command, winner.started);
        assert_eq!((removed.status.code(), removed.stdout.as_slice(), removed.stderr.as_slice()), (Some(0), expected.as_bytes(), &[][..]));

        let absent = unlocking().await?;
        let unclaimed = format!("claim on {environment}: absent\n");
        assert_eq!((absent.status.code(), absent.stdout.as_slice(), absent.stderr.as_slice()), (Some(0), unclaimed.as_bytes(), &[][..]));

        let next = store.open(&environment, Scope::everything(), winner).await?;
        assert_eq!(next.state().contents.hosts.get(&host).map(String::as_str), Some("predecessor"), "{environment} state after the CLI cleared its claim");
        let late = previous.update(|draft| Ok::<_, StateFailure>(draft.contents.hosts.insert(host.clone(), "stale".to_owned()))).await;
        assert_matches!((late, previous.release().await), (Err(StateFailure::Ended { .. }), Err(StateFailure::Ended { .. })));
        next.update(|draft| Ok::<_, StateFailure>(draft.contents.hosts.insert(host.clone(), "successor".to_owned()))).await?;
        next.release().await?;

        let (state, holders) = store.inspect(&environment).await?;
        let state = state.ok_or_else(|| io::Error::other("the released environment holds no state"))?;
        assert_eq!(state.contents.hosts.get(&host).map(String::as_str), Some("successor"), "{environment} state after release");
        assert_eq!((state.history().map(|committed| committed.release.revision).collect::<Vec<_>>(), holders), (revisions.into_iter().rev().collect(), Vec::new()), "{environment} revision order");
        for found in native.list(Some(&Path::from(backend.as_ref()))).try_collect::<Vec<_>>().await? {
            let stored = native.get(&found.location).await?.bytes().await?;
            assert!(!stored.windows(b"successor".len()).any(|window| window == b"successor"), "{} holds state in the clear", found.location);
        }
        Ok::<_, Box<dyn core::error::Error>>(())
    }))
    .catch_unwind()
    .await;

    for found in native.list(Some(&Path::from(backend.as_ref()))).try_collect::<Vec<_>>().await? {
        native.delete(&found.location).await?;
    }
    attempted.unwrap_or_else(|panic| resume_unwind(panic))
}
