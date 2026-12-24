use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::process::Stdio;
use std::sync::Arc;

use bollard::models::ContainerCreateBody;
use jiff::Timestamp;
use object_store::ObjectStore;
use object_store::azure::{AzureAccessKey, AzureAuthorizer, AzureCredential, MicrosoftAzureBuilder};
use object_store::client::HttpRequestBody;
use object_store::path::Path;
use reqwest::Client;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use tempfile::{NamedTempFile, TempDir};
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;
use zirbana::names::Name;
use zirbana_accounts::{Provider, ProviderError, Refusal};
use zirbana_backup::{ArchiveFormat, Objects, Repository, RepositoryError, Subject};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::state::ClaimStore;
use zirbana_docker::Docker;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_registry::PinnedImage;
use zirbana_state::{Claim, Environment, Files, Holder, Postgres, Scope, StateFailure, StateKey, Store};

use crate::support::container::published;
use crate::support::endpoint::local_docker;
use crate::support::home;

// --- [VALUES] --------------------------------------------------------------------------

const AZURE: &str = "mcr.microsoft.com/azure-storage/azurite@sha256:c26024d62bf4a5b88a40968afd217234c00e1fc9a4790dc6105d1ca7979f6eec";
const AZURE_ACCOUNT: &str = "devstoreaccount1";
const AZURE_KEY: &str = "Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq/K1SZFPTOtr/KBHBeksoGMGw==";
const NAME: &str = "studio-state";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn started(docker: &Docker, image: &str, purpose: &str, port: u16, command: &[&str], env: &[&str]) -> Result<String, Box<dyn Error>> {
    let (reference, digest) = image.split_once('@').ok_or("the image states no digest")?;
    let pinned = PinnedImage::new(&reference.parse()?, digest.parse()?, None);
    docker.acquire(&pinned, None).await?;
    let owned = |values: &[&str]| Some(values.iter().map(|&value| value.to_owned()).collect());
    published(docker, purpose, port, ContainerCreateBody { image: Some(pinned.reference), cmd: owned(command).filter(|_| !command.is_empty()), env: owned(env), ..ContainerCreateBody::default() })
        .await
}

async fn answered<T, E: Into<Box<dyn Error>>>(mut ask: impl AsyncFnMut() -> Result<T, E>) -> Result<T, Box<dyn Error>> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match ask().await {
            Ok(answer) => break Ok(answer),
            Err(refused) if Instant::now() > deadline => break Err(refused.into()),
            Err(_) => sleep(Duration::from_millis(250)).await,
        }
    }
}

async fn azure(docker: &Docker) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>> {
    let address = started(docker, AZURE, "host-azure-store", 10_000, &["azurite-blob", "--blobHost", "0.0.0.0", "--skipApiVersionCheck", "--inMemoryPersistence"], &[]).await?;
    let endpoint = format!("http://{address}/{AZURE_ACCOUNT}");
    let key = AzureCredential::AccessKey(AzureAccessKey::try_new(AZURE_KEY)?);
    answered(async || {
        let mut request = http::Request::put(format!("{endpoint}/{NAME}?restype=container")).header("content-length", "0").body(HttpRequestBody::empty())?;
        AzureAuthorizer::new(&key, AZURE_ACCOUNT).try_authorize(&mut request)?;
        let (parts, _) = request.into_parts();
        Client::new().put(parts.uri.to_string()).headers(parts.headers).send().await?.error_for_status().map_err(Box::<dyn Error>::from)
    })
    .await?;
    let builder = MicrosoftAzureBuilder::new().with_account(AZURE_ACCOUNT).with_access_key(AZURE_KEY).with_container_name(NAME);
    Ok(Arc::new(builder.with_endpoint(endpoint).with_allow_http(true).build()?))
}

async fn postgres(docker: &Docker) -> Result<Postgres, Box<dyn Error>> {
    let image = ServiceEngine::Postgres.image();
    let address = started(docker, &image.reference.whole(), "host-postgres-store", 5432, &["postgres", "-c", "listen_addresses=*"], &["POSTGRES_PASSWORD=trial"]).await?;
    let options = format!("postgresql://postgres@{address}/postgres").parse::<PgConnectOptions>()?.password("trial");
    answered(async || Postgres::open(options.clone()).await).await
}

fn holder(user: &str) -> Holder { Holder { user: user.into(), host: "runner".into(), program: "trial".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH } }

