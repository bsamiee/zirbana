use std::{collections::BTreeMap, sync::Arc, sync::nonpoison::Mutex};

use async_trait::async_trait;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_types::SdkConfig;
use http::{Method, StatusCode};
use serde_json::{Value, json};
use zirbana_accounts::{Provider, http::parse};
use zirbana_accounts_tests::{Bytes, Cloud, Reply, Request, reply};
use zirbana_object_storage::servers::{Engine, Server};
use zirbana_object_storage::{ObjectStorage, REGION};

use crate::{BUCKET, KEY, STORE, client};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const NATIVE: &str = "native";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub(crate) struct BucketStore(Arc<Mutex<State>>);

#[derive(Debug, Default)]
struct State {
    documents: BTreeMap<String, String>,
    unread: Option<(String, StatusCode, &'static str)>,
    writes_left: Option<usize>,
}

impl BucketStore {
    pub(crate) fn with_documents<'document>(documents: impl IntoIterator<Item = (&'document str, String)>) -> Self {
        let documents = documents.into_iter().map(|(name, document)| (name.to_owned(), document)).collect();
        Self(Arc::new(Mutex::new(State { documents, ..State::default() })))
    }

    pub(crate) fn documents(&self) -> BTreeMap<String, String> { self.0.lock().documents.clone() }

    pub(crate) fn document(&self, name: &str) -> String { self.0.lock().documents.get(name).cloned().unwrap_or_default() }

    pub(crate) fn native(&self) -> Value { parse(self.document(NATIVE).as_bytes()).unwrap_or_default() }

    pub(crate) fn refuse(&self, document: &str, status: StatusCode, code: &'static str) { self.0.lock().unread = Some((document.to_owned(), status, code)); }

    pub(crate) fn stop_after(&self, writes: Option<usize>) { self.0.lock().writes_left = writes; }

    fn config(&self) -> SdkConfig {
        let store = self.clone();
        KEY.config(STORE, REGION).http_client(client(move |request| Some(store.respond(request)))).retry_config(RetryConfig::disabled()).build()
    }

    pub(crate) fn storage(&self) -> ObjectStorage { ObjectStorage::open(Provider::S3Compatible, &self.config()) }

    pub(crate) fn server(&self) -> Server { Server::new(Engine::Rustfs, &self.config()) }

    fn respond(&self, request: &Request<Bytes>) -> Reply {
        let body = str::from_utf8(request.body()).unwrap_or_default();
        let (method, path, query) = (request.method(), request.uri().path(), request.uri().query().unwrap_or_default());
        let mut state = self.0.lock();
        let (status, answer) = match path.split('/').nth(1) {
            Some("client") => (StatusCode::OK, state.cloudflare(method, path, body).to_string()),
            Some("b2api") => {
                let (status, answer) = state.backblaze(path, body);
                (status, answer.to_string())
            }
            _ if !state.admits(method) => (StatusCode::FORBIDDEN, fault("AccessDenied")),
            Some("") => (StatusCode::OK, format!("<ListAllMyBucketsResult><Buckets><Bucket><Name>{BUCKET}</Name></Bucket></Buckets></ListAllMyBucketsResult>")),
            Some("rustfs") => state.administration(method, path, body),
            _ => state.setting(method, query, body),
        };
        reply(status, answer)
    }
}

impl State {
    fn admits(&mut self, method: &Method) -> bool {
        let is_read = method.is_safe();
        let is_open = is_read || self.writes_left != Some(0);
        self.writes_left = self.writes_left.map(|left| left.saturating_sub(usize::from(!is_read)));
        is_open
    }

    fn contains(&self, name: &str, text: &str) -> bool { self.documents.get(name).is_some_and(|document| document.contains(text)) }

    fn administration(&mut self, method: &Method, path: &str, body: &str) -> (StatusCode, String) {
        match *method {
            Method::GET => (StatusCode::NOT_FOUND, fault("NoSuchKey")),
            _ => {
                self.documents.insert(path.to_owned(), body.to_owned());
                (StatusCode::OK, String::new())
            }
        }
    }

    fn setting(&mut self, method: &Method, query: &str, body: &str) -> (StatusCode, String) {
        let name = query.split(['&', '=']).next().unwrap_or_default();
        let missing = match name {
            "" | "versions" | "uploads" | "list-type" => None,
            "versioning" => Some((StatusCode::OK, "<VersioningConfiguration/>")),
            "policy" => Some((StatusCode::NOT_FOUND, "NoSuchBucketPolicy")),
            "lifecycle" => Some((StatusCode::NOT_FOUND, "NoSuchLifecycleConfiguration")),
            "cors" => Some((StatusCode::NOT_FOUND, "NoSuchCORSConfiguration")),
            "tagging" => Some((StatusCode::NOT_FOUND, "NoSuchTagSet")),
            "object-lock" => Some((StatusCode::NOT_FOUND, "ObjectLockConfigurationNotFoundError")),
            "publicAccessBlock" => Some((StatusCode::NOT_FOUND, "NoSuchPublicAccessBlockConfiguration")),
            _ => Some((StatusCode::NOT_IMPLEMENTED, "NotImplemented")),
        };
        let refused = self.unread.as_ref().filter(|(unread, ..)| unread == name && method == Method::GET).map(|(_, status, code)| (*status, *code));
        match (method, refused.or(missing), self.contradiction(name, body)) {
            (&Method::HEAD, ..) => (StatusCode::OK, String::new()),
            (_, None, _) => (StatusCode::OK, listing(name)),
            (_, Some((status, code)), _) if refused.is_some() => (status, fault(code)),
            (&Method::GET, Some((status, code)), _) => match self.documents.get(name) {
                Some(document) => (StatusCode::OK, document.clone()),
                None if status == StatusCode::OK => (status, code.to_owned()),
                None => (status, fault(code)),
            },
            (&Method::PUT, _, Some((status, code))) => (status, fault(code)),
            (&Method::PUT, _, None) => {
                self.documents.insert(name.to_owned(), body.to_owned());
                (StatusCode::OK, String::new())
            }
            _ => {
                self.documents.remove(name);
                (StatusCode::NO_CONTENT, String::new())
            }
        }
    }

