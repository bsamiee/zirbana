use core::ops::Bound;
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use http::{Method, StatusCode, header::IF_MATCH};
use itertools::Itertools;
use rstest::rstest;
use zirbana_accounts::ProviderError;
use zirbana_accounts_tests::reply;
use zirbana_object_storage::ObjectStorage;

use crate::{BUCKET, R2, S3, STORE, asked, storage};

// --- [FIXTURES] ------------------------------------------------------------------------

type Objects = Arc<Mutex<BTreeMap<String, &'static str>>>;

fn element<'xml>(xml: &'xml str, name: &str) -> Option<&'xml str> { xml.split_once(&format!("<{name}>")).and_then(|(_, rest)| rest.split_once("</")).map(|(text, _)| text) }

fn bucket_with(url: &str, versioning: &'static str, keys: impl IntoIterator<Item = String>, replaced: Option<&'static str>) -> (ObjectStorage, Objects) {
    let objects = Arc::new(Mutex::new(keys.into_iter().map(|key| (key, "one")).collect::<BTreeMap<_, _>>()));
    let stored = Arc::clone(&objects);
    let delete = move |objects: &mut BTreeMap<String, &str>, key: &str, etag: Option<&str>| {
        let is_expected = objects.get(key).zip(etag).is_none_or(|(current, expected)| expected.contains(current));
        is_expected.then(|| objects.remove(key)).map(drop)
    };
    let storage = storage(url, move |request| {
        const PAGE: usize = 1_000;
        let mut objects = stored.lock();
        let body = str::from_utf8(request.body()).unwrap_or_default();
        Some(match *request.method() {
            Method::GET if asked(request, "versioning").is_some() => reply(StatusCode::OK, format!("<VersioningConfiguration>{versioning}</VersioningConfiguration>")),
            Method::GET if asked(request, "uploads").is_some() => reply(StatusCode::OK, "<ListMultipartUploadsResult><IsTruncated>false</IsTruncated></ListMultipartUploadsResult>"),
            Method::GET => {
                let start = asked(request, "continuation-token").map_or(Bound::Unbounded, Bound::Excluded);
                let page = objects.range::<str, _>((start, Bound::Unbounded)).take(PAGE).collect::<Vec<_>>();
                let (listing, object) = asked(request, "versions").map_or(("ListBucketResult", "Contents"), |_| ("ListVersionsResult", "Version"));
                let contents = page.iter().format_with("", |(key, etag), write| write(&format_args!("<{object}><Key>{key}</Key><VersionId>null</VersionId><ETag>\"{etag}\"</ETag></{object}>")));
                let next = page.get(PAGE - 1).map(|(key, _)| format!("<NextContinuationToken>{key}</NextContinuationToken>"));
                let listed = format!("<{listing}><IsTruncated>{}</IsTruncated>{}{contents}</{listing}>", next.is_some(), next.unwrap_or_default());
                objects.extend(replaced.map(|key| (key.to_owned(), "two")));
                reply(StatusCode::OK, listed)
            }
            Method::DELETE => {
                let etag = request.headers().get(IF_MATCH).and_then(|etag| etag.to_str().ok());
                let key = request.uri().path().rsplit('/').next().unwrap_or_default();
                delete(&mut objects, key, etag).map_or_else(|| reply(StatusCode::PRECONDITION_FAILED, "<Error><Code>PreconditionFailed</Code></Error>"), |()| reply(StatusCode::NO_CONTENT, ""))
            }
            _ => {
                let outdated = body
                    .split("<Object>")
                    .skip(1)
                    .filter_map(|object| element(object, "Key").map(|key| (key, element(object, "ETag"))))
                    .filter(|(key, etag)| delete(&mut objects, key, *etag).is_none());
                let errors = outdated.format_with("", |(key, _), write| write(&format_args!("<Error><Key>{key}</Key><Code>PreconditionFailed</Code></Error>"))).to_string();
                reply(StatusCode::OK, format!("<DeleteResult>{errors}</DeleteResult>"))
            }
        })
    });
    (storage, objects)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_bucket_of_more_objects_than_one_listing_holds_is_emptied_whole() -> Result<(), ProviderError> {
    let (storage, objects) = bucket_with(R2, "", (0..64_500).map(|number| format!("{number:06}")), None);
    storage.empty(BUCKET).await?;
    assert_eq!(objects.lock().first_key_value(), None, "keys that are left");
    Ok(())
}

#[rstest]
#[case::many_in_one_request(S3, "")]
#[case::one_in_each_request(STORE, "")]
#[case::without_a_version_of_its_own(S3, "<Status>Suspended</Status>")]
#[tokio::test]
async fn an_object_replaced_since_the_listing_outlasts_the_emptying_of_its_bucket(#[case] url: &str, #[case] versioning: &'static str) {
    let (storage, objects) = bucket_with(url, versioning, ["page", "row"].map(str::to_owned), Some("row"));
    let refused = storage.empty(BUCKET).await.err().and_then(|error| error.status());
    assert_eq!(refused, Some(StatusCode::PRECONDITION_FAILED), "the caller hears that the bucket is not empty");
    assert_eq!(*objects.lock(), BTreeMap::from([("row".to_owned(), "two")]));
}
