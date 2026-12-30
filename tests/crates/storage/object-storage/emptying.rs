use core::ops::Bound;
use std::{collections::BTreeSet, sync::Arc, sync::nonpoison::Mutex};

use aws_sdk_s3::primitives::SdkBody;
use aws_smithy_runtime_api::client::http::{HttpConnector, HttpConnectorFuture, SharedHttpConnector, http_client_fn};
use aws_smithy_runtime_api::client::orchestrator::{HttpRequest, HttpResponse};
use http::{StatusCode, header::IF_MATCH};
use itertools::Itertools;
use rstest::rstest;
use zirbana_accounts::ProviderError;
use zirbana_object_storage::ObjectStorage;

use crate::documents::KEY;

// --- [FIXTURES] ------------------------------------------------------------------------

const OBJECTS: &str =
    "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>page</Key><ETag>\"one\"</ETag></Contents><Contents><Key>row</Key><ETag>\"two\"</ETag></Contents></ListBucketResult>";

const VERSIONS: &str = "<ListVersionsResult><IsTruncated>false</IsTruncated>\
    <Version><Key>page</Key><VersionId>v1</VersionId><ETag>\"one\"</ETag></Version>\
    <Version><Key>row</Key><VersionId>null</VersionId><ETag>\"two\"</ETag></Version>\
    <DeleteMarker><Key>page</Key><VersionId>v2</VersionId></DeleteMarker></ListVersionsResult>";

#[derive(Debug, Clone)]
struct Contents {
    versioning: &'static str,
    deletions: Arc<Mutex<Vec<String>>>,
}

impl HttpConnector for Contents {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        let body = request.body().bytes().and_then(|bytes| str::from_utf8(bytes).ok()).unwrap_or_default();
        let (path, query) = request.uri().split_once('?').unwrap_or((request.uri(), ""));
        let answer = match request.method() {
            "GET" if query.contains("versioning") => self.versioning,
            "GET" if query.contains("versions") => VERSIONS,
            "GET" if query.contains("uploads") => "<ListMultipartUploadsResult><IsTruncated>false</IsTruncated></ListMultipartUploadsResult>",
            "GET" => OBJECTS,
            "POST" => {
                let element = |object: &str, name: &str| {
                    object.split_once(&format!("<{name}>")).and_then(|(_, rest)| rest.split_once("</")).map_or_else(|| "-".to_owned(), |(text, _)| text.replace("&quot;", ""))
                };
                let objects = body.split("<Object>").skip(1).map(|object| ["Key", "VersionId", "ETag"].map(|name| element(object, name)).join(" "));
                self.deletions.lock().extend(objects.map(|object| format!("batch {object}")));
                "<DeleteResult/>"
            }
            _ => {
                let version = query.split('&').find_map(|part| part.strip_prefix("versionId=")).unwrap_or("-");
                let etag = request.headers().get(IF_MATCH).unwrap_or("-").replace('"', "");
                self.deletions.lock().push(format!("single {} {version} {etag}", path.rsplit('/').next().unwrap_or_default()));
                ""
            }
        };
        HttpConnectorFuture::ready(Ok(HttpResponse::new(StatusCode::OK.into(), SdkBody::from(answer))))
    }
}

#[derive(Debug, Clone)]
struct LargeBucket(Arc<Mutex<BTreeSet<String>>>);

impl HttpConnector for LargeBucket {
    fn call(&self, request: HttpRequest) -> HttpConnectorFuture {
        const PAGE: usize = 1_000;
        let body = request.body().bytes().and_then(|bytes| str::from_utf8(bytes).ok()).unwrap_or_default();
        let query = request.uri().split_once('?').map_or("", |(_, query)| query);
        let mut keys = self.0.lock();
        let answer = match request.method() {
            "GET" if query.contains("uploads") => "<ListMultipartUploadsResult><IsTruncated>false</IsTruncated></ListMultipartUploadsResult>".to_owned(),
            "GET" => {
                let start = query.split('&').find_map(|part| part.strip_prefix("continuation-token=")).map_or(Bound::Unbounded, Bound::Excluded);
                let page = keys.range::<str, _>((start, Bound::Unbounded)).take(PAGE).collect::<Vec<_>>();
                let contents = page.iter().format_with("", |key, write| write(&format_args!("<Contents><Key>{key}</Key><ETag>\"one\"</ETag></Contents>")));
                let next = page.get(PAGE - 1).map(|key| format!("<NextContinuationToken>{key}</NextContinuationToken>"));
                format!("<ListBucketResult><IsTruncated>{}</IsTruncated>{}{contents}</ListBucketResult>", next.is_some(), next.unwrap_or_default())
            }
            _ => {
                body.split("<Key>").skip(1).filter_map(|rest| rest.split_once("</Key>")).for_each(|(key, _)| _ = keys.remove(key));
                "<DeleteResult/>".to_owned()
            }
        };
        HttpConnectorFuture::ready(Ok(HttpResponse::new(StatusCode::OK.into(), SdkBody::from(answer))))
    }
}

const NEVER_VERSIONED: &str = "<VersioningConfiguration/>";
const VERSIONED: &str = "<VersioningConfiguration><Status>Enabled</Status></VersioningConfiguration>";

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::r2("https://0a1b.r2.cloudflarestorage.com", NEVER_VERSIONED, &["batch page - -", "batch row - -"])]
#[case::s3_without_versions("https://s3.eu-central-1.amazonaws.com", NEVER_VERSIONED, &["batch page - one", "batch row - two"])]
#[case::s3_with_versions("https://s3.eu-central-1.amazonaws.com", VERSIONED, &["batch page v1 -", "batch page v2 -", "single row null two"])]
#[case::a_store_of_unknown_make("https://store.example", NEVER_VERSIONED, &["single page - one", "single row - two"])]
#[tokio::test]
async fn an_emptied_bucket_loses_every_listed_object_and_nothing_written_since(#[case] url: &str, #[case] versioning: &'static str, #[case] want: &[&str]) -> Result<(), ProviderError> {
    let contents = Contents { versioning, deletions: Arc::default() };
    let shared = contents.clone();
    let client = http_client_fn(move |_, _| SharedHttpConnector::new(shared.clone()));
    ObjectStorage::from_url(url, "eu-central-1", KEY).configured(|config| config.http_client(client)).empty("files").await?;
    let mut deletions = contents.deletions.lock().clone();
    deletions.sort();
    assert_eq!(deletions, want, "{url}");
    Ok(())
}

#[tokio::test]
async fn a_bucket_of_more_objects_than_one_listing_holds_is_emptied_whole() -> Result<(), ProviderError> {
    let bucket = LargeBucket(Arc::new(Mutex::new((0..64_500).map(|number| format!("{number:06}")).collect())));
    let shared = bucket.clone();
    let client = http_client_fn(move |_, _| SharedHttpConnector::new(shared.clone()));
    ObjectStorage::from_url("https://0a1b.r2.cloudflarestorage.com", "auto", KEY).configured(|config| config.http_client(client)).empty("files").await?;
    assert_eq!(bucket.0.lock().first(), None, "keys that are left");
    Ok(())
}