pub(crate) async fn keeps_state(store: impl Store + 'static, backend: &str) -> Result<(), Box<dyn Error>> {
    let key = Arc::new(StateKey::generate().expose_secret().parse::<StateKey>()?);
    let environment = Environment { store: Arc::new(store), root: Path::from(backend).join("production"), key: Some(key), .. };
    let opened = async |user: &str| environment.claim::<String, String>(Scope::everything(), &holder(user)).await;
    let first: Claim<String, String> = opened("ann").await?;
    first.set("web".to_owned(), Some("w1".to_owned())).await?;
    assert_matches!(opened("bob").await, Err(StateFailure::Held { holder, .. }) if holder.user == "ann");
    environment.take_over(&Scope::everything()).await?;
    assert_matches!(first.set("web".to_owned(), Some("late".to_owned())).await, Err(StateFailure::Ended { .. }), "a claim taken over writes nothing");
    let second = opened("bob").await?;
    second.set("api".to_owned(), Some("a1".to_owned())).await?;
    second.release().await?;
    let held = environment.inspect::<String, String>().await?.state;
    assert_eq!(held.iter().map(|(address, value)| (address.as_str(), value.as_str())).collect::<Vec<_>>(), [("api", "a1"), ("web", "w1")], "both holders' values remain");
    Ok(())
}

