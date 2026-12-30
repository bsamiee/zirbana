use core::{assert_matches, error::Error, slice};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{self, ErrorKind};
use std::{sync::Arc, sync::nonpoison::Mutex};

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::http::header::{CONTENT_TYPE, LOCATION};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use itertools::Itertools;
use oci_spec::distribution::Reference;
use oci_spec::image::{Config, Descriptor, MediaType};
use serde::Deserialize;
use serde_json::{Deserializer, Value, json};
use tokio::net::TcpListener;
use tokio_util::task::AbortOnDropHandle;
use zirbana_registry::layout::Layer;
use zirbana_registry::removal::StoredManifest;
use zirbana_registry::{AuthConfig, Client, Layout, PinnedImage, RegistryError, platforms, sha256};

// --- [FIXTURES] ------------------------------------------------------------------------

const KIND: &str = "application/x.statement+json";

type Outcome<T> = Result<T, Box<dyn Error>>;

type Shared = Arc<Mutex<Contents>>;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    media_type: String,
    digest: String,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Document {
    media_type: String,
    manifests: Vec<Entry>,
    subject: Option<Entry>,
    config: Option<Entry>,
    layers: Vec<Entry>,
    #[serde(skip)]
    bytes: Bytes,
}

impl Document {
    fn read(bytes: Bytes) -> Self {
        let document = serde_path_to_error::deserialize(&mut Deserializer::from_slice(&bytes)).unwrap_or_default();
        Self { bytes, ..document }
    }

    fn is_attached_to(&self, digest: &str) -> bool { self.subject.iter().any(|subject| subject.digest == digest) }
}

#[derive(Default)]
struct Contents {
    lists_referrers: bool,
    keeps_everything: bool,
    manifests: BTreeMap<String, Document>,
    unreadable: BTreeSet<String>,
    tags: BTreeMap<String, String>,
    blobs: BTreeMap<String, Vec<u8>>,
    uploads: BTreeMap<usize, Vec<u8>>,
    written: Vec<String>,
}

impl Contents {
    fn lacks(&self, document: &Document) -> bool {
        let lacks_manifest = document.manifests.iter().chain(&document.subject).any(|entry| !self.manifests.contains_key(&entry.digest));
        lacks_manifest || document.layers.iter().chain(&document.config).any(|entry| !self.blobs.contains_key(&entry.digest))
    }
}

struct Registry {
    host: String,
    contents: Shared,
    _serving: AbortOnDropHandle<io::Result<()>>,
}

impl Registry {
    async fn start(lists_referrers: bool) -> io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let (host, contents) = (listener.local_addr()?.to_string(), Shared::new(Mutex::new(Contents { lists_referrers, ..Contents::default() })));
        let routes = Router::new()
            .route("/v2/apps/manifests/{name}", get(read_manifest).put(write_manifest).delete(delete_manifest))
            .route("/v2/apps/tags/list", get(list_tags))
            .route("/v2/apps/referrers/{digest}", get(list_referrers))
            .route("/v2/apps/blobs/{digest}", get(read_blob))
            .route("/v2/apps/blobs/uploads/", post(start_upload))
            .route("/v2/apps/blobs/uploads/{upload}", patch(append).put(finish_upload))
            .with_state(Arc::clone(&contents));
        Ok(Self { host, contents, _serving: AbortOnDropHandle::new(tokio::spawn(async move { axum::serve(listener, routes).await })) })
    }

    fn named(&self, tag: &str) -> Reference { Reference::with_tag(self.host.clone(), "apps".to_owned(), tag.to_owned()) }

    fn tags(&self) -> BTreeSet<String> { self.contents.lock().tags.keys().cloned().collect() }
}

async fn read_manifest(State(contents): State<Shared>, Path(name): Path<String>) -> Response {
    let contents = contents.lock();
    let digest = contents.tags.get(&name).unwrap_or(&name);
    match contents.manifests.get(digest).filter(|_| !contents.unreadable.contains(&name)) {
        None => StatusCode::NOT_FOUND.into_response(),
        Some(document) => ([("docker-content-digest", digest.clone()), (CONTENT_TYPE.as_str(), document.media_type.clone())], document.bytes.clone()).into_response(),
    }
}

