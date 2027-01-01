use core::assert_matches;
use std::collections::BTreeMap;
use std::sync::{Arc, nonpoison::Mutex};

use async_trait::async_trait;
use futures::future::LocalBoxFuture;
use http::header::{CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_MATCH, IF_NONE_MATCH, RANGE};
use http::{HeaderMap, HeaderName, HeaderValue, Response, StatusCode, response};
use jiff::Timestamp;
use jiff::fmt::rfc2822::{DateTimeParser, DateTimePrinter};
use uuid::Uuid;
use zirbana_accounts::azure;
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Loss, Outcome, Reply, Request, online, reply, swept};
use zirbana_backup::{Extent, Hold, Need, Problem, RepositoryError, Store, Versions};
use zirbana_backup_tests::{Archives, a_cut_backup_keeps_what_it_reports, contents, keeps_the_contract};
use zirbana_faults::{Failpoint, Fault};

use crate::{object_name, query, remaining};

// --- [VALUES] --------------------------------------------------------------------------

const LOCKED_UNTIL: &str = "x-ms-immutability-policy-until-date";

// --- [TYPES] ---------------------------------------------------------------------------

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

impl State {
    const MISSING: Refused = (StatusCode::NOT_FOUND, "BlobNotFound");

    fn store(&mut self, name: String, request: &Request<Bytes>, contents: Bytes) -> Result<Reply, Refused> {
        let blob = self.blobs.entry(name).or_default();
        (blob.current.is_none() || !request.headers().contains_key(IF_NONE_MATCH)).ok_or((StatusCode::CONFLICT, "BlobAlreadyExists"))?;
        self.created += 1;
        let id = format!("2026-12-29T00:00:00.{:07}Z", self.created);
        blob.versions.insert(id.clone(), Version { headers: declared(request), contents });
        blob.current = Some(id.clone());
        built(Response::builder().status(StatusCode::CREATED).header(ETAG, etag(&id)).header("x-ms-version-id", id), Bytes::new())
    }

