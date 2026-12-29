use core::{assert_matches, error::Error, num::NonZero, time::Duration};
use std::{collections::BTreeSet, process::Output, sync::Arc};

use aws_sdk_s3::primitives::ByteStream;
use bollard::models::ContainerCreateBody;
use jiff::{SignedDuration, Timestamp};
use object_store::ObjectStore;
use object_store::aws::{AmazonS3Builder, AwsAuthorizer, AwsCredential, S3ConditionalPut};
use object_store::azure::{AzureAccessKey, AzureAuthorizer, AzureCredential, MicrosoftAzureBuilder};
use object_store::{client::HttpRequestBody, path::Path};
use reqwest::Client;
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio::time::timeout;
use uuid::Uuid;
use zirbana::hosting::{ResourceKind, ServiceKind};
use zirbana::{literal, reference::Address};
use zirbana_accounts::Provider;
use zirbana_backup::{ArchiveFormat, Capture, Objects, Repository, S3, Subject};
use zirbana_backup_tests::{a_cut_backup_keeps_what_it_reports, an_archive_keeps_its_first_contents, capture, file};
use zirbana_deployment::host::paths::{Directory, EngineHome, Location};
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::requests::{Progress, invoke, releases::Apply};
use zirbana_deployment::runs::{RunReport, RunState};
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_deployment::{DeploymentError, FailureClass};
use zirbana_docker::containers::health::Check;
use zirbana_faults::Line;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_provisioning::{execution::Outputs, graph::Action};
use zirbana_registry::PinnedImage;
use zirbana_state::{Environment, Files, KeyFault, Postgres, Scope, StateFailure, StateKey, Store};
use zirbana_state_tests::{holder, keeps};

use crate::support::shared::{PASSWORD, Shared, archive_store, postgres};
use crate::support::{ENGINE, succeeded, unique};
use crate::{support::checkout::Checkout, support::endpoint::local_docker};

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

async fn keeps_state(store: Arc<dyn Store>) -> Result<(), Box<dyn Error>> {
    let key = StateKey::generate().expose_secret().parse::<StateKey>()?;
    Ok(keeps(&Environment { store, root: Path::from("shop/production"), key: Some(Arc::new(key)), .. }).await?)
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
    let store = Arc::new(Objects::new(azure(&unique("archives")).await?, Provider::Azure));
    an_archive_keeps_its_first_contents("first/", Arc::clone(&store) as Arc<dyn zirbana_backup::Store>).await?;
    Ok(a_cut_backup_keeps_what_it_reports(&Line::intact(), "kept/", Arc::clone(&store) as Arc<dyn zirbana_backup::Store>, store).await?)
}

