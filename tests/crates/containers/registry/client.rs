use core::sync::atomic::{AtomicBool, Ordering};
use core::{assert_matches, error::Error, net::SocketAddr, time::Duration};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, ErrorKind, Read};
use std::{path::PathBuf, sync::Arc, sync::nonpoison::Mutex};

use axum::extract::{Path, State};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, LOCATION, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::get, serve::Listener};
use futures::future::BoxFuture;
use futures::{FutureExt, TryStreamExt};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, ConfigBuilder, Digest, MediaType, Os, Platform};
use rcgen::{CertifiedKey, KeyPair, generate_simple_self_signed};
use rstest::rstest;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig, rustls::crypto::aws_lc_rs, rustls::pki_types::PrivateKeyDer, server::TlsStream};
use tokio_util::task::AbortOnDropHandle;
use zirbana_registry::credentials::CredentialError;
use zirbana_registry::layout::Layer;
use zirbana_registry::{AuthConfig, Client, Connection, Credential, Credentials, Host, Layout, PinnedImage, RegistryError, platforms, sha256};

// --- [FIXTURES] ------------------------------------------------------------------------

const ANN: &str = "YW5uOm9uZQ==";
const ANN_LATER: &str = "YW5uOnR3bw==";

type Outcome<T> = Result<T, Box<dyn Error>>;

type Entries = BTreeMap<PathBuf, Vec<u8>>;

type Refusal = fn(&str, usize) -> Option<StatusCode>;

struct Peer {
    host: String,
    token_service: String,
    held: Entries,
    refusal: Mutex<Refusal>,
    readers: Mutex<Vec<String>>,
}

impl Peer {
    fn tokens<S: Clone + Send + Sync + 'static>() -> Router<S> { Router::new().route("/token", get(token)) }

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

impl Encrypted {
    fn new(listener: TcpListener, own: &CertifiedKey<KeyPair>) -> Outcome<Self> {
        let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
        let config = config.with_single_cert(vec![own.cert.der().clone()], PrivateKeyDer::try_from(own.signing_key.serialize_der())?)?;
        Ok(Self { listener, acceptor: TlsAcceptor::from(Arc::new(config)) })
    }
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
        return (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, format!("Bearer realm=\"http://{}/token\",service=\"apps\"", peer.token_service))]).into_response();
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
    let host = listener.local_addr()?.to_string();
    Ok(signing_at(listener, Peer { host: host.clone(), token_service: host, held, refusal: Mutex::new(refusal), readers: Mutex::default() }))
}

fn signing_at(listener: TcpListener, peer: Peer) -> (Arc<Peer>, AbortOnDropHandle<io::Result<()>>) {
    let peer = Arc::new(peer);
    let routes = Peer::tokens().route("/v2/{repository}/{kind}/{id}", get(answer).put(answer)).with_state(Arc::clone(&peer));
    (peer, AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await })))
}

fn blob_path(id: &str) -> PathBuf { PathBuf::from("blobs").join(id.replace(':', "/")) }

fn login(host: &str, account: &str) -> String { json!({ "auths": { host: { "auth": account } } }).to_string() }

async fn image(names: &[&str]) -> Outcome<(Digest, Entries)> { packed(names.iter().filter_map(|name| platforms::parse(name))).await }

