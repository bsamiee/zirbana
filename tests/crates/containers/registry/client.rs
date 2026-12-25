use core::error::Error;
use core::iter;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::{Path, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use oci_spec::distribution::Reference;
use oci_spec::image::{ConfigBuilder, Descriptor, ImageIndex, MediaType, Platform};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_util::task::AbortOnDropHandle;
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{AuthConfig, Client, Credential, Layout, PinnedImage, RegistryError, sha256};

// --- [FIXTURES] ------------------------------------------------------------------------

type Outcome<T> = Result<T, Box<dyn Error>>;

type Entries = BTreeMap<PathBuf, Vec<u8>>;

struct Peer {
    host: String,
    held: Entries,
    refusal: Option<StatusCode>,
    readers: Mutex<Vec<String>>,
}

async fn token(headers: HeaderMap) -> Json<Value> { Json(json!({ "token": if headers.contains_key(AUTHORIZATION) { "signed" } else { "anonymous" } })) }

async fn answer(State(peer): State<Arc<Peer>>, Path((_, digest)): Path<(String, String)>, headers: HeaderMap) -> Response {
    let Some(reader) = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Bearer ")) else {
        return (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, format!("Bearer realm=\"http://{}/token\",service=\"apps\"", peer.host))]).into_response();
    };
    peer.readers.lock().unwrap_or_else(PoisonError::into_inner).push(reader.to_owned());
    match (peer.refusal.filter(|_| reader == "anonymous"), peer.held.get(&PathBuf::from("blobs").join(digest.replace(':', "/")))) {
        (Some(refusal), _) => refusal.into_response(),
        (None, Some(bytes)) => ([(CONTENT_TYPE, MediaType::ImageManifest.to_string())], bytes.clone()).into_response(),
        (None, None) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn serving(held: Entries, refusal: Option<StatusCode>) -> io::Result<(Arc<Peer>, AbortOnDropHandle<io::Result<()>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = Arc::new(Peer { host: listener.local_addr()?.to_string(), held, refusal, readers: Mutex::default() });
    let content = get(answer);
    let routes = Router::new().route("/token", get(token)).route("/v2/{repository}/manifests/{digest}", content.clone()).route("/v2/{repository}/blobs/{digest}", content);
    let routes = routes.with_state(Arc::clone(&peer));
    Ok((peer, AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await }))))
}

async fn image() -> Outcome<Layout> {
    let labels = (0..16).map(|index| (format!("label.{index}"), index.to_string())).collect::<HashMap<_, _>>();
    let config = ConfigBuilder::default().labels(labels).build()?;
    Ok(Layout::pack([(Kind::Image(Platform::default(), Box::new(config)), |_: &mut Layer<'_>| Ok(()))]).await?)
}

fn entries(layout: &Layout) -> io::Result<Entries> {
    tar::Archive::new(layout.archive()?)
        .entries()?
        .map(|entry| {
            let (mut entry, mut bytes) = (entry?, Vec::new());
            entry.read_to_end(&mut bytes)?;
            Ok((entry.path()?.into_owned(), bytes))
        })
        .collect()
}

fn archived(entries: &Entries) -> io::Result<tempfile::NamedTempFile> {
    let mut archive = tar::Builder::new(tempfile::NamedTempFile::new()?);
    for (path, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len().try_into().map_err(io::Error::other)?);
        archive.append_data(&mut header, path, bytes.as_slice())?;
    }
    archive.into_inner()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::open(None, "anonymous")]
#[case::refused(Some(StatusCode::UNAUTHORIZED), "signed")]
#[case::limited(Some(StatusCode::TOO_MANY_REQUESTS), "signed")]
#[tokio::test]
async fn a_read_is_signed_once_its_registry_refuses_or_limits_an_anonymous_one(#[case] refusal: Option<StatusCode>, #[case] answered: &str) -> Outcome<()> {
    let layout = image().await?;
    let (peer, _serving) = serving(entries(&layout)?, refusal).await?;
    let credentials = AuthConfig { hosts: BTreeMap::from([(peer.host.parse()?, Credential::Password("ann".to_owned(), "sesame".into()))]), ..AuthConfig::default() };
    let reference = Reference::with_digest(peer.host.clone(), "apps".to_owned(), layout.digest().to_string());
    let found = Client::new(credentials).find(&reference).await?;
    let readers = peer.readers.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(found.map(|image| image.digest), Some(layout.digest().clone()));
    assert_eq!((readers.first().map(String::as_str), readers.last().map(String::as_str)), (Some("anonymous"), Some(answered)), "{readers:?}");
    Ok(())
}

#[tokio::test]
async fn content_that_is_not_what_its_digest_names_is_refused_wherever_it_is_read() -> Outcome<()> {
    let layout = image().await?;
    let whole = entries(&layout)?;
    for path in whole.keys().filter(|path| path.starts_with("blobs")) {
        let mut changed = whole.clone();
        changed.entry(path.clone()).and_modify(|bytes| {
            let version = bytes.windows(17).position(|window| window == br#""schemaVersion":2"#).map(|at| at + 16);
            let last = bytes.len() - 1;
            bytes.get_mut(version.unwrap_or(last)).into_iter().for_each(|byte| *byte ^= 1);
        });
        let (peer, _serving) = serving(changed.clone(), None).await?;
        let image = PinnedImage::parse(&format!("{}/apps@{}", peer.host, layout.digest()))?;
        let served = Client::new(AuthConfig::default()).unpack(&image, |_: &Value, files| files.entries()?.try_for_each(|entry| entry.map(drop))).await;
        assert!(served.is_err(), "a registry that answers other bytes for {}", path.display());
        let is_manifest = path.ends_with(layout.digest().digest());
        assert!(!is_manifest || Layout::read(archived(&changed)?).await.is_err(), "an archive with another manifest under {}", layout.digest());
    }
    let short = archived(&whole)?;
    short.as_file().set_len(short.as_file().metadata()?.len() / 2)?;
    assert!(matches!(Layout::read(short).await, Err(RegistryError::Layout { .. } | RegistryError::Io(_))), "an archive cut short");
    Ok(())
}

#[tokio::test]
async fn layouts_of_equal_images_have_one_digest() -> Outcome<()> {
    assert_eq!(image().await?.digest(), image().await?.digest());
    Ok(())
}

#[tokio::test]
async fn an_exported_image_keeps_its_digest_beside_what_refers_to_it() -> Outcome<()> {
    let layout = image().await?;
    let mut exported = entries(&layout)?;
    let listed = exported.get_mut(&PathBuf::from("index.json")).ok_or("a layout without an index")?;
    let mut index = serde_path_to_error::deserialize::<_, ImageIndex>(&mut serde_json::Deserializer::from_slice(listed))?;
    let mut statement = Descriptor::new(MediaType::ImageManifest, 2, sha256(b"{}"));
    statement.set_annotations(Some(HashMap::from([("io.containerd.manifest.subject".to_owned(), layout.digest().to_string())])));
    index.set_manifests(iter::chain(index.manifests().clone(), [statement]).collect());
    *listed = serde_json::to_vec(&index)?;
    assert_eq!(Layout::read(archived(&exported)?).await?.digest(), layout.digest());
    Ok(())
}
