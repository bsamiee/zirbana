use core::error::Error;
use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_TYPE, LOCATION, WWW_AUTHENTICATE};
use axum::response::IntoResponse;
use axum::routing::{any, get};
use hmac_sha256::Hash;
use oci_spec::distribution::Reference;
use oci_spec::image::{ConfigBuilder, Descriptor, ImageIndex, MediaType, Platform};
use tokio::net::TcpListener;
use tokio::task::JoinSet;
use tokio::time::sleep;
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{AuthConfig, Client, Layout, PinnedImage, RegistryError, sha256};

// --- [FIXTURES] ------------------------------------------------------------------------

#[derive(Default)]
struct Manifests {
    held: Mutex<BTreeMap<String, Bytes>>,
    is_claimed: AtomicBool,
}

async fn read(State(manifests): State<Arc<Manifests>>, Path((_, id)): Path<(String, String)>) -> impl IntoResponse {
    let found = manifests.held.lock().unwrap_or_else(PoisonError::into_inner).get(&id).cloned();
    found.map(|bytes| ([(CONTENT_TYPE, MediaType::ImageManifest.to_string())], bytes)).ok_or(StatusCode::NOT_FOUND)
}

async fn write(State(manifests): State<Arc<Manifests>>, Path((_, id)): Path<(String, String)>, bytes: Bytes) -> impl IntoResponse {
    if id == "shared" && manifests.is_claimed.swap(true, Ordering::Relaxed) {
        sleep(Duration::from_millis(600)).await;
    }
    let (location, digest) = (format!("/v2/apps/manifests/{id}"), sha256(Hash::hash(&bytes)).to_string());
    manifests.held.lock().unwrap_or_else(PoisonError::into_inner).extend([(id, bytes.clone()), (digest, bytes)]);
    (StatusCode::CREATED, [(LOCATION, location)])
}

async fn serving(routes: Router, servers: &mut JoinSet<std::io::Result<()>>) -> std::io::Result<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let host = listener.local_addr()?.to_string();
    servers.spawn(async move { axum::serve(listener, routes).await });
    Ok(host)
}

fn named(host: &str, tag: &str) -> Reference { Reference::with_tag(host.to_owned(), "apps".to_owned(), tag.to_owned()) }

async fn artifact(client: &Client, target: &Reference, content: &str) -> Result<PinnedImage, RegistryError> {
    let kind = Kind::Artifact(MediaType::from("application/x.test+json"), format!("\"{content}\"").into_bytes());
    client.publish(&Layout::pack([(kind, |_: &mut Layer<'_>| Ok(()))]).await?, target).await
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn writers_that_claim_one_tag_together_agree_on_what_it_names() -> Result<(), Box<dyn Error>> {
    let mut servers = JoinSet::new();
    let routes = Router::new()
        .route("/v2/", get(StatusCode::OK))
        .route("/v2/{repository}/blobs/{digest}", any(StatusCode::OK))
        .route("/v2/{repository}/manifests/{id}", get(read).put(write))
        .with_state(Arc::<Manifests>::default());
    let host = serving(routes, &mut servers).await?;
    let (one, other, shared) = (Client::new(AuthConfig::default()), Client::new(AuthConfig::default()), named(&host, "shared"));
    let (first, second) = (artifact(&one, &named(&host, "first"), "9").await?, artifact(&other, &named(&host, "second"), "10").await?);
    let (claimed, contested) = tokio::join!(one.claim(&first, &shared), other.claim(&second, &shared));
    let (claimed, contested) = (claimed?.digest, contested?.digest);
    assert_eq!(claimed, contested, "both writers of {shared}");
    assert_eq!(one.claim(&first, &shared).await?.digest, claimed, "a later writer of {shared} keeps what it names");
    Ok(())
}

#[tokio::test]
async fn layouts_of_equal_images_have_one_digest() -> Result<(), Box<dyn Error>> {
    let pack = async || {
        let labels = (0..16).map(|index| (format!("label.{index}"), index.to_string())).collect::<HashMap<_, _>>();
        let config = ConfigBuilder::default().labels(labels).build()?;
        let layout = Layout::pack([(Kind::Image(Platform::default(), Box::new(config)), |_: &mut Layer<'_>| Ok(()))]).await?;
        Ok::<_, Box<dyn Error>>(layout.digest().clone())
    };
    assert_eq!(pack().await?, pack().await?, "digest of one image packed again");
    Ok(())
}

#[tokio::test]
async fn an_exported_image_keeps_its_digest_beside_what_refers_to_it() -> Result<(), Box<dyn Error>> {
    let image = Layout::pack([(Kind::Image(Platform::default(), Box::default()), |_: &mut Layer<'_>| Ok(()))]).await?;
    let mut exported = tar::Builder::new(tempfile::NamedTempFile::new()?);
    for entry in tar::Archive::new(image.archive()?).entries()? {
        let mut entry = entry?;
        let (path, mut bytes) = (entry.path()?.into_owned(), Vec::new());
        entry.read_to_end(&mut bytes)?;
        if path.as_os_str() == "index.json" {
            let mut index = serde_path_to_error::deserialize::<_, ImageIndex>(&mut serde_json::Deserializer::from_slice(&bytes))?;
            let mut listed = index.manifests().clone();
            let mut statement = Descriptor::new(MediaType::ImageManifest, 2, sha256(Hash::hash(b"{}")));
            statement.set_annotations(Some(HashMap::from([("io.containerd.manifest.subject".to_owned(), image.digest().to_string())])));
            listed.push(statement);
            index.set_manifests(listed);
            bytes = serde_json::to_vec(&index)?;
        }
        let mut header = entry.header().clone();
        header.set_size(u64::try_from(bytes.len())?);
        exported.append_data(&mut header, path, bytes.as_slice())?;
    }
    assert_eq!(Layout::read(exported.into_inner()?).await?.digest(), image.digest(), "root of the exported archive");
    Ok(())
}

#[tokio::test]
async fn a_write_without_a_credential_names_its_registry_and_the_sign_in() -> Result<(), Box<dyn Error>> {
    let mut servers = JoinSet::new();
    let host = serving(Router::new().fallback((StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, "Basic realm=\"apps\"")])), &mut servers).await?;
    let refused = artifact(&Client::new(AuthConfig::default()), &named(&host, "release"), "private").await.err().ok_or("the registry accepted an anonymous write")?;
    assert!(matches!(&refused, RegistryError::Unauthorized { host: named, .. } if named.to_string() == host), "{refused:?}");
    let expected = format!("Run `docker login {host}` or state its credential in `DOCKER_AUTH_CONFIG`");
    assert!(refused.to_string().ends_with(&expected), "{refused}");
    Ok(())
}