async fn packed(platforms: impl IntoIterator<Item = Platform>) -> Outcome<(Digest, Entries)> {
    let labels = (0..16).map(|index| (format!("label.{index}"), index.to_string())).collect::<HashMap<_, _>>();
    let config = ConfigBuilder::default().labels(labels).build()?;
    let layout = Layout::pack(platforms.into_iter().map(|platform| (platform, config.clone(), |_: &mut Layer<'_>| Ok(())))).await?;
    let archive = layout.archive()?.try_collect::<Vec<_>>().await?.concat();
    let mut packed = tar::Archive::new(archive.as_slice());
    let entries = packed.entries()?.map(|entry| {
        let (mut entry, mut bytes) = (entry?, Vec::new());
        entry.read_to_end(&mut bytes)?;
        Ok((entry.path()?.into_owned(), bytes))
    });
    Ok((layout.digest().clone(), entries.collect::<io::Result<_>>()?))
}

fn archived(entries: &Entries) -> io::Result<Vec<u8>> {
    let mut archive = tar::Builder::new(Vec::new());
    for (path, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len().try_into().map_err(io::Error::other)?);
        archive.append_data(&mut header, path, bytes.as_slice())?;
    }
    archive.into_inner()
}

async fn pulled(client: &Client, image: &PinnedImage) -> Result<Vec<PathBuf>, RegistryError> {
    let read = client.unpack(image, |_: &Value, mut layers| {
        layers.iter_mut().map(|files| files.entries()?.map(|entry| Ok(entry?.path()?.into_owned())).collect::<io::Result<Vec<_>>>()).collect::<io::Result<Vec<_>>>()
    });
    Ok(read.await?.1.concat())
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [ACCESS]

#[rstest]
#[case::interrupted_once_for_each_part(|_: &str, earlier: usize| matches!(earlier, 0 | 2 | 3).then_some(StatusCode::BAD_GATEWAY), &["anonymous"])]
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
    if writes { client.join(&format!("{}/apps", peer.host).parse()?, &[digest], BTreeMap::new()).await.map(drop) } else { pulled(&client, &image).await.map(drop) }?;
    assert_eq!(peer.readers.lock().last().map(String::as_str), Some(ANN_LATER));
    Ok(())
}

#[rstest]
#[case::unknown_repository(json!([{ "code": "NAME_UNKNOWN" }]), Ok(false))]
#[case::denied(json!([{ "code": "DENIED" }]), Err(ErrorKind::Other))]
#[tokio::test]
async fn a_tag_is_free_only_when_the_registry_says_that_nothing_has_its_name(#[case] errors: Value, #[case] expected: Result<bool, ErrorKind>) -> Outcome<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let tag = format!("{}/apps:current", listener.local_addr()?).parse::<Reference>()?;
    let routes = Router::new().route("/v2/apps/manifests/current", get(async move || (StatusCode::NOT_FOUND, Json(json!({ "errors": errors })))));
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await }));
    let found = Client::new(AuthConfig::default()).find(&tag).await;
    assert_eq!(found.as_ref().map(Option::is_some).map_err(RegistryError::kind), expected, "{found:?}");
    Ok(())
}

#[rstest]
#[case::public(|_: &str, _: usize| None, None)]
#[case::private(|reader: &str, _: usize| (reader == "anonymous").then_some(StatusCode::FORBIDDEN), Some("one"))]
#[tokio::test]
async fn an_engine_is_told_the_login_its_registry_asks_for(#[case] refusal: Refusal, #[case] expected: Option<&str>) -> Outcome<()> {
    let (digest, held) = image(&["linux/arm64"]).await?;
    let (peer, _serving) = serving(held, refusal).await?;
    let client = Client::new(AuthConfig { document: Some(login(&peer.host, ANN).into()), ..AuthConfig::default() });
    let login = client.login(&peer.image(&digest)?).await?;
    let password = login.as_ref().map(|login| match login {
        Credential::Password(_, password) | Credential::Identity(password) => password.expose_secret(),
    });
    assert_eq!(password, expected);
    Ok(())
}

#[tokio::test]
async fn a_login_without_rights_is_told_apart_from_a_missing_one() -> Outcome<()> {
    let (peer, _serving) = serving(Entries::new(), |_, _| Some(StatusCode::FORBIDDEN)).await?;
    let image = peer.image(&sha256(b""))?;
    let known = Client::new(AuthConfig { document: Some(login(&peer.host, ANN).into()), ..AuthConfig::default() });
    assert_matches!(pulled(&known, &image).await, Err(refused @ RegistryError::Request { .. }) if refused.kind() == ErrorKind::PermissionDenied);
    assert_matches!(pulled(&Client::new(AuthConfig::default()), &image).await, Err(RegistryError::Unauthorized { .. }));
    Ok(())
}

