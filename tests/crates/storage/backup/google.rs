use core::sync::atomic::{AtomicUsize, Ordering};
use core::{convert::identity, future::ready, iter, mem::take, time::Duration};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use google_cloud_gax::error::rpc::{Code, Status};
use google_cloud_gax::{error, options::RequestOptions, response};
use google_cloud_storage::model::{Bucket, DeleteObjectRequest, GetBucketRequest, GetObjectRequest, ListObjectsRequest, ListObjectsResponse, Object, UpdateObjectRequest, bucket, object};
use google_cloud_storage::stub;
use http::header::{CONTENT_RANGE, LOCATION, RANGE};
use http::{Response, StatusCode};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::json;
use tokio::time::sleep;
use uuid::Uuid;
use zirbana_accounts::{google, http::parse};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, google_key, online, reply};
use zirbana_backup::{Capture, Need, Repository, RestorePoint, Storage, StorageControl, Store, Versions};
use zirbana_backup_tests::{a_cut_backup_keeps_what_it_reports, a_lock_starts_with_the_upload_and_never_gets_shorter, an_archive_keeps_its_first_contents, capture, contents, file, prune, subject};
use zirbana_faults::Failpoint;

use crate::{object_name, query, remaining};

// --- [FIXTURES] ------------------------------------------------------------------------

// --- [OBJECTS]

#[derive(Deserialize)]
struct Resource {
    #[serde(default)]
    metadata: HashMap<String, String>,
    retention: Option<Retention>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Retention {
    mode: RetentionMode,
    retain_until_time: Timestamp,
}

#[derive(Deserialize)]
enum RetentionMode {
    Unlocked,
    Locked,
}

impl From<Retention> for object::Retention {
    fn from(Retention { mode, retain_until_time }: Retention) -> Self {
        let mode = match mode {
            RetentionMode::Unlocked => object::retention::Mode::Unlocked,
            RetentionMode::Locked => object::retention::Mode::Locked,
        };
        Self::new().set_mode(mode).set_retain_until_time(date(retain_until_time))
    }
}

fn date(time: Timestamp) -> google_cloud_wkt::Timestamp { google_cloud_wkt::Timestamp::clamp(time.as_second(), time.subsec_nanosecond()) }

fn retained_until(object: &Object) -> Option<google_cloud_wkt::Timestamp> { object.retention.as_ref().and_then(|retention| retention.retain_until_time) }

type Answer<T> = Result<response::Response<T>, error::Error>;

fn refused(code: Code) -> error::Error { error::Error::service(Status::default().set_code(code)) }

// --- [BUCKET]

#[derive(Debug)]
struct Session {
    name: String,
    resource: Bytes,
    contents: Vec<u8>,
}

#[derive(Debug, Default)]
struct State {
    objects: BTreeMap<String, (Object, Bytes)>,
    sessions: BTreeMap<String, Session>,
    created: i64,
}

#[derive(Debug, Clone, Default)]
struct GoogleBucket(Arc<Mutex<State>>);

impl State {
    fn selected(&self, name: &str, generation: i64) -> Option<&(Object, Bytes)> { self.objects.get(name).filter(|(object, _)| [0, object.generation].contains(&generation)) }

    fn describe(&self, name: &str) -> Result<Reply, StatusCode> {
        let (object, _) = self.selected(name, 0).ok_or(StatusCode::NOT_FOUND)?;
        Ok(reply(StatusCode::OK, json!({ "name": name, "generation": object.generation.to_string() }).to_string()))
    }

    fn store(&mut self, name: &str, resource: &[u8], contents: Bytes) -> Result<Reply, StatusCode> {
        let Resource { metadata, retention } = parse(resource).map_err(|_| StatusCode::BAD_REQUEST)?;
        let size = i64::try_from(contents.len()).map_err(|_| StatusCode::PAYLOAD_TOO_LARGE)?;
        (!self.objects.contains_key(name)).ok_or(StatusCode::PRECONDITION_FAILED)?;
        self.created += 1;
        let object = Object::new().set_name(name).set_generation(self.created).set_size(size).set_metadata(metadata).set_create_time(date(Timestamp::now())).set_or_clear_retention(retention);
        self.objects.insert(name.to_owned(), (object, contents));
        self.describe(name)
    }

    fn upload(&mut self, name: &str, body: &Bytes) -> Result<Reply, StatusCode> {
        let position = |bytes: &[u8], sought: &[u8]| bytes.windows(sought.len()).position(|window| window == sought);
        let part = |bytes: &Bytes| position(bytes, b"\r\n\r\n").map(|end| bytes.slice(end + 4..));
        let boundary = position(body, b"\r\n").map(|end| [b"\r\n".as_slice(), body.slice(..end).as_ref()].concat()).ok_or(StatusCode::BAD_REQUEST)?;
        let resource = part(body).ok_or(StatusCode::BAD_REQUEST)?;
        let end = position(&resource, &boundary).ok_or(StatusCode::BAD_REQUEST)?;
        let contents = part(&resource.slice(end..)).ok_or(StatusCode::BAD_REQUEST)?;
        let length = position(&contents, &boundary).ok_or(StatusCode::BAD_REQUEST)?;
        self.store(name, &resource.slice(..end), contents.slice(..length))
    }

