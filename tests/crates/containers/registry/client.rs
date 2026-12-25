use core::assert_matches;
use core::error::Error;
use std::collections::{BTreeMap, HashMap};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::nonpoison::Mutex;

use axum::extract::{Path, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures::TryStreamExt;
use oci_spec::distribution::Reference;
use oci_spec::image::{ConfigBuilder, Digest, MediaType};
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::task::AbortOnDropHandle;
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{AuthConfig, Client, Layout, PinnedImage, RegistryError, platforms, sha256};

// --- [FIXTURES] ------------------------------------------------------------------------

const ANN: &str = "YW5uOm9uZQ==";
const ANN_LATER: &str = "YW5uOnR3bw==";

type Outcome<T> = Result<T, Box<dyn Error>>;

type Entries = BTreeMap<PathBuf, Vec<u8>>;

type Refusal = fn(&str, usize) -> Option<StatusCode>;

struct Peer {
    host: String,
    held: Entries,
    refusal: Mutex<Refusal>,
    readers: Mutex<Vec<String>>,
}

impl Peer {
    fn image(&self, digest: &Digest) -> Result<PinnedImage, RegistryError> { PinnedImage::parse(&format!("{}/apps@{digest}", self.host)) }
}

async fn token(headers: HeaderMap) -> Json<Value> {
    let signed = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Basic "));
    Json(json!({ "token": signed.unwrap_or("anonymous") }))
}

async fn answer(State(peer): State<Arc<Peer>>, Path((_, _, id)): Path<(String, String, String)>, headers: HeaderMap) -> Response {
    let Some(reader) = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Bearer ")) else {
        return (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, format!("Bearer realm=\"http://{}/token\",service=\"apps\"", peer.host))]).into_response();
    };
    let earlier = peer.readers.lock().len();
    peer.readers.lock().push(reader.to_owned());
    let refuses = *peer.refusal.lock();
    match (refuses(reader, earlier), peer.held.get(&address(&id))) {
        (Some(status), _) => status.into_response(),
        (None, Some(bytes)) => ([(CONTENT_TYPE, MediaType::ImageManifest.to_string())], bytes.clone()).into_response(),
        (None, None) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn serving(held: Entries, refusal: Refusal) -> io::Result<(Arc<Peer>, AbortOnDropHandle<io::Result<()>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = Arc::new(Peer { host: listener.local_addr()?.to_string(), held, refusal: Mutex::new(refusal), readers: Mutex::default() });
    let routes = Router::new().route("/token", get(token)).route("/v2/{repository}/{kind}/{id}", get(answer)).with_state(Arc::clone(&peer));
    Ok((peer, AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await }))))
}

fn address(id: &str) -> PathBuf { PathBuf::from("blobs").join(id.replace(':', "/")) }

fn login(host: &str, account: &str) -> String { json!({ "auths": { host: { "auth": account } } }).to_string() }

