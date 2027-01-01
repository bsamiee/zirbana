use core::assert_matches;
use core::sync::atomic::{AtomicUsize, Ordering};
use std::collections::{BTreeMap, HashMap};
use std::io::{self, ErrorKind, Read};
use std::path::PathBuf;
use std::sync::{Arc, nonpoison::Mutex};

use axum::extract::{Path, RawQuery};
use axum::http::header::{AUTHORIZATION, CONTENT_TYPE, HOST, LOCATION, RETRY_AFTER, WWW_AUTHENTICATE};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use axum::{Json, Router};
use futures::future::BoxFuture;
use futures::{FutureExt, TryStreamExt};
use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, ConfigBuilder, Digest, MediaType, Os, Platform};
use rcgen::generate_simple_self_signed;
use rstest::rstest;
use serde_json::{Value, json};
use tempfile::TempDir;
use tls_listener::TlsListener;
use tokio::{net::TcpListener, task::JoinSet};
use tokio_rustls::{TlsAcceptor, rustls::ServerConfig, rustls::crypto::aws_lc_rs, rustls::pki_types::PrivateKeyDer};
use url::form_urlencoded;
use zirbana_faults::wire;
use zirbana_registry::credentials::CredentialError;
use zirbana_registry::layout::Layer;
use zirbana_registry::{AuthConfig, Client, Connection, Credential, Credentials, Host, Layout, PinnedImage, RegistryError, platforms, sha256};

use crate::{Outcome, program};

// --- [VALUES] --------------------------------------------------------------------------

const ANN: &str = "YW5uOm9uZQ==";
const INDEX: &str = r#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[]}"#;

// --- [TYPES] ---------------------------------------------------------------------------

type Entries = BTreeMap<PathBuf, Vec<u8>>;
type Found = Result<Option<PinnedImage>, RegistryError>;
type Refusal = fn(&str, usize) -> Option<StatusCode>;
type StandBy = fn(Client, &Peer, &Peer) -> Outcome<Client>;

struct Peer {
    host: String,
    _servers: [JoinSet<io::Result<()>>; 2],
}

impl Peer {
    async fn serve(held: Entries, refusal: impl Fn(&str, usize) -> Option<StatusCode> + Clone + Send + Sync + 'static) -> io::Result<Self> {
        let (tokens, signing) = wire::served(Router::new().route("/token", get(token))).await?;
        let (challenge, reads) = (format!("Bearer realm=\"{tokens}/token\",service=\"apps\""), Arc::new(AtomicUsize::new(0)));
        let answer = async move |Path((_, id)): Path<(String, String)>, headers: HeaderMap| {
            let reader = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Bearer "));
            match reader.map(|reader| refusal(reader, reads.fetch_add(1, Ordering::Relaxed))) {
                None => (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, challenge)]).into_response(),
                Some(Some(status)) => status.into_response(),
                Some(None) => content(&held, &id),
            }
        };
        let (host, serving) = served(Router::new().route("/v2/apps/{kind}/{id}", get(answer))).await?;
        Ok(Self { host, _servers: [signing, serving] })
    }

    fn image(&self, digest: &Digest) -> Result<PinnedImage, RegistryError> { format!("{}/apps@{digest}", self.host).parse() }
}

