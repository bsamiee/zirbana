use core::{assert_matches, error::Error, net::SocketAddr};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{self, Read};
use std::{path::PathBuf, sync::Arc, sync::nonpoison::Mutex};

use axum::extract::{Path, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, serve::Listener};
use futures::future::BoxFuture;
use futures::{FutureExt, TryStreamExt};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, ConfigBuilder, Digest, MediaType, Os, Platform};
use rcgen::generate_simple_self_signed;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig, rustls::crypto::aws_lc_rs, rustls::pki_types::PrivateKeyDer, server::TlsStream};
use tokio_util::task::AbortOnDropHandle;
use zirbana_registry::credentials::CredentialError;
use zirbana_registry::layout::{Kind, Layer};
use zirbana_registry::{AuthConfig, Client, Connection, Credential, Credentials, Host, Layout, PinnedImage, RegistryError, platforms, sha256};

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
    fn image(&self, digest: &Digest) -> Result<PinnedImage, RegistryError> { format!("{}/apps@{digest}", self.host).parse() }
}

#[derive(Debug)]
struct Unreadable;

impl Credentials for Unreadable {
    fn find<'lookup>(&'lookup self, host: &'lookup Host) -> BoxFuture<'lookup, Result<Option<Credential>, CredentialError>> {
        async { Err(CredentialError::Provider { host: host.clone(), source: Arc::new(io::Error::other("the store is closed")) }) }.boxed()
    }
}

#[derive(Debug)]
struct Issued(Mutex<Vec<&'static str>>);

impl Credentials for Issued {
    fn find<'lookup>(&'lookup self, _: &'lookup Host) -> BoxFuture<'lookup, Result<Option<Credential>, CredentialError>> {
        async { Ok(self.0.lock().pop().map(|password| Credential::Password("ann".to_owned(), password.into()))) }.boxed()
    }
}

struct Encrypted {
    listener: TcpListener,
    acceptor: TlsAcceptor,
}

impl Listener for Encrypted {
    type Addr = SocketAddr;
    type Io = TlsStream<TcpStream>;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (socket, caller) = Listener::accept(&mut self.listener).await;
            if let Ok(stream) = self.acceptor.accept(socket).await {
                return (stream, caller);
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> { self.listener.local_addr() }
}

async fn token(headers: HeaderMap) -> Json<Value> {
    let signed = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Basic "));
    Json(json!({ "token": signed.unwrap_or("anonymous") }))
}

async fn answer(State(peer): State<Arc<Peer>>, Path((_, _, id)): Path<(String, String, String)>, method: Method, headers: HeaderMap) -> Response {
    let Some(reader) = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Bearer ")) else {
        return (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, format!("Bearer realm=\"http://{}/token\",service=\"apps\"", peer.host))]).into_response();
    };
    let earlier = {
        let mut readers = peer.readers.lock();
        let count = readers.len();
        readers.push(reader.to_owned());
        count
    };
    let refuses = *peer.refusal.lock();
    match (refuses(reader, earlier), peer.held.get(&blob_path(&id))) {
        (Some(status), _) => status.into_response(),
        (None, None) if method == Method::PUT => (StatusCode::CREATED, [(LOCATION, id)]).into_response(),
        (None, Some(bytes)) => ([(CONTENT_TYPE, MediaType::ImageManifest.to_string())], bytes.clone()).into_response(),
        (None, None) => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn serving(held: Entries, refusal: Refusal) -> io::Result<(Arc<Peer>, AbortOnDropHandle<io::Result<()>>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let peer = Arc::new(Peer { host: listener.local_addr()?.to_string(), held, refusal: Mutex::new(refusal), readers: Mutex::default() });
    let routes = Router::new().route("/token", get(token)).route("/v2/{repository}/{kind}/{id}", get(answer).put(answer)).with_state(Arc::clone(&peer));
    Ok((peer, AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await }))))
}

fn blob_path(id: &str) -> PathBuf { PathBuf::from("blobs").join(id.replace(':', "/")) }

fn login(host: &str, account: &str) -> String { json!({ "auths": { host: { "auth": account } } }).to_string() }

async fn image(names: &[&str]) -> Outcome<(Digest, Entries)> { packed(names.iter().filter_map(|name| platforms::parse(name))).await }