#[rstest]
#[case::within_the_patience_of_a_call("1", None)]
#[case::beyond_it("3600", Some(3600))]
#[tokio::test]
async fn a_rate_limit_says_when_to_ask_again(#[case] pause: &'static str, #[case] expected: Option<u64>) -> Outcome<()> {
    let (listener, asked) = (TcpListener::bind("127.0.0.1:0").await?, Arc::new(AtomicBool::new(false)));
    let tag = format!("{}/apps:current", listener.local_addr()?).parse::<Reference>()?;
    let answer = async move || {
        if asked.swap(true, Ordering::Relaxed) { [("docker-content-digest", sha256(b"").to_string())].into_response() } else { (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, pause)]).into_response() }
    };
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, Router::new().fallback(answer)).await }));
    let found = Client::new(AuthConfig::default()).find(&tag).await;
    match (&found, expected) {
        (Err(RegistryError::RateLimited { retry_after, .. }), Some(seconds)) => assert_eq!(*retry_after, Some(Duration::from_secs(seconds))),
        (found, expected) => assert_eq!((found.is_ok(), expected), (true, None), "{found:?}"),
    }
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
    let encrypted = Encrypted::new(listener, &own)?;
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { if is_encrypted { axum::serve(encrypted, routes).await } else { axum::serve(encrypted.listener, routes).await } }));
    let connections = stated(own.cert.pem()).map(|connection| Ok::<_, Box<dyn Error>>((host.parse()?, connection))).transpose()?;
    let client = Client::new(AuthConfig::default()).with_connections(connections.into_iter().collect());
    let served = pulled(&client, &PinnedImage::new(&Reference::with_digest(host, "apps".to_owned(), digest.to_string()), digest)).await;
    assert_eq!(served.as_ref().map(drop).map_err(RegistryError::kind), answers.then_some(()).ok_or(ErrorKind::Other), "{served:?}");
    Ok(())
}

#[rstest]
#[case::limited_registry(|_: &str, _: usize| Some(StatusCode::TOO_MANY_REQUESTS), true, Ok(()))]
#[case::unavailable_registry(|_: &str, _: usize| Some(StatusCode::SERVICE_UNAVAILABLE), true, Ok(()))]
#[case::registry_without_the_image(|_: &str, _: usize| None, true, Err(ErrorKind::NotFound))]
#[case::registry_and_mirror_that_both_fail(|_: &str, _: usize| Some(StatusCode::BAD_REQUEST), false, Err(ErrorKind::InvalidInput))]
#[tokio::test]
async fn a_mirror_answers_where_its_registry_does_not(#[case] refusal: Refusal, #[case] is_mirrored: bool, #[case] expected: Result<(), ErrorKind>) -> Outcome<()> {
    let (digest, held) = image(&["linux/arm64"]).await?;
    let (origin, _serving) = serving(Entries::new(), refusal).await?;
    let (mirror, _mirroring) = serving(if is_mirrored { held } else { Entries::new() }, |_, _| None).await?;
    let client = Client::new(AuthConfig::default()).with_mirrors(BTreeMap::from([(origin.host.parse()?, mirror.host.parse()?)]));
    let read = pulled(&client, &origin.image(&digest)?).await;
    assert_eq!(read.as_ref().map(drop).map_err(RegistryError::kind), expected, "{read:?}");
    Ok(())
}