async fn write_manifest(State(contents): State<Shared>, Path(name): Path<String>, body: Bytes) -> Response {
    let (mut contents, digest, document) = (contents.lock(), sha256(&body).to_string(), Document::read(body));
    if contents.lacks(&document) {
        return (StatusCode::NOT_FOUND, Json(json!({ "errors": [{ "code": "MANIFEST_BLOB_UNKNOWN" }] }))).into_response();
    }
    let subject = document.subject.as_ref().filter(|_| contents.lists_referrers).map(|subject| [("oci-subject", subject.digest.clone())]);
    contents.written.push(name.clone());
    contents.manifests.insert(digest.clone(), document);
    if name != digest {
        contents.tags.insert(name, digest.clone());
    }
    (StatusCode::CREATED, subject.unwrap_or_else(|| [("docker-content-digest", digest.clone())]), [(LOCATION, format!("/v2/apps/manifests/{digest}"))]).into_response()
}

async fn delete_manifest(State(contents): State<Shared>, Path(digest): Path<String>) -> StatusCode {
    let mut contents = contents.lock();
    let is_named = contents.manifests.values().flat_map(|document| &document.manifests).any(|child| child.digest == digest);
    if contents.keeps_everything || is_named {
        return StatusCode::METHOD_NOT_ALLOWED;
    }
    contents.tags.retain(|_, named| *named != digest);
    contents.manifests.remove(&digest).map_or(StatusCode::NOT_FOUND, |_| StatusCode::ACCEPTED)
}

async fn list_tags(State(contents): State<Shared>) -> Json<Value> { Json(json!({ "name": "apps", "tags": contents.lock().tags.keys().collect::<Vec<_>>() })) }

async fn list_referrers(State(contents): State<Shared>, Path(subject): Path<String>) -> Response {
    let contents = contents.lock();
    let attached = contents.manifests.iter().filter(|(_, document)| document.is_attached_to(&subject));
    let entry = |(digest, document): (&String, &Document)| {
        let artifact_type = document.config.as_ref().map(|config| &config.media_type);
        json!({ "mediaType": document.media_type, "digest": digest, "size": document.bytes.len(), "artifactType": artifact_type })
    };
    let referrers = attached.map(entry).collect::<Vec<_>>();
    if contents.lists_referrers { Json(json!({ "schemaVersion": 2, "mediaType": MediaType::ImageIndex, "manifests": referrers })).into_response() } else { StatusCode::NOT_FOUND.into_response() }
}

async fn read_blob(State(contents): State<Shared>, Path(digest): Path<String>) -> Response {
    contents.lock().blobs.get(&digest).cloned().map_or_else(|| StatusCode::NOT_FOUND.into_response(), IntoResponse::into_response)
}

async fn start_upload(State(contents): State<Shared>) -> Response {
    let mut contents = contents.lock();
    let upload = contents.uploads.len();
    contents.uploads.insert(upload, Vec::new());
    (StatusCode::ACCEPTED, [(LOCATION, format!("/v2/apps/blobs/uploads/{upload}"))]).into_response()
}

async fn append(State(contents): State<Shared>, Path(upload): Path<usize>, body: Bytes) -> Response {
    contents.lock().uploads.entry(upload).or_default().extend_from_slice(&body);
    (StatusCode::ACCEPTED, [(LOCATION, format!("/v2/apps/blobs/uploads/{upload}"))]).into_response()
}

async fn finish_upload(State(contents): State<Shared>, Path(upload): Path<usize>, Query(query): Query<BTreeMap<String, String>>) -> Response {
    let (mut contents, digest) = (contents.lock(), query.get("digest").cloned().unwrap_or_default());
    let bytes = contents.uploads.get(&upload).cloned().unwrap_or_default();
    if sha256(&bytes).as_ref() != digest {
        return StatusCode::BAD_REQUEST.into_response();
    }
    contents.blobs.insert(digest.clone(), bytes);
    (StatusCode::CREATED, [(LOCATION, format!("/v2/apps/blobs/{digest}"))]).into_response()
}

fn client() -> Client { Client::new(AuthConfig::default()) }

fn holding(content: &'static str) -> impl FnOnce(&mut Layer<'_>) -> io::Result<()> + Send + Clone {
    move |files| {
        let mut header = tar::Header::new_gnu();
        header.set_size(content.len().try_into().map_err(io::Error::other)?);
        files.append_data(&mut header, "program", content.as_bytes())
    }
}

async fn published(registry: &Registry, platform: &str, content: &'static str) -> Outcome<PinnedImage> {
    let layout = Layout::pack(platforms::parse(platform).map(|platform| (platform, Config::default(), holding(content)))).await?;
    Ok(client().publish(&layout, &registry.named(content)).await?)
}

