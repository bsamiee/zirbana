use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use http::header::{ETAG, IF_MATCH, LAST_MODIFIED};
use http::{HeaderValue, Method, Request, StatusCode};
use itertools::Itertools;
use jiff::Timestamp;
use jiff::fmt::rfc2822::DateTimePrinter;
use object_store::aws::AmazonS3Builder;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::time::{Instant, sleep};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zirbana::literal;
use zirbana::names::Name;
use zirbana::project::{Document, DocumentError, Project, Version};
use zirbana::reference::Address;
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Outcome, Reply, Shelf, online, reply};
use zirbana_deployment::DeploymentError;
use zirbana_deployment::host::{Engine, Host, Run};
use zirbana_deployment::inspection::{self, Decision, RepairReport};
use zirbana_deployment::plan::{Apps, Proposal};
use zirbana_deployment::retirement::{self, Selection};
use zirbana_deployment::rollout::Applied;
use zirbana_deployment::state::{ClaimStore, Snapshot};
use zirbana_state::{StateFailure, StateKey};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const IMAGE: &str = concat!(
    r#"{"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[{"mediaType":"application/vnd.oci.image.manifest.v1+json","#,
    r#""digest":"sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08","size":2,"platform":{"architecture":"amd64","os":"linux"}}]}"#
);

const LOGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\n\
    b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW\n\
    QyNTUxOQAAACBHEhGl9kClnpWZOQnAH4dQifDSibFsKFOJ9jQWa5G5HQAAAIgvCUljLwlJ\n\
    YwAAAAtzc2gtZWQyNTUxOQAAACBHEhGl9kClnpWZOQnAH4dQifDSibFsKFOJ9jQWa5G5HQ\n\
    AAAED6PGmZ+AaWVGsFoscAH0u5UBG98gbjz+uvb2DMI3a7q0cSEaX2QKWelZk5CcAfh1CJ\n\
    8NKJsWwoU4n2NBZrkbkdAAAAAAECAwQF\n\
    -----END OPENSSH PRIVATE KEY-----\n";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(super) enum Answer {
    Forbidden,
    Shown(fn(Value) -> Option<Value>),
    Stopping(CancellationToken),
}

#[derive(Debug, Default)]
struct Held {
    answers: BTreeMap<String, Answer>,
    is_garbling: bool,
    writes: Vec<String>,
    began: Option<Instant>,
    version: u64,
    records: BTreeMap<String, (u64, Timestamp, Bytes)>,
}

#[derive(Debug, Clone)]
pub(super) struct Supplier {
    shelf: Arc<Shelf>,
    held: Arc<Mutex<Held>>,
}

