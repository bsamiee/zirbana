use core::{convert::identity, future::ready, time::Duration};
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use futures::FutureExt;
use google_cloud_gax::error::rpc::{Code, Status};
use google_cloud_gax::{error, options::RequestOptions, response};
use google_cloud_storage::model::{
    Bucket, DeleteObjectRequest, GetBucketRequest, GetObjectRequest, ListObjectsRequest, ListObjectsResponse, Object, UpdateObjectRequest, bucket, object::retention::Mode,
};
use google_cloud_storage::stub;
use http::{Response, StatusCode};
use jiff::Timestamp;
use serde_json::json;
use tokio::time::sleep;
use zirbana_accounts::{google, http::parse};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, google_key, online, reply};
use zirbana_backup::{Storage, StorageControl, Store};
use zirbana_backup_tests::{Archives, contents, keeps_the_contract};

use crate::{object_name, query};

// --- [TYPES] ---------------------------------------------------------------------------

type Answer<T> = Result<response::Response<T>, error::Error>;

#[derive(Debug, Default)]
struct State {
    objects: BTreeMap<String, (Object, Bytes)>,
    created: i64,
}

impl State {
    fn selected(&self, name: &str, generation: i64) -> Option<&(Object, Bytes)> { self.objects.get(name).filter(|(object, _)| [0, object.generation].contains(&generation)) }

    fn upload(&mut self, name: &str, is_guarded: bool, body: &Bytes) -> Result<Reply, StatusCode> {
        let [resource, contents] = parts(body).ok_or(StatusCode::BAD_REQUEST)?;
        let object = parse::<Object>(&resource).map_err(|_| StatusCode::BAD_REQUEST)?;
        object.retention.iter().all(|retention| retention.mode == "Locked".into()).ok_or(StatusCode::BAD_REQUEST)?;
        let size = i64::try_from(contents.len()).map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        (!is_guarded || !self.objects.contains_key(name)).ok_or(StatusCode::PRECONDITION_FAILED)?;
        self.created += 1;
        let lock = object.retention.clone().map(|retention| retention.set_mode(Mode::Locked));
        let object = object.set_name(name).set_generation(self.created).set_size(size).set_create_time(date(Timestamp::now())).set_or_clear_retention(lock);
        self.objects.insert(name.to_owned(), (object, contents));
        Ok(reply(StatusCode::OK, json!({ "name": name, "generation": self.created.to_string() }).to_string()))
    }

    fn download(&self, name: &str, generation: i64) -> Result<Reply, StatusCode> {
        let (object, contents) = self.selected(name, generation).ok_or(StatusCode::NOT_FOUND)?;
        let answer = Response::builder().header("x-goog-generation", object.generation).header("x-goog-metageneration", 1).header("x-goog-stored-content-length", contents.len());
        answer.body(contents.clone()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    }
}

#[derive(Debug, Clone, Default)]
struct GoogleBucket(Arc<Mutex<State>>);

#[async_trait]
impl Cloud for GoogleBucket {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (query, mut state) = (query(&request), self.0.lock());
        let answer = match query.get("name") {
            Some(name) => state.upload(name, query.contains_key("ifGenerationMatch"), request.body()),
            None => state.download(&object_name(&request), query.get("generation").and_then(|generation| generation.parse().ok()).unwrap_or_default()),
        };
        answer.unwrap_or_else(|status| reply(status, "{}"))
    }
}

impl stub::StorageControl for GoogleBucket {
    fn get_bucket(&self, _: GetBucketRequest, _: RequestOptions) -> impl Future<Output = Answer<Bucket>> + Send {
        ready(Ok(response::Response::from(Bucket::new().set_object_retention(bucket::ObjectRetention::new().set_enabled(true)))))
    }

    fn list_objects(&self, request: ListObjectsRequest, _: RequestOptions) -> impl Future<Output = Answer<ListObjectsResponse>> + Send {
        let listed = self.0.lock().objects.values().map(|(object, _)| object).filter(|object| object.name.starts_with(&request.prefix)).cloned().collect::<Vec<_>>();
        ready(Ok(response::Response::from(ListObjectsResponse::new().set_objects(listed))))
    }