    fn begin(&mut self, name: &str, resource: &Bytes) -> Result<Reply, StatusCode> {
        let id = Uuid::new_v4().to_string();
        let location = format!("https://storage.googleapis.com/upload/storage/v1/b/archives/o?uploadType=resumable&upload_id={id}");
        self.sessions.insert(id, Session { name: name.to_owned(), resource: resource.clone(), contents: Vec::new() });
        Response::builder().header(LOCATION, location).body(Bytes::new()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    }

    fn resume(&mut self, id: &str, request: &Request<Bytes>) -> Result<Reply, StatusCode> {
        let range = request.headers().get(CONTENT_RANGE).and_then(|range| range.to_str().ok()?.strip_prefix("bytes ")?.split_once('/')).ok_or(StatusCode::BAD_REQUEST)?;
        let Session { name, resource, contents } = self.sessions.get_mut(id).ok_or(StatusCode::NOT_FOUND)?;
        let first = range.0.split_once('-').and_then(|(first, _)| first.parse::<usize>().ok());
        first.is_none_or(|first| first == contents.len()).ok_or(StatusCode::BAD_REQUEST)?;
        contents.extend_from_slice(request.body());
        let (name, length) = (name.clone(), contents.len());
        match range.1.parse::<usize>() {
            _ if self.objects.contains_key(&name) => self.describe(&name),
            Ok(total) if total == length => {
                let (resource, contents) = (resource.clone(), take(contents));
                self.store(&name, &resource, contents.into())
            }
            _ => {
                let incomplete = Response::builder().status(StatusCode::PERMANENT_REDIRECT);
                let incomplete = length.checked_sub(1).into_iter().fold(incomplete, |answer, last| answer.header(RANGE, format!("bytes=0-{last}")));
                incomplete.body(Bytes::new()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
            }
        }
    }

    fn download(&self, name: &str, generation: i64) -> Result<Reply, StatusCode> {
        let (object, contents) = self.selected(name, generation).ok_or(StatusCode::NOT_FOUND)?;
        let answer = Response::builder().header("x-goog-generation", object.generation).header("x-goog-metageneration", 1).header("x-goog-stored-content-length", contents.len());
        answer.body(contents.clone()).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
    }
}

#[async_trait]
impl Cloud for GoogleBucket {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let (query, mut state) = (query(&request), self.0.lock());
        let answer = match (query.get("upload_id"), query.get("name"), query.get("uploadType").map(String::as_str)) {
            (Some(session), ..) => state.resume(session, &request),
            (None, Some(name), Some("resumable")) => state.begin(name, request.body()),
            (None, Some(name), _) => state.upload(name, request.body()),
            (None, None, _) => state.download(&object_name(&request), query.get("generation").and_then(|generation| generation.parse().ok()).unwrap_or_default()),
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

// --- [CONNECTION]

#[derive(Debug)]
struct BreakingLine {
    bucket: GoogleBucket,
    uploads: AtomicUsize,
}

#[async_trait]
impl Cloud for BreakingLine {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_contents = request.headers().get(CONTENT_RANGE).is_some_and(|range| !range.as_bytes().starts_with(b"bytes */"));
        let received = match is_contents.then(|| self.uploads.fetch_add(1, Ordering::Relaxed)) {
            Some(0) => {
                sleep(Duration::from_mins(6)).await;
                let (head, body) = request.into_parts();
                Request::from_parts(head, body.slice(..body.len() / 2))
            }
            Some(1) => request,
            _ => return self.bucket.answer(request).await,
        };
        drop(self.bucket.answer(received).await);
        reply(StatusCode::SERVICE_UNAVAILABLE, "{}")
    }
}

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
fn google_keeps_the_first_contents_and_the_lock_of_an_archive() -> Outcome {
    at_google(identity, async |store| {
        an_archive_keeps_its_first_contents("sequence", store.clone()).await?;
        a_cut_backup_keeps_what_it_reports(&Failpoint::off(), "kept", store.clone(), store.clone(), &contents(200_000)).await?;
        a_lock_starts_with_the_upload_and_never_gets_shorter(store, b"archive").await
    })
}

#[test]
fn an_upload_to_google_goes_on_where_its_connection_broke() -> Outcome {
    at_google(|bucket| BreakingLine { bucket, uploads: AtomicUsize::new(0) }, async |store| a_lock_starts_with_the_upload_and_never_gets_shorter(store, &contents(17 << 20)).await)
}

#[test]
fn an_archive_expires_once_its_lock_has_ended() -> Outcome {
    at_google(identity, async |store| {
        let (repository, orders, source) = (Repository::new(store, "expiring"), subject("orders"), file(b"archive")?);
        let (now, day) = (Timestamp::now(), SignedDuration::from_hours(24));
        let save = async |second, retain_until| {
            let captured = Timestamp::UNIX_EPOCH + SignedDuration::from_secs(second);
            repository.save(Capture { captured, retain_until, ..capture(&orders, Uuid::new_v4(), source.path()) }).await
        };
        let [ended, locked, newest] = [save(1, Some(now - day)).await?, save(2, Some(now + day)).await?, save(3, None).await?];
        let pruned = prune(&repository, &orders, Duration::ZERO).await?;
        let held = locked.hold.map(|hold| remaining(&locked, Need::Held(hold)));
        assert_eq!(pruned.expired, [RestorePoint::from(&ended)]);
        assert_eq!(pruned.remaining, iter::once(remaining(&newest, Need::Recent)).chain(held).collect::<Vec<_>>());
        assert_eq!(repository.list(Some(&orders), Versions::Current).await?.archives, [newest, locked]);
        Ok(())
    })
}