    fn list(&self, prefix: &str, has_versions: bool) -> Result<Reply, Refused> {
        let created = DateTimePrinter::new().timestamp_to_rfc9110_string(&Timestamp::now()).map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "InternalError"))?;
        let versions = self.blobs.iter().filter(|(name, _)| name.starts_with(prefix)).flat_map(|(name, blob)| blob.versions.keys().map(move |id| (name, id, blob.current.as_ref() == Some(id))));
        let listed = versions.filter(|(.., is_current)| has_versions || *is_current).map(|(name, id, _)| {
            let version = if has_versions { format!("<VersionId>{id}</VersionId>") } else { String::new() };
            format!("<Blob><Name>{name}</Name>{version}<Properties><Creation-Time>{created}</Creation-Time></Properties></Blob>")
        });
        let listed = listed.collect::<String>();
        Ok(reply(StatusCode::OK, format!("<EnumerationResults><Blobs>{listed}</Blobs></EnumerationResults>")))
    }

    fn delete(&mut self, name: &str, request: &Request<Bytes>, version: Option<&String>) -> Result<Reply, Refused> {
        let blob = self.blobs.get_mut(name).ok_or(Self::MISSING)?;
        match version {
            Some(_) if !self.can_delete_versions => Err((StatusCode::FORBIDDEN, "AuthorizationPermissionMismatch")),
            Some(id) if blob.current.as_ref() == Some(id) => Err((StatusCode::FORBIDDEN, "OperationNotAllowedOnRootBlob")),
            Some(id) if blob.versions.get(id).is_some_and(|version| locked_until(&version.headers) > Some(Timestamp::now())) => Err((StatusCode::CONFLICT, "BlobImmutableDueToPolicy")),
            Some(id) => blob.versions.remove(id).map(|_| reply(StatusCode::ACCEPTED, "")).ok_or(Self::MISSING),
            None => {
                let current = blob.current.as_deref().map(etag).ok_or(Self::MISSING)?;
                request.headers().get(IF_MATCH).is_none_or(|expected| *expected == current).ok_or((StatusCode::PRECONDITION_FAILED, "ConditionNotMet"))?;
                let retired = blob.current.take().and_then(|id| blob.versions.get_mut(&id)).ok_or(Self::MISSING)?;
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
                let blob = self.blobs.get_mut(&name).ok_or(Self::MISSING)?;
                let id = version.or(blob.current.as_ref()).cloned().ok_or(Self::MISSING)?;
                let Version { headers, .. } = blob.versions.get_mut(&id).ok_or(Self::MISSING)?;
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
                let blocks = self.blobs.get(&name).map(|blob| &blob.blocks).ok_or(Self::MISSING)?;
                let contents = listed.map(|(id, _)| blocks.get(id).map(AsRef::as_ref)).collect::<Option<Vec<&[u8]>>>().ok_or((StatusCode::BAD_REQUEST, "InvalidBlockList"))?.concat();
                self.store(name, request, contents.into())
            }
            ("PUT", None) => self.store(name, request, request.body().clone()),
            ("DELETE", _) => self.delete(&name, request, version),
            (method, _) => {
                let blob = self.blobs.get(&name).ok_or(Self::MISSING)?;
                let (id, Version { headers, contents }) = version.or(blob.current.as_ref()).and_then(|id| blob.versions.get_key_value(id)).ok_or(Self::MISSING)?;
                let mut answer = match method {
                    "HEAD" => built(Response::builder().header(CONTENT_LENGTH, contents.len()), Bytes::new())?,
                    _ => partial(request, contents)?,
                };
                let described = built(Response::builder().header(ETAG, etag(id)).header("x-ms-version-id", id), Bytes::new())?;
                answer.headers_mut().extend(headers.clone());
                answer.headers_mut().extend(described.into_parts().0.headers);
                Ok(answer)
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Container(Arc<Mutex<State>>);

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

// --- [OPERATIONS] ----------------------------------------------------------------------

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

// --- [FIXTURES] ------------------------------------------------------------------------

fn at_azure(run: impl AsyncFnOnce(&Internet, Container, Store) -> Outcome) -> Outcome {
    let container = Container(Arc::new(Mutex::new(State { .. })));
    online(container.clone(), async |internet| {
        let account = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
        run(internet, container, Store::azure(&account.blob_endpoint("shop"), "archives", account.credential())?).await
    })
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn azure_keeps_the_contract() -> Outcome { at_azure(async |_, _, store| keeps_the_contract(store, &contents(9 << 20)).await) }

#[test]
fn a_backup_to_azure_killed_after_any_request_is_finished_by_the_next_one() -> Outcome {
    at_azure(async |internet, _, store| {
        let killed = async |point: &Arc<Failpoint>| {
            internet.reset().await?;
            let cut = async |backup: LocalBoxFuture<'_, _>| internet.losing(point, Loss::Closed, point.run(backup)).await;
            Ok(a_cut_backup_keeps_what_it_reports(store.clone(), store.clone(), "production", b"archive", cut).await?)
        };
        swept(Fault::CrashAfter, killed).await
    })
}

#[test]
fn a_run_ends_the_open_deletion_of_a_former_version_and_leaves_the_newer_archive_alone() -> Outcome {
    at_azure(async |internet, container, store| {
        let killed = async |point: &Arc<Failpoint>| {
            internet.reset().await?;
            let orders = Archives::new(store.clone())?;
            let [former] = orders.saved([1]).await?;
            drop(internet.losing(point, Loss::Closed, point.run(orders.remove(&orders.subject, &former.id))).await);
            if let Err(refused) = orders.saved([1]).await {
                assert_matches!(refused, RepositoryError::Archive { problem: Problem::Deleting { .. }, .. }, "the version is still there, and its deletion is open");
                assert_matches!(orders.expire().await?.findings.as_slice(), []);
            }
            let [saved] = orders.saved([1]).await?;
            orders.reserve(&saved, Uuid::from_u128(9), Extent::Archive).await?;
            orders.release(&orders.subject, Uuid::from_u128(9)).await?;
            for _ in 0..2 {
                let pruned = orders.expire().await?;
                assert_matches!(pruned.findings.as_slice(), []);
                assert_eq!(pruned.remaining, [remaining(&saved, Need::Recent)], "a new version under the ID of {former:?}");
            }
            let present = container.0.lock().blobs.iter().filter(|(_, blob)| blob.current.is_some()).map(|(name, _)| name.clone()).collect::<Vec<_>>();
            assert_eq!((present, orders.list(Some(&orders.subject), Versions::All).await?.archives), (vec![orders.key(&orders.subject, saved.id.uuid)], vec![saved]), "no entry of a deletion is left");
            Ok(())
        };
        swept(Fault::CrashAfter, killed).await
    })
}

#[test]
fn a_refused_deletion_is_reported_hides_no_archive_and_leaves_it_to_a_restore() -> Outcome {
    at_azure(async |_, container, store| {
        let (orders, request) = (Archives::new(store)?, Uuid::from_u128(9));
        let [older, newest] = orders.saved([1, 2]).await?;
        container.0.lock().can_delete_versions = false;
        let refused = orders.expire().await?;
        assert_matches!((refused.expired.as_slice(), refused.findings.as_slice()), ([], [RepositoryError::Storage(_)]));
        assert_eq!(refused.remaining, [remaining(&newest, Need::Recent), remaining(&older, Need::Overdue)]);
        assert_eq!(orders.list(Some(&orders.subject), Versions::Current).await?.archives, [newest.clone(), older.clone()]);
        orders.reserve(&older, request, Extent::Archive).await?;
        orders.release(&orders.subject, request).await?;
        container.0.lock().can_delete_versions = true;
        assert_matches!(orders.expire().await?.findings.as_slice(), []);
        assert_eq!(orders.list(Some(&orders.subject), Versions::All).await?.archives, [newest]);
        Ok(())
    })
}

#[test]
fn an_archive_locked_while_azure_deletes_it_is_reported_as_held_until_its_lock_ends() -> Outcome {
    at_azure(async |_, container, store| {
        let orders = Archives::new(store)?;
        let [older, newest] = orders.saved([1, 2]).await?;
        let end = Timestamp::from_second(Timestamp::now().as_second() + 3_600)?;
        container.0.lock().late_lock = Some(DateTimePrinter::new().timestamp_to_rfc9110_string(&end)?.try_into()?);
        let needed = [(&newest.id, Need::Recent), (&older.id, Need::Held(Hold::Until(end)))];
        for run in ["the run it came into", "the next run"] {
            let pruned = orders.expire().await?;
            assert_matches!((pruned.expired.as_slice(), pruned.findings.as_slice()), ([], []), "{run}");
            let needs = pruned.remaining.iter().map(|remaining| (&remaining.archive.id, remaining.need)).collect::<Vec<_>>();
            assert_eq!((needs.as_slice(), pruned.restorable_since()), (needed.as_slice(), Some(older.captured)), "{run}");
        }
        let ended = HeaderValue::from_static("Thu, 24 Dec 2026 00:00:00 GMT");
        container.0.lock().blobs.values_mut().flat_map(|blob| blob.versions.values_mut()).filter_map(|version| version.headers.get_mut(LOCKED_UNTIL)).for_each(|until| until.clone_from(&ended));
        assert_eq!(orders.expire().await?.expired.iter().map(|archive| &archive.id).collect::<Vec<_>>(), [&older.id], "once its lock has ended");
        assert_eq!(orders.list(Some(&orders.subject), Versions::All).await?.archives, [newest]);
        Ok(())
    })
}