#[derive(Debug)]
struct Logins(Mutex<std::vec::IntoIter<Result<&'static str, ErrorKind>>>);

impl Logins {
    fn client(passwords: Vec<Result<&'static str, ErrorKind>>) -> Client { Client::new(Self(Mutex::new(passwords.into_iter()))) }
}

impl Credentials for Logins {
    fn find<'lookup>(&'lookup self, host: &'lookup Host) -> BoxFuture<'lookup, Result<Option<Credential>, CredentialError>> {
        let next = self.0.lock().next().transpose();
        let login = next.map(|password| password.map(|password| Credential::Password("ann".to_owned(), password.into())));
        let answer = login.map_err(|closed| CredentialError::Provider { host: host.clone(), source: Arc::new(closed.into()) });
        async move { answer }.boxed()
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [SERVERS]

async fn served(routes: Router) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let (address, serving) = wire::served(routes).await?;
    Ok((address.trim_start_matches("http://").to_owned(), serving))
}

async fn encrypted(routes: Router) -> Outcome<(Host, Connection, JoinSet<io::Result<()>>)> {
    const ADDRESS: &str = "0.0.0.0";
    let (listener, own) = (TcpListener::bind((ADDRESS, 0)).await?, generate_simple_self_signed([ADDRESS.to_owned()])?);
    let host = format!("{ADDRESS}:{}", listener.local_addr()?.port()).parse::<Host>()?;
    let config = ServerConfig::builder_with_provider(Arc::new(aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_no_client_auth();
    let config = config.with_single_cert(vec![own.cert.der().clone()], PrivateKeyDer::try_from(own.signing_key.serialize_der())?)?;
    let serving = axum::serve(TlsListener::new(TlsAcceptor::from(Arc::new(config)), listener), routes).into_future();
    Ok((host, Connection::Authority(own.cert.pem()), JoinSet::from_iter([serving])))
}

async fn token(headers: HeaderMap) -> Json<Value> {
    let signed = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()?.strip_prefix("Basic "));
    Json(json!({ "token": signed.unwrap_or("anonymous") }))
}

fn public(held: Entries) -> Router { Router::new().route("/v2/apps/{kind}/{id}", get(async move |Path((_, id)): Path<(String, String)>| content(&held, &id))) }

fn content(held: &Entries, id: &str) -> Response {
    held.get(&blob_path(id)).map(|bytes| ([(CONTENT_TYPE, MediaType::ImageManifest.to_string())], bytes.clone())).ok_or(StatusCode::NOT_FOUND).into_response()
}

fn absent(code: &str) -> Response { (StatusCode::NOT_FOUND, Json(json!({ "errors": [{ "code": code }] }))).into_response() }
fn limited(seconds: &'static str) -> Response { (StatusCode::TOO_MANY_REQUESTS, [(RETRY_AFTER, seconds)]).into_response() }

// --- [CLIENTS]

fn mirrored(client: Client, registry: &Peer, mirror: &Peer) -> Outcome<Client> { Ok(client.with_mirrors(BTreeMap::from([(registry.host.parse()?, mirror.host.parse()?)]))) }
fn copied(client: Client, _: &Peer, copy: &Peer) -> Outcome<Client> { Ok(client.with_copies(format!("{}/apps", copy.host).parse()?)) }

// --- [IMAGES]

fn blob_path(id: &str) -> PathBuf { PathBuf::from("blobs").join(id.replace(':', "/")) }

async fn packed(platforms: impl IntoIterator<Item = Platform>) -> Result<Layout, RegistryError> {
    let labels = (0..16).map(|index| (format!("label.{index}"), index.to_string())).collect::<HashMap<_, _>>();
    let config = ConfigBuilder::default().labels(labels).build().map_err(io::Error::other)?;
    Layout::pack(platforms.into_iter().map(|platform| (platform, config.clone(), |_: &mut Layer<'_>| Ok(())))).await
}

async fn entries(layout: &Layout) -> Result<Entries, RegistryError> {
    let archive = layout.archive()?.try_collect::<Vec<_>>().await?.concat();
    let mut packed = tar::Archive::new(archive.as_slice());
    let entries = packed.entries()?.map(|entry| {
        let (mut entry, mut bytes) = (entry?, Vec::new());
        entry.read_to_end(&mut bytes)?;
        Ok((entry.path()?.into_owned(), bytes))
    });
    Ok(entries.collect::<io::Result<_>>()?)
}

async fn image() -> Result<(Digest, Entries), RegistryError> {
    let layout = packed(platforms::parse("linux/arm64")).await?;
    Ok((layout.digest().clone(), entries(&layout).await?))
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

// --- [TESTS] ---------------------------------------------------------------------------

// --- [SIGN_IN]

#[rstest]
#[case::open_to_everybody(|_: &str, _: usize| None, vec![Err(ErrorKind::Other)], None)]
#[case::interrupted_once_for_each_part(|_: &str, earlier: usize| matches!(earlier, 0 | 2 | 3).then_some(StatusCode::BAD_GATEWAY), vec![Err(ErrorKind::Other)], None)]
#[case::limited_without_a_login(|reader: &str, _: usize| (reader == "anonymous").then_some(StatusCode::TOO_MANY_REQUESTS), vec![Ok("one")], Some("one"))]
#[case::private(|reader: &str, _: usize| (reader == "anonymous").then_some(StatusCode::FORBIDDEN), vec![Ok("one")], Some("one"))]
#[case::private_with_a_login_that_ended(|reader: &str, _: usize| matches!(reader, "anonymous" | ANN).then_some(StatusCode::UNAUTHORIZED), vec![Ok("one"), Ok("two")], Some("two"))]
#[case::private_with_a_login_that_ends_between_two_requests(
    |reader: &str, earlier: usize| (reader == "anonymous" || (reader == ANN && earlier > 1)).then_some(StatusCode::UNAUTHORIZED),
    vec![Ok("one"), Ok("two")],
    Some("two")
)]
#[tokio::test]
async fn a_pull_outlasts_interruptions_and_looks_for_a_login_only_when_asked(
    #[case] refusal: Refusal,
    #[case] logins: Vec<Result<&'static str, ErrorKind>>,
    #[case] password: Option<&str>,
) -> Outcome<()> {
    let (digest, held) = image().await?;
    let peer = Peer::serve(held, refusal).await?;
    let (client, image) = (Logins::client(logins), peer.image(&digest)?);
    program(&client, &image).await?;
    assert_eq!(client.login(&image).await?.as_ref().map(|login| login.basic().1), password, "what an engine that pulls {image} has to know");
    Ok(())
}

#[rstest]
#[case::login_that_is_missing(StatusCode::FORBIDDEN, vec![], |refused: &RegistryError| matches!(refused, RegistryError::Unauthorized { .. }))]
#[case::login_without_rights(StatusCode::FORBIDDEN, vec![Ok("one")], |refused: &RegistryError| matches!(refused, RegistryError::Request { .. }) && refused.kind() == ErrorKind::PermissionDenied)]
#[case::store_that_is_closed(StatusCode::UNAUTHORIZED, vec![Err(ErrorKind::Other)], |refused: &RegistryError| matches!(refused, RegistryError::Credential(_)))]
#[case::closed_store_where_requests_are_limited(StatusCode::TOO_MANY_REQUESTS, vec![Err(ErrorKind::Other)], |refused: &RegistryError| matches!(refused, RegistryError::Credential(_)))]
#[tokio::test]
async fn a_refused_pull_names_what_its_login_lacks(#[case] status: StatusCode, #[case] logins: Vec<Result<&'static str, ErrorKind>>, #[case] is_cause: fn(&RegistryError) -> bool) -> Outcome<()> {
    let peer = Peer::serve(Entries::new(), move |_: &str, _: usize| Some(status)).await?;
    assert_matches!(program(&Logins::client(logins), &peer.image(&sha256(b""))?).await, Err(refused) if is_cause(&refused));
    Ok(())
}

#[tokio::test]
async fn a_sign_in_after_a_refusal_counts_for_the_next_pull() -> Outcome<()> {
    let ((digest, held), folder) = (image().await?, TempDir::new()?);
    let peer = Peer::serve(held, |reader: &str, _: usize| (reader != ANN).then_some(StatusCode::UNAUTHORIZED)).await?;
    let file = folder.path().join("config.json");
    let (client, image) = (Client::new(AuthConfig { file: Some(file.clone()), ..AuthConfig::default() }), peer.image(&digest)?);
    assert_matches!(program(&client, &image).await, Err(RegistryError::Unauthorized { .. }));
    fs_err::write(&file, json!({ "auths": { &peer.host: { "auth": ANN } } }).to_string())?;
    program(&client, &image).await?;
    Ok(())
}

#[rstest]
#[case::nothing_has_its_name(|_: usize| Some(absent("NAME_UNKNOWN")), |found: &Found| matches!(found, Ok(None)))]
#[case::a_refusal_that_looks_like_absence(|_: usize| Some(absent("DENIED")), |found: &Found| matches!(found, Err(refused) if refused.kind() == ErrorKind::Other))]
#[case::a_limit_within_the_patience_of_a_call(|earlier: usize| (earlier == 0).then(|| limited("1")), |found: &Found| matches!(found, Ok(Some(_))))]
#[case::a_limit_beyond_it(
    |_: usize| Some(limited("3600")),
    |found: &Found| matches!(found, Err(RegistryError::RateLimited { retry_after: Some(pause), .. }) if pause.as_secs() == 3600)
)]
#[tokio::test]
async fn a_tag_is_free_only_when_its_registry_says_so(#[case] answer: fn(usize) -> Option<Response>, #[case] is_answer: fn(&Found) -> bool) -> Outcome<()> {
    let (asked, held) = (Arc::new(AtomicUsize::new(0)), [("docker-content-digest", sha256(b"").to_string())]);
    let routes = Router::new().fallback(async move || answer(asked.fetch_add(1, Ordering::Relaxed)).unwrap_or_else(|| held.into_response()));
    let (host, _serving) = served(routes).await?;
    let found = Client::default().find(&format!("{host}/apps:current").parse()?).await;
    assert!(is_answer(&found), "{found:?}");
    Ok(())
}

#[tokio::test]
async fn a_token_is_renewed_for_all_that_a_repository_was_asked_for() -> Outcome<()> {
    let [read, delete] = ["repository:apps:pull", "repository:apps:delete"];
    let asked = Arc::new(Mutex::new(Vec::new()));
    let noted = Arc::clone(&asked);
    let issue = async move |RawQuery(asking): RawQuery| {
        let scopes = form_urlencoded::parse(asking.unwrap_or_default().as_bytes()).filter(|(key, _)| key == "scope").map(|(_, scope)| scope).join(" ");
        noted.lock().push(scopes.clone());
        Json(json!({ "token": scopes }))
    };
    let (tokens, _signing) = wire::served(Router::new().route("/token", get(issue))).await?;
    let answer = async move |method: Method, Path(path): Path<String>, headers: HeaderMap| {
        let needed = match method {
            Method::DELETE => delete,
            _ => read,
        };
        let is_covered = headers.get(AUTHORIZATION).and_then(|value| value.to_str().ok()).is_some_and(|token| token.contains(needed));
        match (is_covered, path.as_str()) {
            (false, _) => (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, format!("Bearer realm=\"{tokens}/token\",service=\"apps\",scope=\"{needed}\""))]).into_response(),
            (true, "tags/list") => Json(json!({ "name": "apps", "tags": ["current"] })).into_response(),
            (true, _) => ([("docker-content-digest", sha256(INDEX.as_bytes()).to_string())], INDEX).into_response(),
        }
    };
    let (host, _serving) = served(Router::new().route("/v2/apps/{*path}", any(answer))).await?;
    let (client, repository) = (Client::default(), format!("{host}/apps:current").parse::<Reference>()?);
    client.remove(client.removal(&repository, &[], |_| true).await?).await?;
    client.find(&repository).await?;
    assert_eq!(*asked.lock(), [read.to_owned(), format!("{delete} {read}")]);
    Ok(())
}

#[rstest]
#[case::that_takes_it(StatusCode::ACCEPTED, Ok(()))]
#[case::that_wants_a_login_of_its_own(StatusCode::UNAUTHORIZED, Err(ErrorKind::PermissionDenied))]
#[tokio::test]
async fn an_upload_that_a_registry_sends_on_reaches_a_store_without_the_login(#[case] taken: StatusCode, #[case] expected: Result<(), ErrorKind>) -> Outcome<()> {
    let store = async move |method: Method, address: Uri, headers: HeaderMap| {
        let host = headers.get(HOST).and_then(|host| host.to_str().ok()).unwrap_or_default();
        let status = match (headers.contains_key(AUTHORIZATION), method) {
            (true, _) => StatusCode::BAD_REQUEST,
            (false, Method::PATCH) => taken,
            (false, _) => StatusCode::CREATED,
        };
        (status, [(LOCATION, format!("http://{host}{address}"))])
    };
    let (store, _storing) = wire::served(Router::new().fallback(store)).await?;
    let registry = async move |method: Method, headers: HeaderMap| match (headers.contains_key(AUTHORIZATION), method) {
        (false, _) => (StatusCode::UNAUTHORIZED, [(WWW_AUTHENTICATE, "Basic realm=\"apps\"")]).into_response(),
        (true, Method::POST) => (StatusCode::ACCEPTED, [(LOCATION, format!("{store}/upload"))]).into_response(),
        (true, Method::PUT) => (StatusCode::CREATED, [(LOCATION, "/v2/apps")]).into_response(),
        (true, _) => StatusCode::NOT_FOUND.into_response(),
    };
    let (host, _serving) = served(Router::new().fallback(registry)).await?;
    let published = Logins::client(vec![Ok("one")]).publish(&packed(platforms::parse("linux/arm64")).await?, &format!("{host}/apps:current").parse()?).await;
    assert_eq!(published.as_ref().map(drop).map_err(RegistryError::kind), expected, "{published:?}");
    Ok(())
}

// --- [CONNECTIONS]

#[rstest]
#[case::stated("0.0.0.0", true, Ok(()))]
#[case::unstated("0.0.0.0", false, Err(ErrorKind::Other))]
#[case::unstated_on_loopback("[::1]", false, Ok(()))]
#[tokio::test]
async fn a_registry_without_encryption_is_read_where_that_is_stated_or_on_loopback(#[case] address: &str, #[case] is_stated: bool, #[case] expected: Result<(), ErrorKind>) -> Outcome<()> {
    let ((digest, held), listener) = (image().await?, TcpListener::bind(format!("{address}:0")).await?);
    let host = format!("{address}:{}", listener.local_addr()?.port());
    let _serving = JoinSet::from_iter([axum::serve(listener, public(held)).into_future()]);
    let stated = is_stated.then(|| host.parse::<Host>()).transpose()?.map(|host| (host, Connection::Http));
    let client = Client::default().with_connections(stated.into_iter().collect());
    let served = program(&client, &PinnedImage::new(&Reference::with_digest(host, "apps".to_owned(), digest.to_string()), digest)).await;
    assert_eq!(served.as_ref().map(drop).map_err(RegistryError::kind), expected, "{served:?}");
    Ok(())
}

#[tokio::test]
async fn an_encrypted_registry_is_trusted_by_its_stated_authority_alone() -> Outcome<()> {
    let (digest, held) = image().await?;
    let (host, authority, _serving) = encrypted(public(held)).await?;
    let image = format!("{host}/apps@{digest}").parse::<PinnedImage>()?;
    assert_matches!(program(&Client::default(), &image).await, Err(refused) if refused.kind() == ErrorKind::Other);
    program(&Client::default().with_connections([(host, authority)].into()), &image).await?;
    Ok(())
}

#[tokio::test]
async fn an_encrypted_registry_gets_no_login_sent_to_a_token_service_over_http() -> Outcome<()> {
    let challenge = [(WWW_AUTHENTICATE, "Bearer realm=\"http://127.0.0.1:1/token\"")];
    let (host, authority, _serving) = encrypted(Router::new().fallback(async move || (StatusCode::UNAUTHORIZED, challenge))).await?;
    let tag = format!("{host}/apps:current").parse::<Reference>()?;
    assert_matches!(Client::default().with_connections([(host, authority)].into()).find(&tag).await, Err(RegistryError::UnencryptedTokenService { .. }));
    Ok(())
}

// --- [STAND_BY]

#[rstest]
#[case::mirror_of_a_limited_registry(Some(StatusCode::TOO_MANY_REQUESTS), None, mirrored, true, Ok(()))]
#[case::mirror_of_a_registry_without_the_image(None, None, mirrored, true, Err(ErrorKind::NotFound))]
#[case::mirror_of_a_registry_that_asks_for_a_login(Some(StatusCode::FORBIDDEN), None, mirrored, true, Err(ErrorKind::PermissionDenied))]
#[case::mirror_without_the_image(Some(StatusCode::CONFLICT), None, mirrored, false, Err(ErrorKind::Other))]
#[case::copy_of_what_its_publisher_removed(None, None, copied, true, Ok(()))]
#[case::copy_of_what_its_publisher_closed(Some(StatusCode::FORBIDDEN), None, copied, true, Ok(()))]
#[case::copy_of_what_its_publisher_replaced(None, Some(r#"{"schemaVersion":2,"manifests":[]}"#), copied, true, Ok(()))]
#[case::copy_that_is_gone(Some(StatusCode::FORBIDDEN), None, copied, false, Err(ErrorKind::PermissionDenied))]
#[tokio::test]
async fn an_image_comes_from_its_mirror_or_copy_when_its_registry_does_not_answer_with_it(
    #[case] refusal: Option<StatusCode>,
    #[case] published: Option<&str>,
    #[case] stand_by: StandBy,
    #[case] is_held: bool,
    #[case] expected: Result<(), ErrorKind>,
) -> Outcome<()> {
    let (digest, held) = image().await?;
    let published = published.map(|content| (blob_path(digest.as_ref()), content.into())).into_iter().collect();
    let registry = Peer::serve(published, move |_: &str, _: usize| refusal).await?;
    let other = Peer::serve(held.into_iter().filter(|_| is_held).collect(), |reader: &str, _: usize| (reader != "anonymous").then_some(StatusCode::FORBIDDEN)).await?;
    let read = program(&stand_by(Logins::client(vec![Ok("one")]), &registry, &other)?, &registry.image(&digest)?).await;
    assert_eq!(read.as_ref().map(drop).map_err(RegistryError::kind), expected, "{read:?}");
    Ok(())
}

// --- [REMOVAL]

#[rstest]
#[case::tagged_manifest_that_cannot_be_read(false, |refused: &RegistryError, _: &Digest| refused.kind() == ErrorKind::NotFound)]
#[case::registry_that_deletes_nothing(
    true,
    |refused: &RegistryError, image: &Digest| refused.kind() == ErrorKind::Unsupported && matches!(refused, RegistryError::Removal { left, .. } if left.iter().eq([image]))
)]
#[tokio::test]
async fn a_cleanup_ends_with_what_keeps_it_from_deleting(#[case] is_readable: bool, #[case] is_cause: fn(&RegistryError, &Digest) -> bool) -> Outcome<()> {
    let digest = sha256(INDEX.as_bytes());
    let named = [("docker-content-digest", digest.to_string())];
    let manifest = async move |Path(name): Path<String>| (is_readable || name == "current").then_some((named, INDEX)).ok_or(StatusCode::NOT_FOUND);
    let tags = async || Json(json!({ "name": "apps", "tags": ["current"] }));
    let (host, _serving) = served(Router::new().route("/v2/apps/tags/list", get(tags)).route("/v2/apps/manifests/{name}", get(manifest))).await?;
    let (client, repository) = (Client::default(), format!("{host}/apps:current").parse::<Reference>()?);
    let cleaned = async { client.remove(client.removal(&repository, &[], |_| true).await?).await };
    assert_matches!(cleaned.await, Err(refused) if is_cause(&refused, &digest));
    Ok(())
}

// --- [CONTENT]

#[tokio::test]
async fn reads_reject_content_with_an_incorrect_digest() -> Outcome<()> {
    const GZIP: [u8; 2] = [0x1F, 0x8B];
    const GZIP_SYSTEM: usize = 9;
    let (digest, whole) = image().await?;
    for (path, bytes) in whole.iter().filter(|(path, _)| path.starts_with("blobs")) {
        let still_decodes = bytes.strip_prefix(&GZIP).map(|_| GZIP_SYSTEM).or_else(|| bytes.iter().rposition(u8::is_ascii_digit)).unwrap_or_default();
        let mut changed = whole.clone();
        changed.get_mut(path).and_then(|held| held.get_mut(still_decodes)).into_iter().for_each(|byte| *byte ^= 1);
        let sent = async { Layout::read(&*archived(&changed)?).await?.archive()?.try_for_each(async |_| Ok(())).await };
        assert_matches!(sent.await, Err(RegistryError::Content { .. }), "an archive with another byte in {} that is read and sent", path.display());
        let (host, _serving) = served(public(changed)).await?;
        let read = program(&Client::default(), &format!("{host}/apps@{digest}").parse()?).await;
        assert_matches!(read, Err(RegistryError::Request { .. }), "a registry with another byte in {}", path.display());
    }
    let short = archived(&whole)?;
    assert_matches!(Layout::read(short.split_at(short.len() / 2).0).await, Err(RegistryError::Content { .. } | RegistryError::Malformed { .. } | RegistryError::Io(_)), "an archive cut short");
    Ok(())
}

#[tokio::test]
async fn a_layout_is_served_under_any_name_with_its_layers_in_order() -> Outcome<()> {
    let layers = ["one", "two"].map(|name| {
        move |files: &mut Layer<'_>| {
            let mut header = tar::Header::new_gnu();
            header.set_size(name.len().try_into().map_err(io::Error::other)?);
            files.append_data(&mut header, "part", name.as_bytes())
        }
    });
    let layout = Layout::artifact(MediaType::from("application/x.capture+json"), b"{}".to_vec(), layers).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let image = format!("{}/acme/shop@{}", listener.local_addr()?, layout.digest()).parse::<PinnedImage>()?;
    let _serving = JoinSet::from_iter([layout.serve(listener)]);
    assert_eq!((program(&Client::default(), &image).await?, Client::default().configuration::<Value>(&image).await?), ("onetwo".to_owned(), json!({})));
    Ok(())
}