#[rstest]
#[case::publisher_that_refuses_the_request(|_: &str, _: usize| Some(StatusCode::BAD_REQUEST), None, true, true, Ok(()))]
#[case::publisher_that_removed_it(|_: &str, _: usize| None, None, true, true, Ok(()))]
#[case::publisher_with_other_content(|_: &str, _: usize| None, Some(r#"{"schemaVersion":2,"manifests":[]}"#), true, true, Ok(()))]
#[case::publisher_that_closed_it(|_: &str, _: usize| Some(StatusCode::FORBIDDEN), None, true, true, Ok(()))]
#[case::another_image(|_: &str, _: usize| None, None, false, true, Err(ErrorKind::NotFound))]
#[case::copy_that_is_gone(|_: &str, _: usize| None, None, true, false, Err(ErrorKind::NotFound))]
#[tokio::test]
async fn a_copy_answers_for_the_images_it_is_kept_for_alone(
    #[case] refusal: Refusal,
    #[case] answered: Option<&str>,
    #[case] is_kept: bool,
    #[case] is_held: bool,
    #[case] expected: Result<(), ErrorKind>,
) -> Outcome<()> {
    let ((digest, held), (other, _)) = (image(&["linux/arm64", "linux/amd64"]).await?, image(&["linux/arm64"]).await?);
    let (publisher, _serving) = serving(answered.map(|content| (blob_path(digest.as_ref()), content.into())).into_iter().collect(), refusal).await?;
    let (registry, _keeping) = serving(if is_held { held } else { Entries::new() }, |_, _| None).await?;
    let kept = if is_kept { digest.clone() } else { other };
    let client = Client::new(AuthConfig::default()).with_copies([kept], &Reference::with_tag(registry.host.clone(), "apps".to_owned(), String::new()));
    let published = publisher.image(&digest)?;
    let resolved = client.resolve(&published.reference).await;
    assert_eq!(resolved.as_ref().map(|found| &found.image).map_err(RegistryError::kind), expected.map(|()| &published), "{resolved:?}");
    assert_eq!(client.copy_of(&published).is_some(), is_kept, "what Docker pulls when the publisher refuses");
    Ok(())
}

#[tokio::test]
async fn a_registry_over_http_can_name_a_token_service_at_another_address() -> Outcome<()> {
    let ((digest, held), [registry, tokens]) = (image(&["linux/arm64"]).await?, [TcpListener::bind("127.0.0.1:0").await?, TcpListener::bind("127.0.0.1:0").await?]);
    let (host, token_service) = (registry.local_addr()?.to_string(), tokens.local_addr()?.to_string());
    let _signing = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(tokens, Peer::tokens::<()>()).await }));
    let refuses_anonymous: Refusal = |reader, _| (reader != ANN).then_some(StatusCode::UNAUTHORIZED);
    let (peer, _serving) = signing_at(registry, Peer { host, token_service, held, refusal: Mutex::new(refuses_anonymous), readers: Mutex::default() });
    let client = Client::new(AuthConfig { document: Some(login(&peer.host, ANN).into()), ..AuthConfig::default() });
    pulled(&client, &peer.image(&digest)?).await?;
    Ok(())
}

#[tokio::test]
async fn an_encrypted_registry_gets_no_login_sent_to_a_token_service_over_http() -> Outcome<()> {
    let (listener, own) = (TcpListener::bind("127.0.0.1:0").await?, generate_simple_self_signed(["127.0.0.1".to_owned()])?);
    let host = listener.local_addr()?.to_string();
    let routes = Router::new().fallback(async || (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, "Bearer realm=\"http://127.0.0.1:1/token\"")]));
    let encrypted = Encrypted::new(listener, &own)?;
    let _serving = AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(encrypted, routes).await }));
    let client = Client::new(AuthConfig::default()).with_connections(BTreeMap::from([(host.parse()?, Connection::Authority(own.cert.pem()))]));
    assert_matches!(client.find(&format!("{host}/apps:current").parse()?).await, Err(RegistryError::UnencryptedTokenService { .. }));
    Ok(())
}

// --- [CONTENT]

#[tokio::test]
async fn reads_reject_content_with_an_incorrect_digest() -> Outcome<()> {
    const GZIP_SYSTEM: usize = 9;
    let (digest, whole) = image(&["linux/arm64"]).await?;
    for (path, bytes) in whole.iter().filter(|(path, _)| path.starts_with("blobs")) {
        let is_layer = bytes.starts_with(&[0x1F, 0x8B]);
        let still_decodes = if is_layer { GZIP_SYSTEM } else { bytes.iter().rposition(u8::is_ascii_digit).unwrap_or_default() };
        let mut changed = whole.clone();
        changed.get_mut(path).and_then(|held| held.get_mut(still_decodes)).into_iter().for_each(|byte| *byte ^= 1);
        let sent = async { Layout::read(&*archived(&changed)?).await?.archive()?.try_for_each(async |_| Ok(())).await };
        assert_matches!(sent.await, Err(RegistryError::Content { .. }), "an archive with another byte in {} that is read and sent", path.display());
        let (peer, _serving) = serving(changed, |_, _| None).await?;
        let served = pulled(&Client::new(AuthConfig::default()), &peer.image(&digest)?).await;
        assert_matches!(served, Err(RegistryError::Request { .. }), "a registry with another byte in {}", path.display());
    }
    let short = archived(&whole)?;
    assert_matches!(Layout::read(short.split_at(short.len() / 2).0).await, Err(RegistryError::Layout { .. } | RegistryError::Io(_)), "an archive cut short");
    Ok(())
}