#[tokio::test]
async fn an_archive_goes_by_its_id_after_a_review_unless_a_protection_or_a_lock_covers_it() -> Result<(), Box<dyn Error>> {
    let checkout = Checkout::new(&local_docker().await?, "archives")?;
    let (storage, endpoint, [writer, deletion]) = archive_store("archives", true).await?;
    let bucket = S3 { storage, bucket: "archives".to_owned() };
    let s3 = bucket.storage.s3();
    let declare = |name: &str| {
        let store = json!({ "s3Compatible": { "bucket": name, "endpoint": endpoint, "region": "us-east-1" } });
        checkout.define(&json!({ "environments": [{ "id": "environment:production", "backup": { "store": store, "deletion": { "credential": "ARCHIVE_DELETE" } } }] }))
    };
    declare(&bucket.bucket)?;
    let run = async |credentials: [(&str, &str); 2], arguments: &[&str]| -> Result<(Option<i32>, String), Box<dyn Error>> {
        let mut command = checkout.engine(arguments)?;
        let Output { status, stdout, stderr } = timeout(Duration::from_secs(30), command.envs(credentials).output()).await??;
        Ok((status.code(), String::from_utf8([stdout, stderr].concat())?))
    };
    let remove = async |Subject { service, name }: &Subject, id: Uuid, form: &[&str]| run(deletion, &[&["backup", "remove", "production", service, name, &id.to_string()], form].concat()).await;

    let format = ArchiveFormat { content_type: "application/octet-stream", metadata_name: "snapshot" };
    let archives = Repository::new(Arc::new(bucket.clone()), format!("{}/production/backups/", checkout.backend), format);
    let [shop, web, blog, cart] = [("main", "shop_db"), ("main", "web_db"), ("rows", "blog_db"), ("kv", "0")].map(|(service, name)| Subject { service: service.to_owned(), name: name.to_owned() });
    let (source, [unread, kept, locked]) = (file(b"archive")?, [1, 2, 3].map(Uuid::from_u128));
    let month = Timestamp::now() + SignedDuration::from_hours(30 * 24);
    archives.save(capture(&shop, kept, source.path())).await?;
    archives.save(Capture { retain_until: Some(month), ..capture(&shop, locked, source.path()) }).await?;
    for subject in [&web, &blog, &cart] {
        archives.save(capture(subject, kept, source.path())).await?;
    }
    s3.put_object().bucket(&bucket.bucket).key(archives.key(&shop, unread)).body(ByteStream::from_static(b"half")).send().await?;

    let files = Files::new(EngineHome::User(checkout.home.path()).path(Location::Directory(Directory::Store)));
    let claim = ClaimStore::new(files, &checkout.backend, None).open(&literal!(Name, "production"), Scope::everything(), &holder("ann")).await?;
    let protected = |draft: &mut Snapshot| {
        let held = |kind, engine, declared: Option<&str>, shares: Value| {
            json!({
                "secrets": {}, "ports": {}, "shares": {},
                "ownership": { "category": ServiceKind::Resource(kind), "engine": engine, "declared": declared, "shares": shares }
            })
        };
        draft.services = serde_path_to_error::deserialize(json!({ "instances": {
            "main": held(ResourceKind::Postgres, ServiceEngine::Postgres, None, json!({ "web_db": "app:web/database:db" })),
            "rows": held(ResourceKind::Postgres, ServiceEngine::Postgres, Some("instance:rows"), json!({ "blog_db": "app:blog/database:db" })),
            "kv": held(ResourceKind::Kv, ServiceEngine::Valkey, None, json!({ "web_cart": "app:web/kv:cart" })),
        } }))?;
        for owner in ["app:web/database:db", "instance:rows", "app:web/kv:cart"] {
            let address = owner.parse::<Address>()?;
            let object = draft.records.entry(address.clone()).or_default();
            object.intend(&address, Action::Create, json!({}), Value::Null, None)?;
            object.complete(Outputs::default());
            object.protect(true);
        }
        Ok::<_, Box<dyn Error>>(())
    };
    claim.update(protected).await?;
    claim.release().await?;

    for (arguments, expected) in [(&["backup", "list", "production"][..], 0), (&["backup", "test", "production", "main", "shop_db"], 69)] {
        let (status, report) = run(writer, arguments).await?;
        assert!(status == Some(expected) && report.contains(&unread.to_string()) && report.contains("`backup remove`"), "{arguments:?}: {status:?} {report}");
    }
    let refusals = [
        (&web, kept, "app:web/database:db is protected"),
        (&blog, kept, "instance:rows is protected"),
        (&cart, kept, "app:web/kv:cart is protected"),
        (&shop, locked, "a lock keeps it until"),
        (&shop, Uuid::nil(), "is missing"),
    ];
    for (subject, id, reason) in refusals {
        let (status, refusal) = remove(subject, id, &["--apply"]).await?;
        assert!(status != Some(0) && refusal.contains(reason), "{subject} {id}: {refusal}");
    }
    let planned = [remove(&shop, unread, &["--out", "unread.json"]).await?, remove(&shop, kept, &["--out", "kept.json"]).await?];
    assert!(planned.iter().all(|(status, _)| *status == Some(0)), "{planned:?}");
    let ids = async || Ok::<_, Box<dyn Error>>(zirbana_backup::Store::list(&bucket, "").await?.into_iter().map(|(key, _)| key).collect::<BTreeSet<_>>());
    let before = [(&shop, unread), (&shop, kept), (&shop, locked), (&web, kept), (&blog, kept), (&cart, kept)].map(|(subject, id)| archives.key(subject, id));
    assert_eq!(ids().await?, BTreeSet::from(before.clone()), "neither a refusal nor a plan deletes anything");

    let replacement = s3.put_object().bucket(&bucket.bucket).key(&before[1]).body(ByteStream::from_static(b"another")).send().await?;
    let version = replacement.version_id().ok_or("the locked bucket did not issue a replacement version")?;
    for (plan, archive, absent) in [("kept.json", kept, false), ("unread.json", unread, false), ("unread.json", unread, true)] {
        let mut command = checkout.engine(&["apply", "--plan", plan, "--json"])?;
        let output = timeout(Duration::from_secs(30), command.envs(deletion).output()).await??;
        let removed = succeeded(output)?.parse::<Value>()?;
        assert_eq!((removed.get("archive"), removed.get("wasAbsent")), (Some(&json!(archive)), Some(&json!(absent))), "{plan}");
    }
    let versions = s3.list_object_versions().bucket(&bucket.bucket).prefix(&before[1]).send().await?;
    assert_eq!(versions.versions().iter().map(aws_sdk_s3::types::ObjectVersion::version_id).collect::<Vec<_>>(), [Some(version)], "only the replacement survives");
    let [_, left @ ..] = before;
    let (markers, remaining): (BTreeSet<_>, BTreeSet<_>) = ids().await?.into_iter().partition(|key| key.contains("/.retention/"));
    let attempts = |path: &str| markers.iter().filter_map(|key| key.split_once(path).map(|(_, attempt)| attempt)).collect::<BTreeSet<_>>();
    let deleting = attempts("/.retention/deleting/");
    assert_eq!(deleting.len(), 2, "only the two present archives require a deletion");
    assert_eq!(attempts("/.retention/finished/"), deleting, "both deletions settled");
    assert_eq!(remaining, BTreeSet::from(left), "the reviewed archive goes alone");
    declare("elsewhere")?;
    let (status, answer) = run(deletion, &["apply", "--plan", "unread.json"]).await?;
    assert!(status == Some(65) && answer.contains("another backend or backup store"), "a plan of another store: {status:?} {answer}");
    Ok(())
}