#[tokio::test]
async fn an_image_has_one_digest_in_any_order_of_its_platforms_and_each_of_them_once() -> Outcome<()> {
    let of = async |names: [&str; 2]| packed(names.iter().filter_map(|name| platforms::parse(name))).await;
    assert_eq!(of(["linux/amd64", "linux/arm64"]).await?.digest(), of(["linux/arm64", "linux/amd64"]).await?.digest());
    assert_matches!(of(["linux/arm64", "linux/arm64/v8"]).await, Err(RegistryError::DuplicatePlatform { .. }));
    Ok(())
}

#[tokio::test]
async fn versions_of_windows_stay_apart_under_the_key_of_the_image_specification() -> Outcome<()> {
    let versions = ["10.0.20348.2700", "10.0.26100.1742"].map(|version| Some(version.to_owned()));
    let windows = versions.clone().map(|version| {
        let mut platform = platforms::new(Os::Windows, Arch::Amd64, None);
        platform.set_os_version(version);
        platform
    });
    let layout = packed(windows.clone()).await?;
    let single = entries(&layout).await?;
    let index = single.get(&blob_path(layout.digest().as_ref())).cloned().ok_or("the index of the image")?;
    assert!(String::from_utf8_lossy(&index).contains(r#""os.version":"10.0.20348.2700""#), "{}", index.escape_ascii());
    let flat = single.clone().into_iter().chain([(PathBuf::from("index.json"), index)]).collect::<Entries>();
    for (archive, form) in [(&single, "one image"), (&flat, "a list of images")] {
        let read = Layout::read(&*archived(archive)?).await?;
        let found = windows.iter().map(|machine| read.variant(machine).map(|variant| variant.platform.os_version().clone())).collect::<Result<Vec<_>, _>>()?;
        assert_eq!(found, versions, "in an archive of {form}");
    }
    Ok(())
}

#[tokio::test]
async fn an_archive_names_its_image_by_digest_alone_beside_what_refers_to_it() -> Outcome<()> {
    let (digest, mut exported) = image().await?;
    let size = exported.get(&blob_path(digest.as_ref())).map(Vec::len);
    let entry = json!({ "mediaType": MediaType::ImageManifest, "digest": digest, "size": size, "data": "e30=" });
    let statement = json!({ "mediaType": MediaType::ImageManifest, "digest": sha256(b"{}"), "size": 2, "annotations": { "io.containerd.manifest.subject": digest } });
    exported.insert("index.json".into(), json!({ "schemaVersion": 2, "manifests": [entry, statement] }).to_string().into_bytes());
    assert_eq!(Layout::read(&*archived(&exported)?).await?.digest(), &digest);
    Ok(())
}

#[rstest]
#[case::tag("ghcr.io/apps:stable".to_owned())]
#[case::digest_nobody_verifies(format!("ghcr.io/apps@sha512:{}", "a".repeat(128)))]
fn an_image_without_a_digest_that_can_be_verified_is_not_pinned(#[case] image: String) {
    assert_matches!(image.parse::<PinnedImage>(), Err(RegistryError::Malformed { .. }), "{image}");
}