#[tokio::test]
async fn an_index_has_no_files_and_goes_under_no_other_digest() -> Outcome<()> {
    let (digest, held) = image(&["linux/amd64", "linux/arm64"]).await?;
    let (peer, _serving) = serving(held, |_, _| None).await?;
    let (client, image) = (Client::new(AuthConfig::default()), peer.image(&digest)?);
    assert_matches!(pulled(&client, &image).await, Err(RegistryError::Artifact { .. }));
    let other = sha256(b"another image");
    let copied = client.copy(&image, &format!("{}/other@{other}", peer.host).parse()?).await;
    assert_matches!(copied, Err(RegistryError::Content { expected, found }) if (&expected, &found) == (&other, &digest));
    Ok(())
}

#[tokio::test]
async fn an_artifact_keeps_the_order_of_its_layers() -> Outcome<()> {
    let layers = ["one", "two"].map(|name| {
        move |files: &mut Layer<'_>| {
            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            files.append_data(&mut header, name, io::empty())
        }
    });
    let layout = Layout::artifact(MediaType::from("application/x.capture+json"), b"{}".to_vec(), layers).await?;
    let archive = layout.archive()?.try_collect::<Vec<_>>().await?.concat();
    let mut packed = tar::Archive::new(archive.as_slice());
    let held = packed.entries()?.map(|entry| {
        let (mut entry, mut bytes) = (entry?, Vec::new());
        entry.read_to_end(&mut bytes)?;
        Ok((entry.path()?.into_owned(), bytes))
    });
    let (peer, _serving) = serving(held.collect::<io::Result<_>>()?, |_, _| None).await?;
    assert_eq!(pulled(&Client::new(AuthConfig::default()), &peer.image(layout.digest())?).await?, ["one", "two"].map(PathBuf::from));
    Ok(())
}

#[tokio::test]
async fn a_layout_is_served_under_any_name() -> Outcome<()> {
    let layout = Layout::artifact(MediaType::from("application/x.capture+json"), b"{}".to_vec(), [|_: &mut Layer<'_>| Ok(())]).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let image = format!("{}/acme/shop@{}", listener.local_addr()?, layout.digest()).parse::<PinnedImage>()?;
    let _serving = AbortOnDropHandle::new(tokio::spawn(layout.serve(listener)));
    let client = Client::new(AuthConfig::default());
    assert_eq!((pulled(&client, &image).await?, client.configuration::<Value>(&image).await?), (Vec::new(), json!({})));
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
    let (digest, entries) = packed(windows.clone()).await?;
    let listed = entries.get(&blob_path(digest.as_ref())).map(|index| (PathBuf::from("index.json"), index.clone()));
    let flat = entries.clone().into_iter().chain(listed).collect::<Entries>();
    for (archive, form) in [(&entries, "one image"), (&flat, "a list of images")] {
        let read = Layout::read(&*archived(archive)?).await?;
        let found = windows.iter().map(|machine| read.variant(machine).map(|variant| variant.platform.os_version().clone())).collect::<Result<Vec<_>, _>>()?;
        assert_eq!(found, versions, "one architecture of Windows in two versions, in an archive of {form}");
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
    assert_eq!(Layout::read(&*archived(&exported)?).await?.digest(), &digest);
    Ok(())
}

#[test]
fn an_image_without_a_digest_that_can_be_verified_is_not_pinned() {
    for image in ["ghcr.io/apps:stable".to_owned(), format!("ghcr.io/apps@sha512:{}", "a".repeat(128))] {
        assert_matches!(image.parse::<PinnedImage>(), Err(RegistryError::Digest { .. }), "{image}");
    }
}
