use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use core::time::Duration;
use std::process::Output;
use std::sync::Arc;

use bollard::models::ContainerCreateBody;
use jiff::Timestamp;
use object_store::ObjectStore;
use object_store::aws::{AmazonS3Builder, AwsAuthorizer, AwsCredential, S3ConditionalPut};
use object_store::azure::{AzureAccessKey, AzureAuthorizer, AzureCredential, MicrosoftAzureBuilder};
use object_store::client::HttpRequestBody;
use object_store::path::Path;
use reqwest::Client;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::json;
use tokio::time::timeout;
use zirbana::literal;
use zirbana::names::Name;
use zirbana_accounts::Provider;
use zirbana_backup::{Objects, Store as ArchiveStore};
use zirbana_backup_tests::{a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::state::ClaimStore;
use zirbana_docker::containers::health::Check;
use zirbana_faults::Line;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_registry::PinnedImage;
use zirbana_state::{Claim, Environment, Files, Holder, Postgres, Scope, StateFailure, StateKey, Store};

use crate::support::checkout::Checkout;
use crate::support::endpoint::local_docker;
use crate::support::shared::{PASSWORD, Shared, postgres};
use crate::support::unique;

// --- [VALUES] --------------------------------------------------------------------------

const AZURITE: &str = "mcr.microsoft.com/azure-storage/azurite@sha256:c26024d62bf4a5b88a40968afd217234c00e1fc9a4790dc6105d1ca7979f6eec";
const AZURE_ACCOUNT: &str = "devstoreaccount1";
const AZURE_KEY: &str = "Eby8vdM02xNOcqFlqUwJPLlmEtlCDXJ1OUzFT50uSRZ6IFsuFq2UVErCz4I6tq/K1SZFPTOtr/KBHBeksoGMGw==";

// --- [FIXTURES] ------------------------------------------------------------------------

async fn served(name: &str, image: PinnedImage, port: u16, command: &[&str], env: &[&str]) -> Result<Shared, Box<dyn Error>> {
    let port = NonZero::new(port).ok_or("a server listens on a port")?;
    let words = |stated: &[&str]| Some(stated.iter().map(|&word| word.to_owned()).collect());
    Shared::start(name, image, port, ContainerCreateBody { cmd: words(command), env: words(env), ..ContainerCreateBody::default() }, Check::Tcp(port), Vec::new()).await
}

async fn azure(bucket: &str) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>> {
    let server = served("azurite", PinnedImage::parse(AZURITE)?, 10_000, &["azurite-blob", "--blobHost", "0.0.0.0", "--skipApiVersionCheck", "--inMemoryPersistence"], &[]).await?;
    let endpoint = format!("http://127.0.0.1:{}/{AZURE_ACCOUNT}", server.port);
    let mut request = http::Request::put(format!("{endpoint}/{bucket}?restype=container")).header("content-length", "0").body(HttpRequestBody::empty())?;
    AzureAuthorizer::new(&AzureCredential::AccessKey(AzureAccessKey::try_new(AZURE_KEY)?), AZURE_ACCOUNT).try_authorize(&mut request)?;
    let (parts, _) = request.into_parts();
    Client::new().put(parts.uri.to_string()).headers(parts.headers).send().await?.error_for_status()?;
    let builder = MicrosoftAzureBuilder::new().with_account(AZURE_ACCOUNT).with_access_key(AZURE_KEY).with_container_name(bucket);
    Ok(Arc::new(builder.with_endpoint(endpoint).with_allow_http(true).build()?))
}

async fn s3(bucket: &str) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>> {
    let (image, [id, secret]) = (ServiceEngine::Seaweedfs.image(), ["trial", "trial-secret"]);
    let credentials = [format!("AWS_ACCESS_KEY_ID={id}"), format!("AWS_SECRET_ACCESS_KEY={secret}")];
    let command = ["server", "-dir=/data", "-s3", "-ip=127.0.0.1", "-ip.bind=0.0.0.0"];
    let server = served("s3", PinnedImage::new(&image.reference, image.digest.clone(), None), 8333, &command, &credentials.each_ref().map(String::as_str)).await?;
    let endpoint = format!("http://127.0.0.1:{}", server.port);
    let mut request = http::Request::put(format!("{endpoint}/{bucket}")).body(HttpRequestBody::empty())?;
    AwsAuthorizer::new(&AwsCredential { key_id: id.to_owned(), secret_key: secret.to_owned(), token: None }, "s3", "us-east-1").try_authorize(&mut request, None)?;
    let (parts, _) = request.into_parts();
    Client::new().put(parts.uri.to_string()).headers(parts.headers).send().await?.error_for_status()?;
    let builder = AmazonS3Builder::new().with_endpoint(endpoint).with_allow_http(true).with_region("us-east-1").with_bucket_name(bucket);
    Ok(Arc::new(builder.with_access_key_id(id).with_secret_access_key(secret).with_conditional_put(S3ConditionalPut::ETagMatch).build()?))
}

fn holder(user: &str) -> Holder { Holder { user: user.into(), host: "runner".into(), program: "trial".into(), command: "apply production".into(), started: Timestamp::UNIX_EPOCH } }

// --- [LAWS] ----------------------------------------------------------------------------

async fn keeps_state(store: Arc<dyn Store>) -> Result<(), Box<dyn Error>> {
    let key = StateKey::generate().expose_secret().parse::<StateKey>()?;
    let root = Path::from("shop/production");
    let environment = Environment { store: Arc::clone(&store), root: root.clone(), key: Some(Arc::new(key)), .. };
    let (ann, bob) = (holder("ann"), holder("bob"));
    let claim = async |user| environment.claim::<String, String>(Scope::everything(), user).await;
    let first: Claim<String, String> = match tokio::join!(claim(&ann), claim(&bob)) {
        (Ok(held), Err(StateFailure::Held { .. })) | (Err(StateFailure::Held { .. }), Ok(held)) => held,
        both => return Err(format!("two runs that claim at once end with one claim: {both:?}").into()),
    };
    first.set("web".to_owned(), Some("in the clear".to_owned())).await?;
    environment.take_over(&Scope::everything()).await?;
    assert_matches!(first.set("web".to_owned(), Some("late".to_owned())).await, Err(StateFailure::Ended { .. }), "a claim taken over writes nothing");
    let second = claim(&bob).await?;
    second.set("api".to_owned(), Some("a1".to_owned())).await?;
    second.release().await?;
    let held = environment.inspect::<String, String>().await?.state;
    assert_eq!(held.iter().map(|(address, value)| (address.as_str(), value.as_str())).collect::<Vec<_>>(), [("api", "a1"), ("web", "in the clear")], "both holders' values remain");
    for entry in store.list(&root).await? {
        let stored = store.read(&entry).await?.map_or_default(|stored| stored.bytes);
        assert!(!stored.windows(12).any(|window| window == b"in the clear"), "{entry} is not encrypted");
    }
    Ok(())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::azure(azure)]
#[case::s3(s3)]
#[tokio::test]
async fn an_object_store_keeps_state(#[case] opened: impl AsyncFn(&str) -> Result<Arc<dyn ObjectStore>, Box<dyn Error>>) -> Result<(), Box<dyn Error>> {
    keeps_state(Arc::new(opened(&unique("state")).await?)).await
}

#[tokio::test]
async fn azure_keeps_archives() -> Result<(), Box<dyn Error>> {
    let store = Arc::new(Objects { store: azure(&unique("archives")).await?, provider: Provider::Azure });
    an_archive_keeps_its_first_contents("first/", Arc::clone(&store) as Arc<dyn ArchiveStore>).await?;
    Ok(a_cut_backup_keeps_what_it_reports(&Line::intact(), "kept/", Arc::clone(&store) as Arc<dyn ArchiveStore>, store).await?)
}

#[tokio::test]
async fn postgresql_keeps_state() -> Result<(), Box<dyn Error>> {
    let server = postgres().await?;
    server.with_database("state", async |database| keeps_state(Arc::new(Postgres::open(server.login(database)).await?)).await).await
}

#[tokio::test]
async fn state_moves_with_every_environment_and_opens_to_its_readers_alone() -> Result<(), Box<dyn Error>> {
    let server = postgres().await?;
    server.with_database("moved", async |database| moved(&format!("postgresql://postgres@127.0.0.1:{}/{database}", server.port)).await).await
}

async fn moved(url: &str) -> Result<(), Box<dyn Error>> {
    let checkout = Checkout::new(&local_docker().await?, "studio")?;
    let [ann, bob, eve] = [StateKey::generate(), StateKey::generate(), StateKey::generate()];
    let run = async |key: &secrecy::SecretString, arguments: &[&str]| -> Result<(bool, String), Box<dyn Error>> {
        let mut command = checkout.engine(arguments)?;
        let Output { status, stdout, stderr } = timeout(Duration::from_secs(30), command.env("PGPASSWORD", PASSWORD).env("ZIRBANA_ROOT_KEY", key.expose_secret()).output()).await??;
        Ok((status.success(), String::from_utf8([stdout, stderr].concat())?))
    };
    let define = |state: Option<&serde_json::Value>| checkout.define(&json!({ "environments": [{ "id": "environment:production" }], "state": state }));
    let reads = async |key: &secrecy::SecretString, environment: &str| run(key, &["state", "inspect", environment]).await.map(|(is_read, report)| is_read && report.contains("Machine web"));

    let files = Files::new(EngineHome::User(checkout.home.path()).path(Location::Directory(Directory::Store)));
    let local = ClaimStore::new(files, &checkout.backend, None);
    for environment in ["production", "staging"] {
        let claim = local.open(&Name::try_new(environment)?, Scope::everything(), &holder("ann")).await?;
        claim.update(|draft| Ok::<_, StateFailure>(draft.hosts.insert(literal!(Name, "web"), "key".to_owned()))).await?;
        claim.release().await?;
    }
    let store = json!({ "postgresStore": { "url": url } });
    define(None)?;
    assert!(reads(&ann, "production").await?, "the files hold the state");
    for attempt in ["first", "repeated"] {
        let (is_moved, report) = run(&ann, &["state", "move", "--to", &store.to_string()]).await?;
        assert!(is_moved, "{attempt} move: {report}");
    }
    assert!(!run(&ann, &["state", "inspect", "production"]).await?.0, "the files no longer answer for a moved environment");

    define(Some(&store))?;
    let readers = [&ann, &bob].into_iter().map(|key| Ok(key.expose_secret().parse::<StateKey>()?.readers().to_string())).collect::<Result<String, StateFailure>>()?;
    fs_err::write(checkout.root.path().join("readers.txt"), readers)?;
    assert_eq!((reads(&ann, "production").await?, reads(&bob, "production").await?), (true, false), "one key opens the store before it is shared");
    assert!(run(&ann, &["state", "share", "readers.txt"]).await?.0, "the readers change");
    assert_eq!((reads(&bob, "production").await?, reads(&bob, "staging").await?, reads(&eve, "staging").await?), (true, true, false), "a new reader opens every environment");

    run(&ann, &["destroy", "production", "--out", "removal.json"]).await?;
    assert!(fs_err::exists(checkout.root.path().join("removal.json"))?, "a removal is saved");
    let refusals = [run(&bob, &["apply", "--plan", "removal.json"]).await?, run(&eve, &["apply", "--plan", "removal.json"]).await?].map(|(_, report)| report.contains("the state key"));
    assert_eq!(refusals, [false, true], "a saved plan opens to the readers of its state alone");

    assert!(run(&bob, &["state", "move", "--to", "local"]).await?.0, "a reader moves the state back");
    define(None)?;
    assert_eq!((reads(&bob, "production").await?, reads(&bob, "staging").await?), (true, true), "the files hold both environments again");
    Ok(())
}
