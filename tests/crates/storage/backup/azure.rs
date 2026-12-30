use core::{assert_matches, error::Error, fmt, time::Duration};
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use http::header::{CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_MATCH, IF_NONE_MATCH, RANGE};
use http::{HeaderMap, HeaderName, HeaderValue, Response, StatusCode, response};
use jiff::Timestamp;
use jiff::fmt::rfc2822::{DateTimeParser, DateTimePrinter};
use uuid::Uuid;
use zirbana_accounts::{ProviderError, Refusal, azure};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, online, reply, swept};
use zirbana_backup::{ArchiveId, Capture, Hold, Need, Repository, RepositoryError, RestorePoint, Store, Versions};
use zirbana_backup_tests::{a_cut_backup_keeps_what_it_reports, a_lock_starts_with_the_upload_and_never_gets_shorter, an_archive_keeps_its_first_contents, capture, contents, file, prune, subject};
use zirbana_faults::{Failpoint, Fault};

use crate::{object_name, query, remaining, scheduled};

// --- [VALUES] --------------------------------------------------------------------------

const MISSING: (StatusCode, &str) = (StatusCode::NOT_FOUND, "BlobNotFound");
const LOCKED_UNTIL: &str = "x-ms-immutability-policy-until-date";
const SEVERAL_BLOCKS: usize = 9 << 20;

// --- [FIXTURES] ------------------------------------------------------------------------

type Refused = (StatusCode, &'static str);

#[derive(Debug)]
struct Version {
    headers: HeaderMap,
    contents: Bytes,
}

#[derive(Debug, Default)]
struct Blob {
    versions: BTreeMap<String, Version>,
    current: Option<String>,
    blocks: BTreeMap<String, Bytes>,
}

#[derive(Debug)]
struct State {
    blobs: BTreeMap<String, Blob> = BTreeMap::new(),
    created: u32 = 0,
    can_delete_versions: bool = true,
    late_lock: Option<HeaderValue> = None,
}

#[derive(Debug, Clone)]
struct Container(Arc<Mutex<State>>);

fn declared(request: &Request<Bytes>) -> HeaderMap {
    const DECLARED: [&str; 2] = ["x-ms-meta-", "x-ms-immutability-policy-"];
    let declared = request.headers().iter().filter(|(name, _)| DECLARED.iter().any(|prefix| name.as_str().starts_with(prefix)));
    declared.map(|(name, value)| (name.clone(), value.clone())).collect()
}

fn locked_until(headers: &HeaderMap) -> Option<Timestamp> { headers.get(LOCKED_UNTIL).and_then(|date| DateTimeParser::new().parse_timestamp(date).ok()) }

fn etag(version: &str) -> String { format!("\"{version}\"") }

fn built(answer: response::Builder, body: Bytes) -> Result<Reply, Refused> { answer.body(body).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "InternalError")) }

fn partial(request: &Request<Bytes>, contents: &Bytes) -> Result<Reply, Refused> {
    let range = request.headers().get(RANGE).and_then(|range| range.to_str().ok()?.strip_prefix("bytes=")?.split_once('-'));
    match range.and_then(|(first, last)| Some((first.parse::<usize>().ok()?, last.parse::<usize>().ok()?))) {
        None => Ok(reply(StatusCode::OK, contents.clone())),
        Some((first, _)) if first >= contents.len() => Err((StatusCode::RANGE_NOT_SATISFIABLE, "InvalidRange")),
        Some((first, last)) => {
            let end = contents.len().min(last + 1);
            built(Response::builder().status(StatusCode::PARTIAL_CONTENT).header(CONTENT_RANGE, format!("bytes {first}-{}/{}", end - 1, contents.len())), contents.slice(first..end))
        }
    }
}