    fn contradiction(&self, name: &str, body: &str) -> Option<(StatusCode, &'static str)> {
        match name {
            "versioning" if body.contains("Suspended") && self.documents.contains_key("object-lock") => Some((StatusCode::CONFLICT, "InvalidBucketState")),
            "object-lock" if !self.contains("versioning", "Enabled") => Some((StatusCode::CONFLICT, "InvalidBucketState")),
            "policy" if is_open(body) && self.contains("publicAccessBlock", "<BlockPublicPolicy>true") => Some((StatusCode::FORBIDDEN, "AccessDenied")),
            "lifecycle" if !body.contains("<Rule>") => Some((StatusCode::BAD_REQUEST, "MalformedXML")),
            "cors" if !body.contains("<CORSRule>") => Some((StatusCode::BAD_REQUEST, "MalformedXML")),
            "tagging" if !body.contains("<Tag>") => Some((StatusCode::BAD_REQUEST, "MalformedXML")),
            _ => None,
        }
    }

    fn cloudflare(&mut self, method: &Method, path: &str, body: &str) -> Value {
        let successful = |result: Value| json!({ "success": true, "result": result });
        let name = path.rsplit_once(BUCKET).map_or("", |(_, name)| name.trim_start_matches('/'));
        let missing = match name {
            "lock" => json!({ "rules": [] }),
            "domains/custom" => json!({ "domains": [] }),
            "domains/managed" => json!({ "domain": "pub-1.r2.dev", "enabled": false }),
            _ => json!({ "name": BUCKET, "creation_date": "2026-01-01T00:00:00Z" }),
        };
        if *method == Method::PUT {
            let mut document = self.documents.get(name).and_then(|document| parse::<Value>(document.as_bytes()).ok()).unwrap_or(missing);
            let changes = parse::<Value>(body.as_bytes()).unwrap_or_default();
            document.as_object_mut().into_iter().for_each(|fields| fields.extend(changes.as_object().cloned().unwrap_or_default()));
            self.documents.insert(name.to_owned(), document.to_string());
            return successful(json!({}));
        }
        successful(self.documents.get(name).and_then(|document| parse(document.as_bytes()).ok()).unwrap_or(missing))
    }

    fn backblaze(&mut self, path: &str, body: &str) -> (StatusCode, Value) {
        let mut native = self.documents.get(NATIVE).and_then(|document| parse::<Value>(document.as_bytes()).ok()).unwrap_or_default();
        match path.rsplit('/').next().unwrap_or_default() {
            "b2_authorize_account" => {
                let api = json!({ "apiUrl": "https://api004.backblazeb2.com", "s3ApiUrl": "https://s3.us-west-004.backblazeb2.com", "allowed": { "buckets": null } });
                (StatusCode::OK, json!({ "accountId": "account", "authorizationToken": "token", "apiInfo": { "storageApi": api } }))
            }
            "b2_list_buckets" => (StatusCode::OK, json!({ "buckets": [native] })),
            "b2_update_bucket" => {
                let mut changes = parse::<Value>(body.as_bytes()).unwrap_or_default();
                let is_locked = changes.get("fileLockEnabled").cloned();
                let retention = changes.get("defaultRetention").cloned();
                let lock = native.pointer_mut("/fileLockConfiguration/value").and_then(Value::as_object_mut);
                lock.into_iter().for_each(|lock| {
                    lock.extend(is_locked.clone().map(|enabled| ("isFileLockEnabled".to_owned(), enabled)));
                    lock.extend(retention.clone().map(|retention| ("defaultRetention".to_owned(), retention)));
                });
                let revision = native.get("revision").and_then(Value::as_u64).unwrap_or_default();
                changes.as_object_mut().into_iter().for_each(|fields| fields.extend([("revision".to_owned(), json!(revision + 1))]));
                native.as_object_mut().into_iter().for_each(|fields| fields.extend(changes.as_object().cloned().unwrap_or_default()));
                self.documents.insert(NATIVE.to_owned(), native.to_string());
                (StatusCode::OK, native)
            }
            _ => (StatusCode::NOT_FOUND, json!({ "code": "not_found", "status": 404, "message": "" })),
        }
    }
}

#[async_trait]
impl Cloud for BucketStore {
    async fn answer(&self, request: Request<Bytes>) -> Reply { self.respond(&request) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn fault(code: &str) -> String { format!("<Error><Code>{code}</Code></Error>") }

fn listing(name: &str) -> String {
    let root = match name {
        "versions" => "ListVersionsResult",
        "uploads" => "ListMultipartUploadsResult",
        _ => "ListBucketResult",
    };
    format!("<{root}><IsTruncated>false</IsTruncated></{root}>")
}

fn is_open(policy: &str) -> bool {
    let policy = parse::<Value>(policy.as_bytes()).unwrap_or_default();
    let statements = policy.get("Statement").and_then(Value::as_array).into_iter().flatten();
    statements.into_iter().any(|statement| statement.get("Effect") == Some(&json!("Allow")) && statement.get("Principal").is_some_and(|principal| principal.to_string().contains("\"*\"")))
}