    fn get_object(&self, request: GetObjectRequest, _: RequestOptions) -> impl Future<Output = Answer<Object>> + Send {
        ready(self.0.lock().selected(&request.object, request.generation).map(|(object, _)| response::Response::from(object.clone())).ok_or_else(|| refused(Code::NotFound)))
    }

    fn update_object(&self, request: UpdateObjectRequest, _: RequestOptions) -> impl Future<Output = Answer<Object>> + Send {
        let desired = request.object.unwrap_or_default();
        ready(match self.0.lock().objects.get_mut(&desired.name) {
            None => Err(refused(Code::NotFound)),
            Some((object, _)) if retained_until(object) > retained_until(&desired) => Err(refused(Code::PermissionDenied)),
            Some((object, _)) => {
                object.retention = desired.retention;
                Ok(response::Response::from(object.clone()))
            }
        })
    }

    fn delete_object(&self, request: DeleteObjectRequest, _: RequestOptions) -> impl Future<Output = Answer<()>> + Send {
        let mut state = self.0.lock();
        let is_locked = state.selected(&request.object, request.generation).map(|(object, _)| retained_until(object) > Some(date(Timestamp::now())));
        ready(match is_locked {
            None => Err(refused(Code::NotFound)),
            Some(true) => Err(refused(Code::PermissionDenied)),
            Some(false) => {
                state.objects.remove(&request.object);
                Ok(response::Response::from(()))
            }
        })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn date(time: Timestamp) -> google_cloud_wkt::Timestamp { google_cloud_wkt::Timestamp::clamp(time.as_second(), time.subsec_nanosecond()) }
fn retained_until(object: &Object) -> Option<google_cloud_wkt::Timestamp> { object.retention.as_ref().and_then(|retention| retention.retain_until_time) }
fn refused(code: Code) -> error::Error { error::Error::service(Status::default().set_code(code)) }

fn parts(body: &Bytes) -> Option<[Bytes; 2]> {
    let position = |bytes: &[u8], sought: &[u8]| bytes.windows(sought.len()).position(|window| window == sought);
    let boundary = [b"\r\n".as_slice(), body.get(..position(body, b"\r\n")?)?].concat();
    let part = |bytes: &Bytes| {
        let contents = bytes.slice(position(bytes, b"\r\n\r\n")? + 4..);
        let end = position(&contents, &boundary)?;
        Some((contents.slice(..end), contents.slice(end..)))
    };
    let (resource, following) = part(body)?;
    part(&following).map(|(contents, _)| [resource, contents])
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn at_google<C: Cloud + 'static>(line: impl FnOnce(GoogleBucket) -> C, run: impl AsyncFnOnce(Store) -> Outcome) -> Outcome {
    let bucket = GoogleBucket::default();
    online(line(bucket.clone()), async |_| {
        let account = google::Client::connect(google::Credential::ServiceAccount(&google_key("shop")?))?;
        let storage = Storage::builder().with_credentials(account.credentials()).build().await?;
        run(Store::google("archives", storage, StorageControl::from_stub::<GoogleBucket>(bucket))).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn google_keeps_the_contract() -> Outcome { at_google(identity, async |store| keeps_the_contract(store, &contents(200_000)).await) }

#[test]
fn a_save_to_google_outlasts_a_connection_that_breaks_after_minutes() -> Outcome {
    let breaking = |bucket: GoogleBucket| {
        bucket.interposed(1, |_, request| {
            let broken = async {
                sleep(Duration::from_mins(6)).await;
                reply(StatusCode::SERVICE_UNAVAILABLE, "{}")
            };
            query(request).contains_key("name").then(|| broken.boxed())
        })
    };
    at_google(breaking, async |store| Ok(Archives::new(store)?.saved([1]).await.map(drop)?))
}