async fn image(names: &[&str]) -> Outcome<(Digest, Entries)> {
    let labels = (0..16).map(|index| (format!("label.{index}"), index.to_string())).collect::<HashMap<_, _>>();
    let config = ConfigBuilder::default().labels(labels).build()?;
    let kinds = names.iter().filter_map(|name| platforms::parse(name)).map(|platform| (Kind::Image(platform, Box::new(config.clone())), |_: &mut Layer<'_>| Ok(())));
    let layout = Layout::pack(kinds).await?;
    let archive = layout.archive()?.try_collect::<Vec<_>>().await?.concat();
    let mut packed = tar::Archive::new(archive.as_slice());
    let entries = packed.entries()?.map(|entry| {
        let (mut entry, mut bytes) = (entry?, Vec::new());
        entry.read_to_end(&mut bytes)?;
        Ok((entry.path()?.into_owned(), bytes))
    });
    Ok((layout.digest().clone(), entries.collect::<io::Result<_>>()?))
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

async fn pulled(client: &Client, image: &PinnedImage) -> Result<Vec<PathBuf>, RegistryError> {
    let read = client.unpack(image, |_: &Value, files| files.entries()?.map(|entry| Ok(entry?.path()?.into_owned())).collect());
    Ok(read.await?.1)
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ACCESS]

#[rstest]
#[case::open(|_: &str, _: usize| None, &["anonymous"])]
#[case::interrupted_once_for_each_part(|_: &str, earlier: usize| matches!(earlier, 0 | 2 | 3).then_some(StatusCode::BAD_GATEWAY), &["anonymous"])]
#[case::refused(|reader: &str, _: usize| (reader == "anonymous").then_some(StatusCode::UNAUTHORIZED), &["anonymous", ANN])]
#[case::limited(|reader: &str, _: usize| (reader == "anonymous").then_some(StatusCode::TOO_MANY_REQUESTS), &["anonymous", ANN])]
#[tokio::test]
async fn a_pull_outlasts_an_interruption_and_is_signed_only_where_an_anonymous_one_is_turned_away(#[case] refusal: Refusal, #[case] answered: &[&str]) -> Outcome<()> {
    let (digest, held) = image(&["linux/arm64"]).await?;
    let (peer, _serving) = serving(held, refusal).await?;
    let client = Client::new(AuthConfig { document: Some(login(&peer.host, ANN).into()), ..AuthConfig::default() });
    pulled(&client, &peer.image(&digest)?).await?;
    let mut readers = peer.readers.lock().clone();
    readers.dedup();
    assert_eq!(readers, answered);
    Ok(())
}

#[tokio::test]
async fn a_password_that_changed_is_read_again_by_the_client_that_used_the_old_one() -> Outcome<()> {
    let ((digest, held), folder) = (image(&["linux/arm64"]).await?, TempDir::new()?);
    let (peer, _serving) = serving(held, |reader, _| (reader != ANN).then_some(StatusCode::UNAUTHORIZED)).await?;
    let file = folder.path().join("config.json");
    let client = Client::new(AuthConfig { file: Some(file.clone()), ..AuthConfig::default() });
    fs_err::write(&file, login(&peer.host, ANN))?;
    pulled(&client, &peer.image(&digest)?).await?;
    *peer.refusal.lock() = |reader, _| (reader != ANN_LATER).then_some(StatusCode::UNAUTHORIZED);
    fs_err::write(&file, login(&peer.host, ANN_LATER))?;
    pulled(&client, &peer.image(&digest)?).await?;
    Ok(())
}

#[rstest]
#[case::docker_hub("docker.io/library/debian:13", Some("mirror.gcr.io/library/debian"))]
#[case::another_registry("ghcr.io/library/debian:13", None)]
fn a_mirror_is_named_for_the_registry_that_limits_requests_and_by_digest_alone(#[case] image: &str, #[case] mirror: Option<&str>) -> Result<(), RegistryError> {
    let digest = sha256(b"");
    let image = PinnedImage::parse(&format!("{image}@{digest}"))?;
    assert_eq!(image.mirror(), mirror.map(|mirror| format!("{mirror}@{digest}")), "a mirror may hold an older image under the tag");
    Ok(())
}

#[tokio::test]
async fn a_reference_that_cannot_be_read_leaves_the_answers_of_the_others() -> Outcome<()> {
    let (digest, held) = image(&["linux/arm64"]).await?;
    let (open, _open) = serving(held, |_, _| None).await?;
    let (closed, _closed) = serving(Entries::new(), |_, _| Some(StatusCode::UNAUTHORIZED)).await?;
    let stated = [format!("{}/apps@{digest}", open.host), format!("{}/apps:absent", open.host), format!("{}/apps:current", closed.host), "registry.invalid/apps:current".to_owned()];
    let references = stated.iter().map(|image| image.parse()).collect::<Result<Vec<Reference>, _>>()?;
    let answers = Client::new(AuthConfig::default()).resolve_all(&references).await;
    let answers = references.iter().filter_map(|reference| answers.get(reference)).collect::<Vec<_>>();
    assert_matches!(
        answers.as_slice(),
        [Ok((found, _)), Err(absent), Err(RegistryError::Unauthorized { host, .. }), Err(RegistryError::Request { reference: unreachable, .. })]
            if found.digest == digest && absent.status() == Some(StatusCode::NOT_FOUND) && host.to_string() == closed.host && unreachable.starts_with("registry.invalid/"),
        "{answers:?}"
    );
    Ok(())
}

// --- [CONTENT]

#[tokio::test]
async fn content_that_is_not_what_its_digest_names_is_refused_wherever_it_is_read() -> Outcome<()> {
    const GZIP_SYSTEM: usize = 9;
    let (digest, whole) = image(&["linux/arm64"]).await?;
    for (path, bytes) in &whole {
        let is_layer = bytes.starts_with(&[0x1F, 0x8B]);
        let still_decodes = if is_layer { GZIP_SYSTEM } else { bytes.iter().rposition(u8::is_ascii_digit).unwrap_or_default() };
        let mut changed = whole.clone();
        changed.get_mut(path).and_then(|held| held.get_mut(still_decodes)).into_iter().for_each(|byte| *byte ^= 1);
        let (peer, _serving) = serving(changed.clone(), |_, _| None).await?;
        let served = pulled(&Client::new(AuthConfig::default()), &peer.image(&digest)?).await;
        assert_eq!(served.is_err(), path.starts_with("blobs"), "a registry with another byte in {}", path.display());
        let sent = async { Layout::read(archived(&changed)?).await?.archive()?.try_for_each(async |_| Ok(())).await };
        assert_eq!(sent.await.is_err(), path.starts_with("blobs"), "an archive with another byte in {} that is read and sent", path.display());
    }
    let short = archived(&whole)?;
    short.as_file().set_len(short.as_file().metadata()?.len() / 2)?;
    assert_matches!(Layout::read(short).await, Err(RegistryError::Layout { .. } | RegistryError::Io(_)), "an archive cut short");
    Ok(())
}

#[tokio::test]
async fn equal_images_have_one_digest_in_any_order_and_two_of_one_platform_are_refused() -> Outcome<()> {
    assert_eq!(image(&["linux/amd64", "linux/arm64"]).await?.0, image(&["linux/arm64", "linux/amd64"]).await?.0);
    let repeated = image(&["linux/arm64", "linux/arm64/v8"]).await.map_err(<dyn Error>::downcast::<RegistryError>);
    assert!(matches!(&repeated, Err(Ok(refused)) if matches!(**refused, RegistryError::Platform { .. })), "{repeated:?}");
    Ok(())
}

#[tokio::test]
async fn an_archive_names_its_image_by_digest_alone_beside_what_refers_to_it() -> Outcome<()> {
    let (digest, mut exported) = image(&["linux/arm64"]).await?;
    let size = exported.get(&address(digest.as_ref())).map(Vec::len);
    let entry = json!({ "mediaType": MediaType::ImageManifest, "digest": digest, "size": size, "data": "e30=" });
    let statement = json!({ "mediaType": MediaType::ImageManifest, "digest": sha256(b"{}"), "size": 2, "annotations": { "io.containerd.manifest.subject": digest } });
    exported.insert("index.json".into(), json!({ "schemaVersion": 2, "manifests": [entry, statement] }).to_string().into_bytes());
    assert_eq!(Layout::read(archived(&exported)?).await?.digest(), &digest);
    Ok(())
}

#[test]
fn an_image_without_a_digest_that_can_be_verified_is_not_pinned() {
    for image in ["ghcr.io/apps:stable".to_owned(), format!("ghcr.io/apps@sha512:{}", "a".repeat(128))] {
        assert_matches!(PinnedImage::parse(&image), Err(RegistryError::Digest { .. }), "{image}");
    }
}