#[async_trait]
impl Cloud for Supplier {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let path = request.uri().path().trim_matches('/').to_owned();
        match path.split_once('/') {
            _ if path.contains("/manifests/") => reply(StatusCode::OK, IMAGE),
            _ if path == "state" => self.recorded("", &request),
            Some(("state", key)) => self.recorded(key, &request),
            _ if *request.method() == Method::GET => self.read(&path, request).await,
            _ => self.change(&path, request).await,
        }
    }

    async fn reset(&self) -> Outcome {
        *self.held() = Held { began: Some(Instant::now()), ..Held::default() };
        self.shelf.reset().await
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [OBJECTS]

impl Supplier {
    pub(super) async fn put(&self, kind: &str, stated: &Value) -> String {
        let made = self.ask(Method::POST, kind, stated).await.unwrap_or_default();
        made.as_object().and_then(|answer| answer.values().next()).map_or_default(id)
    }

    pub(super) async fn edit(&self, place: &str, stated: &Value) -> Option<Value> { self.ask(Method::PATCH, place, stated).await }

    pub(super) async fn all(&self, kind: &str) -> Vec<Value> {
        let listed = self.ask(Method::GET, kind, &Value::Null).await.unwrap_or_default();
        listed[kind].as_array().cloned().unwrap_or_default()
    }

    async fn ask(&self, method: Method, place: &str, stated: &Value) -> Option<Value> {
        let request = Request::builder().method(method).uri(format!("/v2/{place}")).body(stated.to_string().into()).ok()?;
        let answer = self.shelf.answer(request).await;
        answer.status().is_success().then(|| serde_json::from_slice(answer.body()).unwrap_or_default())
    }

    // --- [ANSWERS]

    pub(super) fn hide(&self, part: &str, answer: Answer) { drop(self.held().answers.insert(part.to_owned(), answer)); }

    pub(super) fn garble(&self, is_garbling: bool) { self.held().is_garbling = is_garbling; }

    pub(super) fn show(&self) { self.held().answers.clear(); }

    pub(super) fn writes(&self) -> Vec<String> { self.held().writes.clone() }

    fn held(&self) -> MutexGuard<'_, Held> { self.held.lock().unwrap_or_else(PoisonError::into_inner) }

    async fn read(&self, path: &str, request: Request<Bytes>) -> Reply {
        let truth = match path.rsplit_once("/actions/").and_then(|(_, action)| action.parse::<u64>().ok()) {
            Some(action) => reply(StatusCode::OK, json!({ "action": { "id": action, "status": "completed" } }).to_string()),
            None => self.shelf.answer(request).await,
        };
        let answer = self.held().answers.iter().find(|(part, _)| path.contains(part.as_str())).map(|(_, answer)| answer.clone());
        match answer {
            None => truth,
            Some(Answer::Forbidden) => reply(StatusCode::FORBIDDEN, "{}"),
            Some(Answer::Shown(show)) => shown(&truth, show),
            Some(Answer::Stopping(run)) => {
                run.cancel();
                truth
            }
        }
    }

    async fn change(&self, path: &str, request: Request<Bytes>) -> Reply {
        let stated = serde_json::from_slice::<Value>(request.body()).unwrap_or_default();
        let (verb, kind, place) = match path.split('/').collect::<Vec<_>>().as_slice() {
            [_, kind, id, "actions"] => (text(&stated["type"]), (*kind).to_owned(), format!("{kind}/{id}")),
            [.., kind] if *request.method() == Method::POST => ("POST".to_owned(), (*kind).to_owned(), String::new()),
            [.., kind, id] => (request.method().to_string(), (*kind).to_owned(), (*id).to_owned()),
            _ => <(String, String, String)>::default(),
        };
        let is_joined = verb == "DELETE" && kind == "vpcs" && self.all("vpc_peerings").await.iter().any(|peering| named(&peering["vpc_ids"]).contains(&place));
        self.held().writes.push(format!("{verb} {kind}"));
        let answer = match effect(&stated) {
            _ if is_joined => reply(StatusCode::FORBIDDEN, "{}"),
            Some(effect) => match self.edit(&place, &effect).await {
                Some(_) => reply(StatusCode::CREATED, json!({ "action": { "id": 1, "status": "completed" } }).to_string()),
                None => reply(StatusCode::NOT_FOUND, "{}"),
            },
            None => self.shelf.answer(request).await,
        };
        if self.held().is_garbling { reply(StatusCode::CREATED, "<html>") } else { answer }
    }

    // --- [RECORDS]

    fn recorded(&self, key: &str, request: &Request<Bytes>) -> Reply {
        let mut held = self.held();
        let known = held.records.get(key).cloned();
        let asked = request.headers().get(IF_MATCH).and_then(|version| version.to_str().ok()).map(str::to_owned);
        let is_current = asked == known.as_ref().map(|(version, ..)| version.to_string());
        let query = request.uri().query().unwrap_or_default();
        let listed = query.split('&').find_map(|part| part.strip_prefix("prefix=")).map(|prefix| prefix.replace("%2F", "/"));
        match (request.method().as_str(), listed) {
            ("GET", Some(prefix)) => {
                let keys = held.records.keys().filter(|key| key.starts_with(&prefix));
                let rows = keys.map(|key| format!("<Contents><Key>{key}</Key><Size>1</Size><LastModified>1970-01-01T00:00:00Z</LastModified></Contents>")).join("");
                reply(StatusCode::OK, format!("<ListBucketResult>{rows}</ListBucketResult>"))
            }
            ("GET", None) => known.map_or_else(|| reply(StatusCode::NOT_FOUND, ""), |(version, modified, bytes)| versioned(reply(StatusCode::OK, bytes), version, &modified)),
            ("PUT", _) if !is_current => reply(StatusCode::PRECONDITION_FAILED, ""),
            ("PUT", _) => {
                let modified = Timestamp::UNIX_EPOCH + held.began.map_or_default(|began| began.elapsed());
                held.version += 1;
                let version = held.version;
                held.records.insert(key.to_owned(), (version, modified, request.body().clone()));
                versioned(reply(StatusCode::OK, ""), version, &modified)
            }
            _ => {
                let body = String::from_utf8_lossy(request.body());
                let keys = body.split("<Key>").skip(1).filter_map(|part| Some(part.split_once("</Key>")?.0)).collect::<Vec<_>>();
                keys.iter().for_each(|key| drop(held.records.remove(*key)));
                let rows = keys.iter().map(|key| format!("<Deleted><Key>{key}</Key></Deleted>")).join("");
                reply(StatusCode::OK, format!("<DeleteResult>{rows}</DeleteResult>"))
            }
        }
    }
}

fn versioned(mut answer: Reply, version: u64, modified: &Timestamp) -> Reply {
    let modified = DateTimePrinter::new().timestamp_to_rfc9110_string(modified).ok().and_then(|text| HeaderValue::try_from(text).ok());
    answer.headers_mut().extend(modified.map(|modified| (LAST_MODIFIED, modified)).into_iter().chain([(ETAG, version.into())]));
    answer
}

fn shown(truth: &Reply, show: fn(Value) -> Option<Value>) -> Reply {
    let fields = serde_json::from_slice::<Map<String, Value>>(truth.body()).unwrap_or_default().into_iter().map(|(name, field)| {
        let field = match field {
            Value::Array(rows) => rows.into_iter().filter_map(show).collect(),
            field if matches!(name.as_str(), "links" | "meta") => field,
            field => show(field)?,
        };
        Some((name, field))
    });
    fields.collect::<Option<Value>>().map_or_else(|| reply(StatusCode::NOT_FOUND, "{}"), |body| reply(truth.status(), body.to_string()))
}

fn effect(stated: &Value) -> Option<Value> {
    match stated["type"].as_str()? {
        "attach" => Some(json!({ "droplet_ids": [stated["droplet_id"]] })),
        "detach" => Some(json!({ "droplet_ids": [] })),
        "assign" => Some(json!({ "droplet": { "id": stated["droplet_id"] } })),
        "resize" if stated["size"].is_string() => Some(json!({ "size_slug": stated["size"] })),
        "resize" => Some(json!({ "size_gigabytes": stated["size_gigabytes"] })),
        "power_on" => Some(json!({ "status": "active" })),
        "shutdown" | "power_off" => Some(json!({ "status": "off" })),
        _ => None,
    }
}

fn text(value: &Value) -> String { value.as_str().map_or_else(|| value.to_string(), str::to_owned) }

pub(super) fn id(object: &Value) -> String { text(if object["ip"].is_null() { &object["id"] } else { &object["ip"] }) }

pub(super) fn named(references: &Value) -> Vec<String> {
    references.as_array().map_or_else(|| Vec::from_iter((!references.is_null()).then(|| text(references))), |many| many.iter().map(text).collect())
}

pub(super) fn joined(held: Value, stated: Value) -> Value {
    let fields = |value: Value| if let Value::Object(fields) = value { fields } else { Map::new() };
    fields(held).into_iter().chain(fields(stated)).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

pub(super) struct Studio<'internet> {
    pub(super) supplier: Supplier,
    pub(super) internet: &'internet Internet,
    pub(super) environment: Name,
    pub(super) host: Host,
    store: ClaimStore,
    _home: TempDir,
}

pub(super) fn digitalocean() -> Shelf {
    Shelf::digitalocean(|objects| {
        for size in ["s-1vcpu-1gb", "s-2vcpu-2gb"] {
            let sold = json!({ "slug": size, "available": true, "regions": ["fra1"], "vcpus": 1, "memory": 1024, "disk": 25, "architecture": "x86_64" });
            objects.stock("sizes", &format!("sizes/{size}"), &sold);
        }
        objects.stock("regions", "regions/fra1", &json!({ "slug": "fra1", "available": true, "sizes": ["s-1vcpu-1gb", "s-2vcpu-2gb"] }));
        objects.stock("limits", "account/resource_limits", &json!([{ "resource": "droplet_count", "limit": 25 }]));
    })
}

pub(super) fn supplied(shelf: Shelf, run: impl AsyncFnOnce(&Studio<'_>) -> Outcome) -> Outcome {
    let (supplier, key) = (Supplier { shelf: Arc::new(shelf), held: Arc::default() }, StateKey::generate());
    let logins = ["ZIRBANA_MACHINE_OLD_KEY", "ZIRBANA_MACHINE_SPARE_KEY", "ZIRBANA_MACHINE_WEB_KEY"].map(|name| (name, Some(LOGIN)));
    let tokens = ["AZURE_ACCESS_TOKEN", "DIGITALOCEAN_TOKEN", "S3_ACCESS_KEY_ID", "S3_SECRET_ACCESS_KEY"].map(|name| (name, Some("token")));
    let variables = logins.into_iter().chain(tokens).chain([("ZIRBANA_ROOT_KEY", Some(key.expose_secret()))]).collect::<Vec<_>>();
    temp_env::with_vars(variables, || online(supplier.clone(), async |internet: &Internet| run(&Studio::open(internet, supplier, &key)?).await))
}

pub(super) fn machine(name: &str, stated: Value) -> Value {
    let droplet = joined(json!({ "size": "s-1vcpu-1gb", "region": "fra1" }), stated);
    json!({ "id": format!("machine:{name}"), "capacity": { "digitalocean.droplet": droplet }, "connection": { "host": { "hostKey": "none" } } })
}

impl<'internet> Studio<'internet> {
    fn open(internet: &'internet Internet, supplier: Supplier, key: &SecretString) -> Outcome<Self> {
        let home = TempDir::new()?;
        let host = Host {
            root: home.path().to_owned(),
            home: home.path().to_owned(),
            path: env::var_os("PATH").unwrap_or_default(),
            engine: Engine::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))?,
            auth_config: None,
            doppler_token: None,
            started: Timestamp::now(),
        };
        let bucket = AmazonS3Builder::new().with_bucket_name("state").with_region("local").with_endpoint(&internet.address).with_allow_http(true);
        let bucket = bucket.with_access_key_id("token").with_secret_access_key("token").build()?;
        let store = ClaimStore::new(bucket, &literal!(Name, "tools"), Some(key.expose_secret().parse()?));
        Ok(Self { supplier, internet, environment: literal!(Name, "production"), host, store, _home: home })
    }

    // --- [DECLARATIONS]

    pub(super) fn declared(&self, apps: &Value, stated: Value) -> Result<Document, DocumentError> {
        let production = joined(json!({ "id": "environment:production" }), stated);
        let state = json!({ "s3Compatible": { "bucket": "state", "endpoint": self.internet.address, "region": "local" } });
        let document = json!({ "schema": Version::VERSION, "backend": "tools", "state": state, "apps": apps, "environments": [production] });
        Project::from_json(document.to_string().as_bytes()).map(Project::into_document)
    }

    pub(super) fn empty(&self) -> Result<Document, DocumentError> { self.declared(&json!([]), json!({})) }

    // --- [RUNS]

    pub(super) async fn applied(&self, run: Run, document: &Document, apps: &Apps) -> Result<Applied, DeploymentError> {
        let proposal = Proposal::prepare(&run, document, &self.environment, apps, &self.host).await?;
        Box::pin(proposal.apply(&run, None)).await
    }

    pub(super) async fn apply(&self, document: &Document) -> Result<Applied, DeploymentError> {
        admitted(async || self.applied(Run::new("apply", Timestamp::now()), document, &Apps::new()).await).await
    }

    pub(super) async fn destroy(&self, document: &Document, data: &[&str]) -> Result<retirement::Applied, DeploymentError> {
        admitted(async || {
            let (run, state) = (Run::new("destroy", Timestamp::now()), self.store.read(&self.environment).await?);
            let is_held = |name: &&&str| state.records.iter().any(|(address, record)| address.to_string() == **name && !record.is_vacant());
            let data = data.iter().filter(is_held).map(|name| (*name).to_owned()).collect::<BTreeSet<_>>();
            let removal = retirement::plan(&run, document, &self.environment, &self.host, Selection::Obsolete { data }).await?;
            Box::pin(removal.apply(&run, document, &self.host)).await
        })
        .await
    }

    pub(super) async fn repair(&self, document: &Document) -> Result<RepairReport, DeploymentError> {
        admitted(async || inspection::repair(&Run::new("state repair", Timestamp::now()), document, &self.host, &self.environment, None).await).await
    }

    pub(super) async fn decide(&self, document: &Document, request: Uuid, object: Option<&str>) -> Result<Decision, DeploymentError> {
        admitted(async || inspection::decide(&Run::new("state settle", Timestamp::now()), document, &self.host, &self.environment, request, object).await).await
    }

    // --- [READS]

    pub(super) async fn state(&self) -> Result<Snapshot, StateFailure> { self.store.read(&self.environment).await }

    pub(super) async fn recorded(&self) -> Outcome<BTreeMap<String, Address>> {
        let state = self.state().await?;
        let held = state.records.keys().map(|address| Ok(state.held(address)?.map(|held| (held.identity.id, address.clone()))));
        held.filter_map(Result::transpose).collect::<Result<_, DeploymentError>>().map_err(Into::into)
    }
}

async fn admitted<T>(attempt: impl AsyncFn() -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
    loop {
        match attempt().await {
            Err(DeploymentError::Store(StateFailure::Held { .. })) => sleep(Duration::from_secs(20)).await,
            ended => break ended,
        }
    }
}