async fn attached(registry: &Registry, subject: &PinnedImage, content: &'static str) -> Outcome<PinnedImage> {
    let statement = Layout::artifact(MediaType::from(KIND), b"{}".to_vec(), [holding(content)]).await?;
    let statement = client().publish(&statement, &registry.named(content)).await?;
    Ok(client().attach(subject, &statement).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_promotion_takes_attestations_along_after_the_manifests_they_name() -> Outcome<()> {
    let (staging, production) = (Registry::start(true).await?, Registry::start(false).await?);
    let program = published(&staging, "linux/arm64", "program").await?;
    let provenance = attached(&staging, &program, "provenance").await?;
    let source = BTreeMap::from([("example.source".to_owned(), "main".to_owned())]);
    let image = client().join(&staging.named("built"), &[program.digest.clone(), provenance.digest.clone()], source.clone()).await?;
    let signature = attached(&staging, &image, "signature").await?;

    let target = production.named("stable");
    let released = client().copy(&image, &target).await?;
    let resolved = client().resolve(&target).await?;
    assert_eq!((&resolved.image, resolved.annotations), (&released, source));
    let unnamed = client().copy(&image, &production.named("stable").clone_with_digest(image.digest.to_string())).await?;
    assert_eq!(client().find(&production.named(image.digest.digest())).await?.map(|held| held.digest), Some(unnamed.digest), "a copy without a tag gets its digest as one");
    let referrers = client().referrers(&released, Some(KIND)).await?;
    assert_eq!(referrers.iter().map(Descriptor::digest).collect::<Vec<_>>(), [&signature.digest]);
    let index_of = |subject: &PinnedImage| format!("sha256-{}", subject.digest.digest());
    assert_eq!(
        production.tags(),
        BTreeSet::from(["stable".to_owned(), image.digest.digest().to_owned(), index_of(&image)]),
        "a list of referrers for the image alone, as its index names the provenance"
    );
    let written = production.contents.lock().written.iter().filter(|name| name.starts_with("sha256:")).cloned().counts();
    assert_eq!(written, [&program, &provenance, &image, &signature].into_iter().map(|image| (image.digest.to_string(), 1)).collect());
    Ok(())
}

#[tokio::test]
async fn a_cleanup_leaves_what_the_kept_image_the_filter_and_their_referrers_need() -> Outcome<()> {
    let registry = Registry::start(false).await?;
    let [former, current, shared, foreign] = [
        published(&registry, "linux/amd64", "former").await?,
        published(&registry, "linux/amd64", "current").await?,
        published(&registry, "linux/arm64", "shared").await?,
        published(&registry, "linux/amd64", "foreign").await?,
    ];
    let join = async |program: &PinnedImage| client().join(&registry.named("release"), &[program.digest.clone(), shared.digest.clone()], BTreeMap::new()).await;
    let (old, new) = (join(&former).await?, join(&current).await?);
    let (stale, signature) = (attached(&registry, &old, "stale").await?, attached(&registry, &new, "signature").await?);
    let everything = registry.contents.lock().manifests.keys().cloned().collect::<BTreeSet<_>>();

    let may_leave = |manifest: &StoredManifest| !manifest.tags.iter().any(|tag| ["foreign", "signature"].contains(&tag.as_str()));
    let removal = client().removal(&registry.named("release"), slice::from_ref(&new.digest), may_leave).await?;
    let planned = removal.manifests.iter().map(|manifest| manifest.digest.clone()).collect::<Vec<_>>();
    assert!([&former, &old, &stale].into_iter().all(|image| planned.contains(&image.digest)), "{removal:?}");
    assert!([&current, &shared, &foreign, &new, &signature].into_iter().all(|image| !planned.contains(&image.digest)), "{removal:?}");
    assert_eq!(registry.contents.lock().manifests.len(), everything.len(), "a plan deletes nothing");

    let removed = client().remove(removal).await?;
    assert_eq!(removed.iter().map(|manifest| &manifest.digest).collect::<HashSet<_>>(), planned.iter().collect());
    let left = registry.contents.lock().manifests.keys().cloned().collect::<BTreeSet<_>>();
    assert_eq!(left, everything.into_iter().filter(|digest| planned.iter().all(|gone| gone.as_ref() != digest)).collect());
    assert_eq!(client().referrers(&new, None).await?.iter().map(Descriptor::digest).collect::<Vec<_>>(), [&signature.digest]);
    Ok(())
}

#[tokio::test]
async fn a_registry_that_deletes_nothing_refuses_the_removal_and_the_rest_is_reported() -> Outcome<()> {
    let registry = Registry::start(false).await?;
    let (kept, image) = (published(&registry, "linux/amd64", "kept").await?, published(&registry, "linux/amd64", "unneeded").await?);
    registry.contents.lock().keeps_everything = true;
    let removal = client().removal(&registry.named("release"), &[kept.digest], |_| true).await?;
    let refused = client().remove(removal).await;
    assert_matches!(&refused, Err(failure @ RegistryError::Removal { left, .. }) if left.iter().eq([&image.digest]) && failure.kind() == ErrorKind::Unsupported, "{refused:?}");
    Ok(())
}

#[tokio::test]
async fn an_image_that_somebody_names_after_the_plan_stays_with_all_it_needs() -> Outcome<()> {
    let registry = Registry::start(false).await?;
    let [amd64, arm64, unneeded] = [published(&registry, "linux/amd64", "amd64").await?, published(&registry, "linux/arm64", "arm64").await?, published(&registry, "linux/amd64", "unneeded").await?];
    let removal = client().removal(&registry.named("release"), &[], |_| true).await?;
    assert_eq!(removal.manifests.len(), 3, "{removal:?}");
    let index = client().join(&registry.named("release"), slice::from_ref(&amd64.digest), BTreeMap::new()).await?;
    client().copy(&index, &registry.named("release")).await?;
    client().copy(&arm64, &registry.named("stable")).await?;
    let removed = client().remove(removal).await?;
    assert_eq!(removed.iter().map(|manifest| &manifest.digest).collect::<Vec<_>>(), [&unneeded.digest]);
    assert_eq!(registry.tags(), BTreeSet::from(["amd64", "arm64", "release", "stable"].map(str::to_owned)));
    Ok(())
}

#[tokio::test]
async fn a_kept_image_the_repository_lacks_ends_the_plan() -> Outcome<()> {
    let registry = Registry::start(false).await?;
    published(&registry, "linux/amd64", "unneeded").await?;
    let absent = client().removal(&registry.named("release"), &[sha256(b"another repository")], |_| true).await;
    assert_matches!(absent, Err(failure) if failure.kind() == ErrorKind::NotFound);
    Ok(())
}

#[tokio::test]
async fn a_tagged_manifest_that_cannot_be_read_ends_the_plan_as_what_it_names_is_unknown() -> Outcome<()> {
    let registry = Registry::start(false).await?;
    let image = published(&registry, "linux/amd64", "amd64").await?;
    let index = client().join(&registry.named("release"), slice::from_ref(&image.digest), BTreeMap::new()).await?;
    let index = client().copy(&index, &registry.named("release")).await?;
    registry.contents.lock().unreadable.insert(index.digest.to_string());
    let unread = client().removal(&registry.named("release"), &[], |_| true).await;
    assert_matches!(unread, Err(failure) if failure.kind() == ErrorKind::NotFound);
    Ok(())
}

#[tokio::test]
async fn an_index_of_one_platform_leaves_when_only_its_platform_is_kept() -> Outcome<()> {
    let registry = Registry::start(false).await?;
    let [amd64, arm64] = [published(&registry, "linux/amd64", "amd64").await?, published(&registry, "linux/arm64", "arm64").await?];
    let join = async |images: &[&PinnedImage]| client().join(&registry.named("release"), &images.iter().map(|image| image.digest.clone()).collect::<Vec<_>>(), BTreeMap::new()).await;
    let (former, current) = (join(&[&amd64]).await?, join(&[&amd64, &arm64]).await?);
    client().copy(&former, &registry.named("former")).await?;
    let removal = client().removal(&registry.named("release"), &[current.digest], |_| true).await?;
    assert_eq!(removal.manifests.iter().map(|manifest| &manifest.digest).collect::<Vec<_>>(), [&former.digest]);
    Ok(())
}

#[tokio::test]
async fn a_caller_finds_its_own_images_and_artifacts_by_an_annotation() -> Outcome<()> {
    let registry = Registry::start(false).await?;
    let owner = BTreeMap::from([("example.owner".to_owned(), "shop".to_owned())]);
    let foreign = published(&registry, "linux/amd64", "foreign").await?;
    let image = Layout::pack(platforms::parse("linux/amd64").map(|platform| (platform, Config::default(), holding("image")))).await?.annotated(owner.clone())?;
    let artifact = Layout::artifact(MediaType::from(KIND), b"{}".to_vec(), [holding("artifact")]).await?.annotated(owner.clone())?;
    let own = [client().publish(&image, &registry.named("image")).await?, client().publish(&artifact, &registry.named("artifact")).await?];
    let removal = client().removal(&registry.named("release"), &[], |manifest| manifest.annotations == owner).await?;
    assert_eq!(removal.refused.iter().map(|manifest| &manifest.digest).collect::<Vec<_>>(), [&foreign.digest], "what the caller refused is told apart from what it needs");
    client().remove(removal).await?;
    assert_eq!(registry.tags(), BTreeSet::from(["foreign".to_owned()]), "{own:?} beside {foreign}");
    Ok(())
}