async fn packed(platforms: impl IntoIterator<Item = Platform>) -> Outcome<(Digest, Entries)> {
    let labels = (0..16).map(|index| (format!("label.{index}"), index.to_string())).collect::<HashMap<_, _>>();
    let config = ConfigBuilder::default().labels(labels).build()?;
    let kinds = platforms.into_iter().map(|platform| (Kind::Image(platform, Box::new(config.clone())), |_: &mut Layer<'_>| Ok(())));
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
async fn pull_retries_interruptions_and_authenticates_after_anonymous_refusal(#[case] refusal: Refusal, #[case] answered: &[&str]) -> Outcome<()> {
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
async fn rate_limited_pull_reports_an_unreadable_login() -> Outcome<()> {
    let (peer, _serving) = serving(Entries::new(), |_, _| Some(StatusCode::TOO_MANY_REQUESTS)).await?;
    let client = Client::new(AuthConfig { document: Some(login(&peer.host, "!").into()), ..AuthConfig::default() });
    let host = peer.host.parse::<Host>()?;
    assert_matches!(pulled(&client, &peer.image(&sha256(b""))?).await, Err(RegistryError::Credential(CredentialError::DockerConfig { host: named, .. })) if named == host);
    Ok(())
}

#[rstest]
#[case::open(|_: &str, _: usize| None, false)]
#[case::refused(|_: &str, _: usize| Some(StatusCode::UNAUTHORIZED), true)]
#[tokio::test]
async fn a_closed_store_of_logins_fails_the_images_that_need_one_alone(#[case] refusal: Refusal, #[case] needs_login: bool) -> Outcome<()> {
    let (digest, held) = image(&["linux/arm64"]).await?;
    let (peer, _serving) = serving(held, refusal).await?;
    let read = pulled(&Client::new(Unreadable), &peer.image(&digest)?).await;
    assert_eq!(matches!(read, Err(RegistryError::Credential(CredentialError::Provider { .. }))), needs_login, "{read:?}");
    assert_eq!(read.is_ok(), !needs_login, "{read:?}");
    Ok(())
}

#[tokio::test]
async fn pull_reloads_a_changed_password_after_refusal() -> Outcome<()> {
    let ((digest, held), folder) = (image(&["linux/arm64"]).await?, TempDir::new()?);
    let (peer, _serving) = serving(held, |reader, _| (reader != ANN).then_some(StatusCode::UNAUTHORIZED)).await?;
    let file = folder.path().join("config.json");
    let client = Client::new(AuthConfig { file: Some(file.clone()), ..AuthConfig::default() });
    let image = peer.image(&digest)?;
    assert_matches!(pulled(&client, &image).await, Err(RegistryError::Unauthorized { .. }));
    fs_err::write(&file, login(&peer.host, ANN))?;
    let older = PinnedImage { credential: Some(Credential::Password("ann".into(), "two".into())), ..image.clone() };
    pulled(&client, &older).await?;
    *peer.refusal.lock() = |reader, _| (reader != ANN_LATER).then_some(StatusCode::UNAUTHORIZED);
    fs_err::write(&file, login(&peer.host, ANN_LATER))?;
    pulled(&client, &image).await?;
    Ok(())
}

#[rstest]
#[case::before_the_first_answer(|reader: &str, _: usize| matches!(reader, "anonymous" | ANN).then_some(StatusCode::UNAUTHORIZED))]
#[case::between_two_requests(|reader: &str, earlier: usize| (reader == "anonymous" || (reader == ANN && earlier > 1)).then_some(StatusCode::UNAUTHORIZED))]
#[tokio::test]
async fn a_login_that_ends_is_looked_up_again(#[case] refusal: Refusal, #[values(true, false)] writes: bool) -> Outcome<()> {
    let (digest, held) = image(&["linux/arm64"]).await?;
    let (peer, _serving) = serving(held, refusal).await?;
    let (client, image) = (Client::new(Issued(Mutex::new(vec!["two", "one"]))), peer.image(&digest)?);
    if writes { client.join(&format!("{}/apps", peer.host).parse()?, &[digest]).await.map(drop) } else { pulled(&client, &image).await.map(drop) }?;
    assert_eq!(peer.readers.lock().last().map(String::as_str), Some(ANN_LATER));
    Ok(())
}

#[rstest]
#[case::unknown_manifest(json!([{ "code": "MANIFEST_UNKNOWN" }]), true)]
#[case::unknown_repository(json!([{ "code": "NAME_UNKNOWN" }]), true)]
#[case::denied(json!([{ "code": "DENIED" }]), false)]
#[case::no_reason(json!([]), false)]
#[tokio::test]
async fn a_tag_is_free_only_when_the_registry_says_that_nothing_has_its_name(#[case] errors: Value, #[case] is_free: bool) -> Outcome<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let tag = format!("{}/apps:current", listener.local_addr()?).parse::<Reference>()?;
    let routes = Router::new().route("/v2/apps/manifests/current", get(async move || (StatusCode::NOT_FOUND, Json(json!({ "errors": errors })))));
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await }));
    let found = Client::new(AuthConfig::default()).find(&tag).await;
    assert_eq!(found.as_ref().is_ok_and(Option::is_none), is_free, "{found:?}");
    Ok(())
}

#[tokio::test]
async fn an_image_named_by_digest_is_read_once_and_keeps_the_login_that_read_it() -> Outcome<()> {
    let (digest, held) = image(&["linux/arm64"]).await?;
    let (peer, _serving) = serving(held, |reader, _| (reader == "anonymous").then_some(StatusCode::UNAUTHORIZED)).await?;
    let client = Client::new(AuthConfig { document: Some(login(&peer.host, ANN).into()), ..AuthConfig::default() });
    let reference = peer.image(&digest)?.reference;
    let first = client.resolve(&reference).await?;
    let requests = peer.readers.lock().len();
    assert_eq!((client.resolve(&reference).await?, peer.readers.lock().len()), (first.clone(), requests), "the second time");
    assert_eq!(first.0.credential, Some(Credential::Password("ann".to_owned(), "one".into())));
    Ok(())
}

#[rstest]
#[case::docker_hub("docker.io/library/debian:13", Some("mirror.gcr.io/library/debian"))]
#[case::another_registry("ghcr.io/library/debian:13", None)]
fn a_mirror_is_named_for_the_registry_that_limits_requests_and_by_digest_alone(#[case] image: &str, #[case] mirror: Option<&str>) -> Result<(), RegistryError> {
    let digest = sha256(b"");
    let image = format!("{image}@{digest}").parse::<PinnedImage>()?;
    assert_eq!(image.mirror().as_ref().map(Reference::whole), mirror.map(|mirror| format!("{mirror}@{digest}")), "a mirror may hold an older image under the tag");
    Ok(())
}

#[tokio::test]
async fn an_unread_reference_tells_an_absent_image_a_missing_login_and_an_unreachable_registry_apart() -> Outcome<()> {
    let (open, _open) = serving(Entries::new(), |_, _| None).await?;
    let (closed, _closed) = serving(Entries::new(), |_, _| Some(StatusCode::UNAUTHORIZED)).await?;
    let client = Client::new(AuthConfig::default());
    let resolved = async |host: &str| Outcome::Ok(client.resolve(&format!("{host}/apps:current").parse()?).await);
    assert_matches!(resolved(&open.host).await?, Err(absent) if absent.refusal() == Some(zirbana_registry::Refusal::MissingManifest));
    assert_matches!(resolved(&closed.host).await?, Err(RegistryError::Unauthorized { host, .. }) if host.to_string() == closed.host);
    assert_matches!(resolved("registry.invalid").await?, Err(RegistryError::Request { reference, .. }) if reference.starts_with("registry.invalid/"));
    Ok(())
}

#[rstest]
#[case::http_as_stated("0.0.0.0", false, |_| Some(Connection::Http), true)]
#[case::http_unstated("0.0.0.0", false, |_| None, false)]
#[case::http_unstated_on_ipv6_loopback("[::1]", false, |_| None, true)]
#[case::certificate_of_the_stated_authority("0.0.0.0", true, |own| Some(Connection::Authority(own)), true)]
#[case::certificate_of_an_unstated_authority("0.0.0.0", true, |_| None, false)]
#[case::certificate_where_http_is_stated("0.0.0.0", true, |_| Some(Connection::Http), false)]
#[tokio::test]
async fn a_registry_answers_over_the_connection_stated_for_it_or_over_http_on_loopback(
    #[case] address: &str,
    #[case] is_encrypted: bool,
    #[case] stated: fn(String) -> Option<Connection>,
    #[case] answers: bool,
) -> Outcome<()> {
    let (digest, held) = image(&["linux/arm64"]).await?;
    let blob = async move |Path((_, id)): Path<(String, String)>| ([(CONTENT_TYPE, MediaType::ImageManifest.to_string())], held.get(&blob_path(&id)).cloned().unwrap_or_default());
    let routes = Router::new().route("/v2/", get(async || StatusCode::OK)).route("/v2/apps/{kind}/{id}", get(blob));
    let (listener, own) = (TcpListener::bind(format!("{address}:0")).await?, generate_simple_self_signed([address.to_owned()])?);
    let host = format!("{address}:{}", listener.local_addr()?.port());
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
    let config = config.with_single_cert(vec![own.cert.der().clone()], PrivateKeyDer::try_from(own.signing_key.serialize_der())?)?;
    let encrypted = Encrypted { listener, acceptor: TlsAcceptor::from(Arc::new(config)) };
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { if is_encrypted { axum::serve(encrypted, routes).await } else { axum::serve(encrypted.listener, routes).await } }));
    let connections = stated(own.cert.pem()).map(|connection| Ok::<_, Box<dyn Error>>((host.parse()?, connection))).transpose()?;
    let client = Client::new(AuthConfig::default()).with_connections(connections.into_iter().collect());
    let served = pulled(&client, &PinnedImage::new(&Reference::with_digest(host, "apps".to_owned(), digest.to_string()), digest, None)).await;
    let refusal = served.as_ref().err().and_then(RegistryError::refusal);
    assert_eq!((served.is_ok(), refusal), (answers, (!answers).then_some(zirbana_registry::Refusal::Rejected)), "{served:?}");
    Ok(())
}