impl State {
    fn store(&mut self, name: String, request: &Request<Bytes>, contents: Bytes) -> Result<Reply, Refused> {
        let blob = self.blobs.entry(name).or_default();
        (blob.current.is_none() || !request.headers().contains_key(IF_NONE_MATCH)).ok_or((StatusCode::CONFLICT, "BlobAlreadyExists"))?;
        self.created += 1;
        let id = format!("2026-12-29T00:00:00.{:07}Z", self.created);
        blob.blocks.clear();
        blob.versions.insert(id.clone(), Version { headers: declared(request), contents });
        blob.current = Some(id.clone());
        built(Response::builder().status(StatusCode::CREATED).header(ETAG, etag(&id)).header("x-ms-version-id", id), Bytes::new())
    }

    fn list(&self, prefix: &str, has_versions: bool) -> Result<Reply, Refused> {
        let created = DateTimePrinter::new().timestamp_to_rfc9110_string(&Timestamp::now()).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "InternalError"))?;
        let listed = fmt::from_fn(|out| {
            let mut versions =
                self.blobs.iter().filter(|(name, _)| name.starts_with(prefix)).flat_map(|(name, blob)| blob.versions.keys().map(move |id| (name, id, blob.current.as_ref() == Some(id))));
            versions.try_for_each(|(name, id, is_current)| match (is_current, has_versions) {
                (false, false) => Ok(()),
                (_, true) => write!(out, "<Blob><Name>{name}</Name><VersionId>{id}</VersionId><Properties><Creation-Time>{created}</Creation-Time></Properties></Blob>"),
                (true, false) => write!(out, "<Blob><Name>{name}</Name><Properties><Creation-Time>{created}</Creation-Time></Properties></Blob>"),
            })
        });
        Ok(reply(StatusCode::OK, format!("<EnumerationResults><Blobs>{listed}</Blobs></EnumerationResults>")))
    }

    fn delete(&mut self, name: &str, request: &Request<Bytes>, version: Option<&String>) -> Result<Reply, Refused> {
        let blob = self.blobs.get_mut(name).ok_or(MISSING)?;
        match version {
            Some(_) if !self.can_delete_versions => Err((StatusCode::FORBIDDEN, "AuthorizationPermissionMismatch")),
            Some(id) if blob.current.as_ref() == Some(id) => Err((StatusCode::FORBIDDEN, "OperationNotAllowedOnRootBlob")),
            Some(id) if blob.versions.get(id).is_some_and(|version| locked_until(&version.headers) > Some(Timestamp::now())) => Err((StatusCode::CONFLICT, "BlobImmutableDueToPolicy")),
            Some(id) => blob.versions.remove(id).map(|_| reply(StatusCode::ACCEPTED, "")).ok_or(MISSING),
            None => {
                let current = blob.current.as_deref().map(etag).ok_or(MISSING)?;
                request.headers().get(IF_MATCH).is_none_or(|expected| *expected == current).ok_or((StatusCode::PRECONDITION_FAILED, "ConditionNotMet"))?;
                let retired = blob.current.take().and_then(|id| blob.versions.get_mut(&id)).ok_or(MISSING)?;
                retired.headers.extend(self.late_lock.take().map(|until| (HeaderName::from_static(LOCKED_UNTIL), until)));
                Ok(reply(StatusCode::ACCEPTED, ""))
            }
        }
    }

    fn respond(&mut self, request: &Request<Bytes>) -> Result<Reply, Refused> {
        let (query, name) = (query(request), object_name(request));
        let version = query.get("versionid");
        match (request.method().as_str(), query.get("comp").or_else(|| query.get("restype")).map(String::as_str)) {
            (_, Some("container")) => built(Response::builder().header("x-ms-immutable-storage-with-versioning-enabled", "true"), Bytes::new()),
            (_, Some("list")) => self.list(query.get("prefix").map_or("", String::as_str), query.get("include").is_some_and(|include| include.contains("versions"))),
            ("PUT", Some("immutabilityPolicies")) => {
                let blob = self.blobs.get_mut(&name).ok_or(MISSING)?;
                let id = version.or(blob.current.as_ref()).cloned().ok_or(MISSING)?;
                let Version { headers, .. } = blob.versions.get_mut(&id).ok_or(MISSING)?;
                let policy = declared(request);
                (locked_until(&policy) >= locked_until(headers)).ok_or((StatusCode::CONFLICT, "BlobImmutableDueToPolicy"))?;
                headers.extend(policy);
                Ok(reply(StatusCode::OK, ""))
            }
            ("PUT", Some("block")) => {
                let id = query.get("blockid").cloned().ok_or((StatusCode::BAD_REQUEST, "MissingRequiredQueryParameter"))?;
                self.blobs.entry(name).or_default().blocks.insert(id, request.body().clone());
                Ok(reply(StatusCode::CREATED, ""))
            }
            ("PUT", Some("blocklist")) => {
                let listed = str::from_utf8(request.body()).unwrap_or_default().split("<Latest>").filter_map(|block| block.split_once("</Latest>"));
                let blocks = self.blobs.get(&name).map(|blob| &blob.blocks).ok_or(MISSING)?;
                let contents = listed.map(|(id, _)| blocks.get(id).map(AsRef::as_ref)).collect::<Option<Vec<&[u8]>>>().ok_or((StatusCode::BAD_REQUEST, "InvalidBlockList"))?.concat();
                self.store(name, request, contents.into())
            }
            ("PUT", _) => self.store(name, request, request.body().clone()),
            ("DELETE", _) => self.delete(&name, request, version),
            (method, _) => {
                let blob = self.blobs.get(&name).ok_or(MISSING)?;
                let (id, Version { headers, contents }) = version.or(blob.current.as_ref()).and_then(|id| blob.versions.get_key_value(id)).ok_or(MISSING)?;
                let mut answer = match method {
                    "HEAD" => built(Response::builder().header(CONTENT_LENGTH, contents.len()), Bytes::new())?,
                    _ => partial(request, contents)?,
                };
                let is_current = blob.current.as_ref() == Some(id);
                let described = built(Response::builder().header(ETAG, etag(id)).header("x-ms-version-id", id).header("x-ms-is-current-version", is_current.to_string()), Bytes::new())?;
                answer.headers_mut().extend(headers.clone());
                answer.headers_mut().extend(described.into_parts().0.headers);
                Ok(answer)
            }
        }
    }
}