pub(crate) async fn keeps_archives(store: Arc<dyn ObjectStore>, provider: Provider, backend: &str) -> Result<(), Box<dyn Error>> {
    let format = ArchiveFormat { content_type: "application/x-tar", metadata_name: "snapshot" };
    let repository = Repository::<String>::new(Arc::new(Objects { store, provider }), format!("{backend}/production/backups/"), format);
    let orders = Subject { service: "postgres".to_owned(), name: "orders".to_owned() };
    let file = NamedTempFile::new()?;
    let contents = (0_u32..).flat_map(u32::to_le_bytes).take(17 * 1024 * 1024).collect::<Vec<_>>();
    fs_err::write(file.path(), &contents)?;
    let ids = [1, 2, 3].map(Uuid::from_u128);
    for id in ids {
        let saved = repository.save(&orders, id, &"primary".to_owned(), file.path(), None).await?;
        assert_eq!((saved.id, saved.bytes), (id, u64::try_from(contents.len())?), "the saved archive");
        assert_eq!(repository.save(&orders, id, &"primary".to_owned(), file.path(), None).await?, saved, "saving it again returns the same archive");
        sleep(Duration::from_millis(1_100)).await;
    }
    assert_matches!(repository.save(&orders, ids[0], &"replica".to_owned(), file.path(), None).await, Err(RepositoryError::Conflict { .. }));
    let locked = repository.save(&orders, Uuid::from_u128(4), &"primary".to_owned(), file.path(), Some(Timestamp::now())).await;
    assert_matches!(locked, Err(RepositoryError::Storage(ProviderError::Refused { refusal: Refusal::Unsupported(_), .. })));
    let copy = NamedTempFile::new()?;
    assert_eq!(repository.open(&orders, ids[2], copy.reopen()?).await?, "primary", "metadata of the opened archive");
    assert!(fs_err::read(copy.path())? == contents, "the opened archive differs from the saved one");
    repository.retain(&orders, NonZero::new(2).ok_or("two is not zero")?, NonZero::<usize>::MIN).await?;
    assert_eq!(repository.list(None).await?.iter().map(|archive| archive.id).collect::<Vec<_>>(), [ids[2], ids[1]], "the newest two remain");
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn azure_blob_storage_keeps_state_and_archives() -> Result<(), Box<dyn Error>> {
    let store = azure(&local_docker().await?).await?;
    keeps_state(Arc::clone(&store), NAME).await?;
    keeps_archives(store, Provider::Azure, NAME).await
}

#[tokio::test]
async fn postgresql_keeps_state() -> Result<(), Box<dyn Error>> { keeps_state(postgres(&local_docker().await?).await?, NAME).await }

#[tokio::test]
async fn state_moves_and_changes_readers_through_the_commands() -> Result<(), Box<dyn Error>> {
    let docker = local_docker().await?;
    let image = ServiceEngine::Postgres.image();
    let address = started(&docker, &image.reference.whole(), "host-moved-state", 5432, &["postgres", "-c", "listen_addresses=*"], &["POSTGRES_PASSWORD=trial"]).await?;
    let options = format!("postgresql://postgres@{address}/postgres").parse::<PgConnectOptions>()?.password("trial");
    answered(async || Postgres::open(options.clone()).await).await?;

    let (root, home) = (TempDir::new_in(env!("CARGO_TARGET_TMPDIR"))?, home()?);
    let [ann, bob] = [StateKey::generate(), StateKey::generate()];
    let shared = json!({"postgresStore": {"url": format!("postgresql://postgres@{address}/postgres")}});
    let define = |state: Option<&Value>| {
        let state = state.map(|store| format!(", \"state\": {store}")).unwrap_or_default();
        fs_err::write(
            root.path().join("backend.ts"),
            format!(r#"export default {{"schema": "{}", "backend": "studio", "environments": [{{"id": "environment:production"}}]{state}}};"#, env!("CARGO_PKG_VERSION")),
        )
    };
    let run = async |key: &SecretString, arguments: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_zirbana"));
        command
            .args(arguments)
            .current_dir(root.path())
            .env("HOME", home.path())
            .env("PGPASSWORD", "trial")
            .env("ZIRBANA_ROOT_KEY", key.expose_secret())
            .env_remove("DOPPLER_TOKEN")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = timeout(Duration::from_secs(30), command.output()).await??;
        println!("$ zirbana {}\n{}{}", arguments.join(" "), String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        Ok::<_, Box<dyn Error>>((output.status.success(), String::from_utf8(output.stdout)?, String::from_utf8(output.stderr)?))
    };
    let local = ClaimStore::new(Files::new(EngineHome::User(home.path()).path(Location::Directory(Directory::Store))), &Name::try_new("studio")?, None);
    let web = Name::try_new("web")?;
    for environment in ["production", "staging"] {
        let claim = local.open(&Name::try_new(environment)?, &holder("ann")).await?;
        claim.update(|draft| Ok::<_, StateFailure>(draft.contents.hosts.insert(web.clone(), format!("key of {environment}")))).await?;
        claim.release().await?;
    }

    define(None)?;
    let destination = shared.to_string();
    let (is_moved, report, _) = run(&ann, &["state", "move", "--to", &destination]).await?;
    assert!(is_moved && report.contains("  production\n  staging\n") && report.contains(&format!("Set `state` in the definition to {destination}")), "{report}");
    assert_eq!(run(&ann, &["state", "move", "--to", &destination]).await?.0, true, "a finished move can run again");
    let (is_read, _, refusal) = run(&ann, &["state", "inspect", "production"]).await?;
    assert!(!is_read && refusal.contains("the state of `production` moved to"), "{refusal}");

    define(Some(&shared))?;
    assert!(run(&ann, &["state", "inspect", "production"]).await?.1.contains("Machine web has a recorded SSH identity"), "the declared store holds the state");
    assert!(!run(&bob, &["state", "inspect", "production"]).await?.0, "another key reads nothing");
    let readers = [&ann, &bob].into_iter().map(|key| Ok(key.expose_secret().parse::<StateKey>()?.readers().to_string())).collect::<Result<String, StateFailure>>()?;
    fs_err::write(root.path().join("readers.txt"), readers)?;
    assert!(run(&ann, &["state", "share", "readers.txt"]).await?.0, "the readers change");
    assert!(run(&bob, &["state", "inspect", "staging"]).await?.0, "the new reader opens every environment");

    let planned = run(&ann, &["destroy", "production", "--out", "removal.json"]).await?;
    let saved = fs_err::read_to_string(root.path().join("removal.json"))?;
    assert!(saved.contains("\"sealed\"") && !saved.contains("\"basis\""), "{planned:?} saved {saved}");
    let applied = run(&bob, &["apply", "--plan", "removal.json"]).await?;
    assert!(!applied.2.contains("state key"), "{applied:?}");
    let refused = run(&StateKey::generate(), &["apply", "--plan", "removal.json"]).await?;
    assert!(!refused.0 && refused.2.contains("the state key"), "{refused:?}");

    assert!(run(&bob, &["state", "move", "--to", "local"]).await?.0, "state moves back");
    define(None)?;
    assert!(run(&bob, &["state", "inspect", "staging"]).await?.1.contains("Machine web has a recorded SSH identity"), "the files hold the state again");
    Ok(())
}
