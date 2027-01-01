use core::ops::Bound;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use aws_sdk_s3::config::retry::RetryConfig;
use aws_types::SdkConfig;
use http::header::{CONTENT_LENGTH, ETAG, IF_MATCH, LAST_MODIFIED};
use http::{Method, Response, StatusCode};
use itertools::Itertools;
use jiff::Timestamp;
use zirbana_accounts_tests::{Bytes, Cloud, Reply, Request, reply};
use zirbana_object_storage::{Endpoint, ObjectStorage, REGION};
use zirbana_object_storage::{Engine, servers::Server};

use crate::{BUCKET, KEY, STORE, client};

// --- [TYPES] ---------------------------------------------------------------------------

type Fault = (StatusCode, &'static str);

#[derive(Debug, Clone, Copy)]
pub(crate) struct OpenUpload {
    pub(crate) key: &'static str,
    pub(crate) begun: Timestamp,
    pub(crate) received: Timestamp,
}

#[derive(Debug, Default)]
pub(crate) struct Contents {
    pub(crate) settings: BTreeMap<String, String>,
    pub(crate) objects: BTreeMap<String, &'static str>,
    pub(crate) uploads: BTreeMap<&'static str, OpenUpload>,
    pub(crate) unread: BTreeSet<&'static str>,
    pub(crate) replaced: Option<&'static str>,
    pub(crate) writes_left: Option<usize>,
    pub(crate) tags: &'static str,
    pub(crate) is_held: bool,
}

impl Contents {
    const ABSENT: Fault = (StatusCode::NOT_FOUND, "NoSuchKey");
    const DENIED: Fault = (StatusCode::FORBIDDEN, "AccessDenied");

    fn answer(&mut self, request: &Request<Bytes>) -> Result<Reply, Fault> {
        let (is_write, path) = (!request.method().is_safe(), request.uri().path().trim_start_matches('/'));
        (!is_write || self.writes_left != Some(0)).ok_or(Self::DENIED)?;
        self.writes_left = self.writes_left.map(|left| left - usize::from(is_write));
        let is_hosted = request.uri().host().is_some_and(|host| host.starts_with(BUCKET));
        match if is_hosted { (BUCKET, path) } else { path.split_once('/').unwrap_or((path, "")) } {
            ("", _) => Ok(found(format!("<ListAllMyBucketsResult><Buckets><Bucket><Name>{BUCKET}</Name></Bucket></Buckets></ListAllMyBucketsResult>"))),
            ("rustfs", _) if !is_write => Err(Self::ABSENT),
            ("rustfs", _) => {
                self.settings.insert(path.to_owned(), text(request).to_owned());
                Ok(found(""))
            }
            (_, "") => self.answer_for_bucket(request),
            (_, key) => self.answer_for_object(key, request),
        }
    }

    // --- [BUCKETS]

    fn answer_for_bucket(&mut self, request: &Request<Bytes>) -> Result<Reply, Fault> {
        let name = request.uri().query().unwrap_or_default().split(['&', '=']).next().unwrap_or_default();
        (*request.method() != Method::GET || !self.unread.contains(name)).ok_or(Self::DENIED)?;
        match name {
            "" => Ok(found("")),
            "list-type" | "versions" => Ok(found(self.list(name, asked(request, "continuation-token")))),
            "uploads" => {
                let uploads = self
                    .uploads
                    .iter()
                    .format_with("", |(id, OpenUpload { key, begun, .. }), write| write(&format_args!("<Upload><Key>{key}</Key><UploadId>{id}</UploadId><Initiated>{begun}</Initiated></Upload>")));
                Ok(found(format!("<ListMultipartUploadsResult><IsTruncated>false</IsTruncated>{uploads}</ListMultipartUploadsResult>")))
            }
            "delete" => {
                let objects = text(request).split("<Object>").skip(1).filter_map(|object| Some((element(object, "Key")?, element(object, "ETag"))));
                let errors = objects.filter_map(|(key, etag)| Some((key, self.delete(key, etag).err()?)));
                let errors = errors.format_with("", |(key, (_, code)), write| write(&format_args!("<Error><Key>{key}</Key><Code>{code}</Code></Error>")));
                Ok(found(format!("<DeleteResult>{errors}</DeleteResult>")))
            }
            _ => self.answer_for_setting(name, request),
        }
    }

    fn answer_for_setting(&mut self, name: &str, request: &Request<Bytes>) -> Result<Reply, Fault> {
        let missing = match name {
            "versioning" => "NoSuchBucket",
            "policy" => "NoSuchBucketPolicy",
            "lifecycle" => "NoSuchLifecycleConfiguration",
            "cors" => "NoSuchCORSConfiguration",
            "tagging" => "NoSuchTagSet",
            "object-lock" => "ObjectLockConfigurationNotFoundError",
            "publicAccessBlock" => "NoSuchPublicAccessBlockConfiguration",
            _ => return Err((StatusCode::NOT_IMPLEMENTED, "NotImplemented")),
        };
        match *request.method() {
            Method::GET => {
                let unversioned = (name == "versioning").then(|| "<VersioningConfiguration/>".to_owned());
                self.settings.get(name).cloned().or(unversioned).map(found).ok_or((StatusCode::NOT_FOUND, missing))
            }
            Method::PUT => {
                self.contradiction(name, text(request)).map_or(Ok(()), Err)?;
                self.settings.insert(name.to_owned(), text(request).to_owned());
                Ok(found(""))
            }
            _ => {
                self.settings.remove(name);
                Ok(reply(StatusCode::NO_CONTENT, ""))
            }
        }
    }

    fn contradiction(&self, name: &str, setting: &str) -> Option<Fault> {
        let has = |other: &str, text: &str| self.settings.get(other).is_some_and(|setting| setting.contains(text));
        match name {
            "versioning" if setting.contains("Suspended") && self.settings.contains_key("object-lock") => Some((StatusCode::CONFLICT, "InvalidBucketState")),
            "object-lock" if !has("versioning", "Enabled") => Some((StatusCode::CONFLICT, "InvalidBucketState")),
            "policy" if setting.contains(r#""Principal":"*""#) && has("publicAccessBlock", "<BlockPublicPolicy>true") => Some(Self::DENIED),
            "lifecycle" | "cors" | "tagging" if !["<Rule>", "<CORSRule>", "<Tag>"].iter().any(|item| setting.contains(item)) => Some((StatusCode::BAD_REQUEST, "MalformedXML")),
            _ => None,
        }
    }

    // --- [OBJECTS]

    fn list(&mut self, kind: &str, after: Option<&str>) -> String {
        const PAGE: usize = 1_000;
        let (listing, entry) = if kind == "versions" { ("ListVersionsResult", "Version") } else { ("ListBucketResult", "Contents") };
        let page = self.objects.range::<str, _>((after.map_or(Bound::Unbounded, Bound::Excluded), Bound::Unbounded)).take(PAGE).collect_vec();
        let entries = page.iter().format_with("", |(key, etag), write| write(&format_args!("<{entry}><Key>{key}</Key><VersionId>null</VersionId><ETag>\"{etag}\"</ETag></{entry}>")));
        let next = page.get(PAGE - 1).map(|(key, _)| format!("<NextContinuationToken>{key}</NextContinuationToken>"));
        let listed = format!("<{listing}><IsTruncated>{}</IsTruncated>{}{entries}</{listing}>", next.is_some(), next.as_deref().unwrap_or_default());
        self.objects.extend(self.replaced.take().map(|key| (key.to_owned(), "replaced")));
        listed
    }

    fn delete(&mut self, key: &str, etag: Option<&str>) -> Result<(), Fault> {
        let is_expected = self.objects.get(key).zip(etag).is_none_or(|(current, expected)| expected.contains(current));
        is_expected.ok_or((StatusCode::PRECONDITION_FAILED, "PreconditionFailed"))?;
        self.objects.remove(key);
        Ok(())
    }

    fn answer_for_object(&mut self, key: &str, request: &Request<Bytes>) -> Result<Reply, Fault> {
        match (request.method().as_str(), asked(request, "uploadId")) {
            ("DELETE", Some(id)) => {
                self.uploads.remove(id).ok_or((StatusCode::NOT_FOUND, "NoSuchUpload"))?;
                Ok(reply(StatusCode::NO_CONTENT, ""))
            }
            (_, Some(id)) => {
                let received = self.uploads.get(id).ok_or((StatusCode::NOT_FOUND, "NoSuchUpload"))?.received;
                let part = format!("<Part><PartNumber>1</PartNumber><LastModified>{received}</LastModified></Part>");
                Ok(found(format!("<ListPartsResult><IsTruncated>false</IsTruncated>{part}</ListPartsResult>")))
            }
            ("DELETE", None) => self.delete(key, request.headers().get(IF_MATCH).and_then(|etag| etag.to_str().ok())).map(|()| reply(StatusCode::NO_CONTENT, "")),
            (_, None) if asked(request, "tagging").is_some() => Ok(found(format!("<Tagging><TagSet>{}</TagSet></Tagging>", self.tags))),
            (method, None) => {
                self.objects.extend((method == "PUT").then(|| (key.to_owned(), "uploaded")));
                let etag = self.objects.get(key).ok_or(Self::ABSENT)?;
                let answer = Response::builder().header(CONTENT_LENGTH, 0).header(ETAG, format!("\"{etag}\"")).header(LAST_MODIFIED, "Sun, 06 Nov 1994 08:49:37 GMT").header("x-amz-version-id", "v1");
                let answer = answer.header("x-amz-object-lock-legal-hold", if self.is_held { "ON" } else { "OFF" });
                answer.body(Bytes::new()).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "InternalError"))
            }
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Store(Arc<Mutex<Contents>>);

impl Store {
    pub(crate) fn settings(&self) -> BTreeMap<String, String> { self.change(|contents| contents.settings.clone()) }
    pub(crate) fn objects(&self) -> BTreeMap<String, &'static str> { self.change(|contents| contents.objects.clone()) }

    pub(crate) fn change<T>(&self, change: impl FnOnce(&mut Contents) -> T) -> T { change(&mut self.0.lock()) }
    pub(crate) fn open(&self, url: &str) -> ObjectStorage { ObjectStorage::open(Endpoint::new(url, REGION).provider(), &self.config(url)) }
    pub(crate) fn server(&self) -> Server { Server::new(Engine::Rustfs, &self.config(STORE)) }

    fn config(&self, url: &str) -> SdkConfig {
        let store = self.clone();
        KEY.config(url, REGION).http_client(client(move |request| Some(store.respond(request)))).retry_config(RetryConfig::disabled()).build()
    }

    fn respond(&self, request: &Request<Bytes>) -> Reply {
        self.change(|contents| contents.answer(request)).unwrap_or_else(|(status, code)| {
            let body = if *request.method() == Method::HEAD { String::new() } else { format!("<Error><Code>{code}</Code></Error>") };
            reply(status, body)
        })
    }
}

impl From<Contents> for Store {
    fn from(contents: Contents) -> Self { Self(Arc::new(Mutex::new(contents))) }
}

#[async_trait]
impl Cloud for Store {
    async fn answer(&self, request: Request<Bytes>) -> Reply { self.respond(&request) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn found(body: impl Into<Bytes>) -> Reply { reply(StatusCode::OK, body) }
fn asked<'request>(request: &'request Request<Bytes>, name: &str) -> Option<&'request str> {
    request.uri().query()?.split('&').find_map(|pair| pair.strip_prefix(name)).map(|value| value.trim_start_matches('='))
}
fn text(request: &Request<Bytes>) -> &str { str::from_utf8(request.body()).unwrap_or_default() }
fn element<'xml>(xml: &'xml str, name: &str) -> Option<&'xml str> { xml.split_once(&format!("<{name}>")).and_then(|(_, rest)| rest.split_once("</")).map(|(text, _)| text) }