#[tokio::test]
async fn a_registry_over_http_can_name_a_token_service_at_another_address() -> Outcome<()> {
    let (registry, token_service) = (TcpListener::bind("127.0.0.1:0").await?, TcpListener::bind("127.0.0.1:0").await?);
    let tag = format!("{}/apps:current", registry.local_addr()?).parse::<Reference>()?;
    let challenge = format!("Bearer realm=\"https://{}/token\",service=\"apps\"", token_service.local_addr()?);
    let routes = Router::new().fallback(async move || (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, challenge)]));
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(registry, routes).await }));
    let client = Client::new(AuthConfig::default());
    tokio::select! {
        asked = token_service.accept() => Ok(asked.map(drop)?),
        answered = client.find(&tag) => Err(format!("{answered:?} before the token service was asked").into()),
    }
}

// --- [CONTENT]

#[tokio::test]
async fn reads_reject_content_with_an_incorrect_digest() -> Outcome<()> {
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
async fn image_indexes_sort_platforms_and_reject_duplicate_variants() -> Outcome<()> {
    assert_eq!(image(&["linux/amd64", "linux/arm64"]).await?.0, image(&["linux/arm64", "linux/amd64"]).await?.0);
    let repeated = image(&["linux/arm64", "linux/arm64/v8"]).await.map_err(<dyn Error>::downcast::<RegistryError>);
    assert!(matches!(&repeated, Err(Ok(refused)) if matches!(**refused, RegistryError::DuplicatePlatform { .. })), "{repeated:?}");
    let versions = ["10.0.20348.2700", "10.0.26100.1742"].map(|version| Some(version.to_owned()));
    let windows = versions.clone().map(|version| {
        let mut platform = platforms::new(Os::Windows, Arch::Amd64, None);
        platform.set_os_version(version);
        platform
    });
    let (digest, entries) = packed(windows).await?;
    let listed = entries.get(&blob_path(digest.as_ref())).map(|index| (PathBuf::from("index.json"), index.clone()));
    let flat = entries.clone().into_iter().chain(listed).collect::<Entries>();
    for (archive, form) in [(&entries, "one image"), (&flat, "a list of images")] {
        let read = Layout::read(archived(archive)?).await?;
        let found = read.variants().iter().map(|held| held.platform.os_version().clone()).collect::<BTreeSet<_>>();
        assert_eq!(found, BTreeSet::from(versions.clone()), "one architecture of Windows in two versions, in an archive of {form}");
    }
    assert!(entries.values().any(|bytes| bytes.windows(12).any(|key| key == br#""os.version""#)), "the index spells the key as the image specification does");
    Ok(())
}

#[tokio::test]
async fn an_archive_names_its_image_by_digest_alone_beside_what_refers_to_it() -> Outcome<()> {
    let (digest, mut exported) = image(&["linux/arm64"]).await?;
    let size = exported.get(&blob_path(digest.as_ref())).map(Vec::len);
    let entry = json!({ "mediaType": MediaType::ImageManifest, "digest": digest, "size": size, "data": "e30=" });
    let statement = json!({ "mediaType": MediaType::ImageManifest, "digest": sha256(b"{}"), "size": 2, "annotations": { "io.containerd.manifest.subject": digest } });
    exported.insert("index.json".into(), json!({ "schemaVersion": 2, "manifests": [entry, statement] }).to_string().into_bytes());
    assert_eq!(Layout::read(archived(&exported)?).await?.digest(), &digest);
    Ok(())
}

#[test]
fn an_image_without_a_digest_that_can_be_verified_is_not_pinned() {
    for image in ["ghcr.io/apps:stable".to_owned(), format!("ghcr.io/apps@sha512:{}", "a".repeat(128))] {
        assert_matches!(image.parse::<PinnedImage>(), Err(RegistryError::Digest { .. }), "{image}");
    }
}