#[tokio::test]
async fn postgresql_keeps_state() -> Result<(), Box<dyn Error>> {
    let server = postgres().await?;
    server.with_database("state", async |database| keeps_state(Arc::new(Postgres::open(server.login(database)).await?)).await).await
}

#[tokio::test]
async fn state_moves_with_every_environment_and_opens_to_its_readers_alone() -> Result<(), Box<dyn Error>> {
    let server = postgres().await?;
    server.with_database("moved", async |database| moved(&server, database).await).await
}

async fn moved(server: &Shared, database: &str) -> Result<(), Box<dyn Error>> {
    let checkout = Checkout::new(&local_docker().await?, "studio")?;
    let [ann, bob, eve] = [StateKey::generate(), StateKey::generate(), StateKey::generate()];
    let run = async |key: &secrecy::SecretString, arguments: &[&str]| -> Result<Output, Box<dyn Error>> {
        let mut command = checkout.engine(arguments)?;
        Ok(timeout(Duration::from_secs(30), command.env("PGPASSWORD", PASSWORD).env("ZIRBANA_ROOT_KEY", key.expose_secret()).output()).await??)
    };
    let define = |state: Option<&Value>| checkout.define(&json!({ "environments": [{ "id": "environment:production" }], "state": state }));
    let [production, staging] = [literal!(Name, "production"), literal!(Name, "staging")];
    let web = literal!(Name, "web");
    let files = Files::new(EngineHome::User(checkout.home.path()).path(Location::Directory(Directory::Store)));
    let local = ClaimStore::new(files, &checkout.backend, None);
    for environment in [&production, &staging] {
        let claim = local.open(environment, Scope::everything(), &holder("ann")).await?;
        claim.update(|draft| Ok::<_, StateFailure>(draft.hosts.insert(web.clone(), unique("key")))).await?;
        claim.release().await?;
    }
    let original_hosts = [local.read(&production).await?.hosts, local.read(&staging).await?.hosts];
    let url = format!("postgresql://postgres@127.0.0.1:{}/{database}", server.port);
    let store = json!({ "postgresStore": { "url": url } });
    define(None)?;
    let rejected = timeout(Duration::from_secs(30), checkout.engine(&["apply", "production", "app:absent", "--progress", "json"])?.output()).await??;
    assert!(!rejected.status.success(), "the missing application must fail before moving state");
    let first = rejected.stderr.split(|&byte| byte == b'\n').next().ok_or("no run identity")?;
    let Progress::Run { id, .. } = zirbana::decoding::read::<Progress>(first)? else { return Err(String::from_utf8(rejected.stderr)?.into()) };
    for _ in 0..2 {
        succeeded(run(&ann, &["state", "move", "--to", &store.to_string()]).await?)?;
    }
    assert_matches!(local.read(&production).await, Err(StateFailure::Moved { .. }));

    define(Some(&store))?;
    let readers = [&ann, &bob].into_iter().map(|key| Ok(key.expose_secret().parse::<StateKey>()?.readers().to_string())).collect::<Result<String, StateFailure>>()?;
    fs_err::write(checkout.root.path().join("readers.txt"), readers)?;
    let postgres = Postgres::open(server.login(database)).await?;
    let reader = |key: &secrecy::SecretString| key.expose_secret().parse::<StateKey>().map(|key| ClaimStore::new(postgres.clone(), &checkout.backend, Some(key)));
    let [original, added, excluded] = [reader(&ann)?, reader(&bob)?, reader(&eve)?];
    assert_eq!(original.read(&production).await?.hosts, original_hosts[0], "the original reader retains production after the move");
    assert_matches!(added.read(&production).await, Err(StateFailure::Key(KeyFault::Excluded)));
    succeeded(run(&ann, &["state", "share", "readers.txt"]).await?)?;
    assert_eq!([added.read(&production).await?.hosts, added.read(&staging).await?.hosts], original_hosts, "the new reader gains both environments");
    assert_matches!(excluded.read(&staging).await, Err(StateFailure::Key(KeyFault::Excluded)));
    let operation = async |action: &str| -> Result<RunReport, Box<dyn Error>> {
        let output = run(&bob, &["run", action, &id.to_string(), "production", "--json"]).await?;
        Ok(zirbana::decoding::read(succeeded(output)?.as_bytes())?)
    };
    let before = operation("follow").await?;
    let resumed = operation("resume").await?;
    let after = operation("follow").await?;
    assert!(after.updated_at > before.updated_at && resumed.run.id == id, "resuming after a move advances the same run");
    for report in [before, after] {
        let RunState::Failed { failure } = report.status else { return Err(report.to_string().into()) };
        assert_eq!((failure.run.as_ref().map(|handle| handle.id), failure.class), (Some(id), FailureClass::Refused), "the moved run still refuses the unknown app");
    }

    let inspect = ["state", "inspect", "production", "--json"];
    let shared = succeeded(run(&ann, &inspect).await?)?;
    let source = |name: &str| json!({ "sealedFile": { "file": format!("{name}.age"), "identity": { "file": format!("{name}.identity") } } });
    let seal = |name: &str, values: Value| -> Result<(), Box<dyn Error>> {
        let identity = age::pq::Identity::generate();
        fs_err::write(checkout.home.path().join(format!("{name}.identity")), identity.to_string().expose_secret())?;
        Ok(fs_err::write(checkout.root.path().join(format!("{name}.age")), age::encrypt(&identity.to_public(), &serde_json::to_vec(&values)?)?)?)
    };
    checkout.define(&json!({
        "state": store,
        "apps": [{ "id": "app:web", "source": { "image": { "reference": ServiceEngine::Postgres.image().to_string() } }, "settings": { "message": { "secret": { "name": "APP_MESSAGE" } } } }],
        "secrets": { "application": source("unavailable-app"), "suppliers": source("unavailable-suppliers"), "state": source("unavailable-state") },
        "local": { "secrets": source("app") },
        "environments": [{ "id": "environment:production", "secrets": { "state": source("state") } }]
    }))?;
    let sealed = async |arguments: &[&str]| succeeded(timeout(Duration::from_secs(30), checkout.engine(arguments)?.output()).await??);
    for message in ["first", "rotated"] {
        seal("app", json!({ "APP_MESSAGE": message }))?;
        assert_eq!(sealed(&["exec", "app:web", "--", "printenv", "ZIRBANA_MESSAGE"]).await?, format!("{message}\n"), "the app reads the latest sealed value");
    }
    seal("state", json!({ "PGPASSWORD": PASSWORD, "ZIRBANA_ROOT_KEY": bob.expose_secret() }))?;
    assert_eq!(sealed(&inspect).await?.parse::<Value>()?, shared.parse::<Value>()?, "the second reader sees the same PostgreSQL state without app or supplier access");
    checkout.define(&json!({ "state": store, "secrets": { "state": source("state") }, "environments": [{ "id": "environment:production" }] }))?;
    let plan = "removal.json";
    let access = |key: &secrecy::SecretString| seal("state", json!({ "PGPASSWORD": PASSWORD, "ZIRBANA_ROOT_KEY": key.expose_secret() }));
    access(&ann)?;
    sealed(&["destroy", "production", "--out", plan]).await?;
    access(&eve)?;
    let host = Host {
        root: checkout.root.path().to_owned(),
        secret_root: None,
        sql: None,
        home: checkout.home.path().to_owned(),
        path: std::env::var_os("PATH").unwrap_or_default(),
        engine: Engine::read(ENGINE.into())?,
        started: Timestamp::now(),
    };
    let request: Apply = serde_path_to_error::deserialize(json!({ "plan": plan }))?;
    let refused = Box::pin(invoke(request, &Run::new("apply", host.started), &host)).await;
    assert_matches!(refused, Err((deref!(DeploymentError::Store(StateFailure::Key(KeyFault::Excluded))), None)));
    access(&bob)?;
    sealed(&["apply", "--plan", plan]).await?;

    define(Some(&store))?;
    succeeded(run(&bob, &["state", "move", "--to", "local"]).await?)?;
    define(None)?;
    assert_eq!([local.read(&production).await?.hosts, local.read(&staging).await?.hosts], original_hosts, "returning to local storage restores both environments");
    Ok(())
}