#[async_trait]
impl Cloud for Container {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        self.0.lock().respond(&request).unwrap_or_else(|(status, code)| {
            let mut answer = reply(status, format!("<?xml version=\"1.0\" encoding=\"utf-8\"?><Error><Code>{code}</Code></Error>"));
            answer.headers_mut().insert("x-ms-error-code", HeaderValue::from_static(code));
            answer
        })
    }

    async fn reset(&self) -> Outcome {
        *self.0.lock() = State { .. };
        Ok(())
    }
}

fn at_azure(run: impl AsyncFnOnce(&Internet, Container, Store) -> Outcome) -> Outcome {
    let container = Container(Arc::new(Mutex::new(State { .. })));
    online(container.clone(), async |internet| {
        let account = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        run(internet, container, Store::azure(&account.blob_endpoint("shop"), "archives", account.credential())?).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn azure_keeps_the_first_contents_and_the_lock_of_an_archive() -> Outcome {
    at_azure(async |_, _, store| {
        an_archive_keeps_its_first_contents("sequence", store.clone()).await?;
        a_cut_backup_keeps_what_it_reports(&Failpoint::off(), "kept", store.clone(), store.clone(), &contents(SEVERAL_BLOCKS)).await?;
        for contents in [contents(9), contents(SEVERAL_BLOCKS)] {
            a_lock_starts_with_the_upload_and_never_gets_shorter(store.clone(), &contents).await?;
        }
        Ok(())
    })
}

#[test]
fn a_deletion_at_azure_killed_after_any_request_is_finished_by_the_next_run() -> Outcome {
    at_azure(async |internet, _, store| {
        let killed = async |point: &Arc<Failpoint>| {
            internet.reset().await?;
            let (repository, orders, source) = (Repository::new(store.clone(), "killed"), subject("orders"), file(b"archive")?);
            let save = async |slot| repository.save(scheduled(&orders, slot, source.path())).await;
            let [_, newest] = [save(1).await?, save(2).await?];
            let ended = internet.losing(point, Loss::Closed, point.run(prune(&repository, &orders, Duration::ZERO))).await;
            let pruned = prune(&repository, &orders, Duration::ZERO).await?;
            assert_matches!(pruned.findings.as_slice(), [], "the run after {point}, which left {ended:?}");
            assert_eq!(repository.list(Some(&orders), Versions::All).await?.archives, [newest], "versions after {point}");
            Ok::<_, Box<dyn Error>>(())
        };
        swept(Fault::CrashAfter, killed).await
    })
}

#[test]
fn a_login_that_may_delete_no_versions_at_azure_hides_no_archive() -> Outcome {
    at_azure(async |_, container, store| {
        let (repository, orders, source) = (Repository::new(store, "denied"), subject("orders"), file(b"archive")?);
        let save = async |slot| repository.save(scheduled(&orders, slot, source.path())).await;
        let [older, newest] = [save(1).await?, save(2).await?];
        container.0.lock().can_delete_versions = false;
        let refused = prune(&repository, &orders, Duration::ZERO).await?;
        assert_matches!(refused.findings.as_slice(), [RepositoryError::Overdue { archive, .. }] if *archive == ArchiveId::from(&older));
        assert_eq!(repository.list(Some(&orders), Versions::Current).await?.archives, [&newest, &older].map(Clone::clone));
        container.0.lock().can_delete_versions = true;
        assert_matches!(prune(&repository, &orders, Duration::ZERO).await?.findings.as_slice(), []);
        assert_eq!(repository.list(Some(&orders), Versions::All).await?.archives, [newest]);
        Ok(())
    })
}

#[test]
fn an_archive_locked_while_azure_deletes_it_is_reported_as_held_until_its_lock_ends() -> Outcome {
    at_azure(async |_, container, store| {
        let (repository, orders, source) = (Repository::new(store, "late"), subject("orders"), file(b"archive")?);
        let save = async |slot| repository.save(scheduled(&orders, slot, source.path())).await;
        let [older, newest] = [save(1).await?, save(2).await?];
        let end = Timestamp::from_second(Timestamp::now().as_second() + 3_600)?;
        container.0.lock().late_lock = Some(DateTimePrinter::new().timestamp_to_rfc9110_string(&end)?.try_into()?);
        let needed = [remaining(&newest, Need::Recent), remaining(&older, Need::Held(Hold::Until(end)))];
        for run in ["the run it came into", "the next run"] {
            let pruned = prune(&repository, &orders, Duration::ZERO).await?;
            assert_matches!((pruned.expired.as_slice(), pruned.findings.as_slice()), ([], []), "{run}");
            assert_eq!((pruned.remaining.as_slice(), pruned.restorable_since), (needed.as_slice(), Some(older.captured)), "{run}");
        }
        container.0.lock().blobs.values_mut().flat_map(|blob| blob.versions.values_mut()).for_each(|version| drop(version.headers.remove(LOCKED_UNTIL)));
        assert_eq!(prune(&repository, &orders, Duration::ZERO).await?.expired, [RestorePoint::from(&older)]);
        assert_eq!(repository.list(Some(&orders), Versions::All).await?.archives, [newest]);
        Ok(())
    })
}

#[test]
fn a_description_larger_than_the_metadata_of_a_blob_is_refused_before_the_upload() -> Outcome {
    at_azure(async |internet, _, store| {
        let (repository, orders, source) = (Repository::new(store, "described"), subject("orders"), file(b"archive")?);
        let incompressible = (0..600_u32).map(|index| Uuid::new_v5(&Uuid::nil(), &index.to_le_bytes())).collect::<Vec<_>>();
        let refused = repository.save(Capture { description: &incompressible, ..capture(&orders, Uuid::nil(), source.path()) }).await;
        assert_matches!(refused, Err(RepositoryError::Storage(ProviderError::Refused { refusal: Refusal::Invalid(_), .. })));
        assert_eq!(internet.written(), 0, "requests that write");
        Ok(())
    })
}
