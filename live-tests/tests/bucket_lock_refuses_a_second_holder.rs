//! Trial 04 of `docs/ARCHITECTURE.md` section 09 on each vendor's bucket: the store's lock of a unit is one object, `<backend>/<unit>/lock`, taken
//! by `PUT` with `If-None-Match: *`, so of two runs at once one holds it and the other is refused, a record changed by `If-Match` refuses a stale
//! `ETag`, and the holder releases its lock by a plain `DELETE` (ARCH 02.3, the drafted decision new-1 of `docs/research/phase-07-plan.md`, its
//! gaps 04.1 05 and 06). Each request is presigned by `rusty-s3`, its conditional header among the signed ones, and sent by `hyper` over
//! `hyper-rustls`, the client ledger row 24 names; the store's bucket form is not landed, so its calls are written here.
//!
//! The bucket is the store's, made by a person (gap 04.1 09), since both vendors refuse a presigned `CreateBucket`: R2 answers 400
//! `InvalidArgument`, "Unsupported search param(s) … on a PUT bucket route", and B2 501 `NotImplemented`. Each case writes under a prefix of its
//! own, `trial-<12 hex digits>/`, and removes every version of every object it wrote on every path out, before it asserts. A person runs it:
//! 1. Makes a private bucket on each vendor, as `aws s3api create-bucket` or each vendor's console does, with a key that reads, writes, and
//!    deletes its objects
//! 2. Sets `BACKBLAZE_ACCESS_KEY_ID`, `BACKBLAZE_SECRET_ACCESS_KEY`, `BACKBLAZE_S3_ENDPOINT` (the account's `s3ApiUrl`, such as
//!    `https://s3.us-east-005.backblazeb2.com`), and `BACKBLAZE_BUCKET`, and `R2_ACCESS_KEY_ID`, `R2_SECRET_ACCESS_KEY`, `R2_ENDPOINT`
//!    (`https://<account>.r2.cloudflarestorage.com`), and `R2_BUCKET`
//! 3. Runs `cargo nextest run -P live -p zirbana-live-tests -E 'test(/^bucket_lock_refuses_a_second_holder::/)'`
//! 4. Removes each bucket
//!
//! DigitalOcean Spaces is untried: it takes a Spaces key and its endpoint `https://<region>.digitaloceanspaces.com`, and its `PutObject`
//! documents no `If-None-Match` (`research/machine-vendors-mechanism.md` section 06).

use core::time::Duration;
use std::env::VarError;
use std::io;

use http_body_util::BodyExt as _;
use hyper::header::{ETAG, IF_MATCH, IF_NONE_MATCH};
use hyper::{Request, StatusCode};
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use rand::RngExt as _;
use rand::rand_core::UnwrapErr;
use rand::rngs::SysRng;
use rstest::rstest;
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use tokio::io::AsyncWriteExt as _;
use tokio::time::Instant;

/// Rounds of two writers racing for one lock, as the SeaweedFS run of `research/behind/plan-07-bucket.md` row 32 raced them.
const ROUNDS: usize = 20;

/// What fails a case before it asserts.
#[derive(Debug, thiserror::Error)]
enum Untried {
    #[error("`{name}` is unset or not Unicode")]
    Unset { name: &'static str, source: VarError },
    /// A write answered 200 with no `ETag` to compare by.
    #[error("`{0}` answered its write with no `ETag`")]
    Untagged(String),
    /// An object the case wrote and could not remove, named so a person removes it.
    #[error("`{object}` answered {status} to its removal and is left in the bucket")]
    Left { object: String, status: StatusCode },
    #[error(transparent)]
    Request(#[from] hyper_util::client::legacy::Error),
    #[error(transparent)]
    Body(#[from] hyper::Error),
    #[error(transparent)]
    Http(#[from] hyper::http::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

type Https = Client<HttpsConnector<HttpConnector>, String>;

/// The vendor a case reaches, each through the variables the owner's secret stores hold it under.
#[derive(Debug, Clone, Copy)]
enum Vendor {
    B2,
    R2,
}

/// What a vendor answered one request.
#[derive(Debug)]
struct Answer {
    status: StatusCode,
    etag: Option<String>,
    version: Option<String>,
    body: String,
}

/// What a vendor did with each step of the lock and the record.
#[derive(Debug, PartialEq, Eq)]
struct Held {
    /// Each round's two answers to `If-None-Match: *` on one absent lock, lowest first.
    rounds: Vec<[StatusCode; 2]>,
    /// Rounds whose lock read back as the body of the write answered 200, or as absent where none was.
    kept: usize,
    /// A third run's `If-None-Match: *` on a held lock.
    late: StatusCode,
    /// A `PUT` with `If-Match` of the record's earlier `ETag`, and with its current one.
    stale: StatusCode,
    current: StatusCode,
    /// A `DELETE` with `If-Match` of an earlier `ETag`, then `HEAD` of the record.
    stale_delete: StatusCode,
    after_stale_delete: StatusCode,
    /// The holder's plain `DELETE`, then `HEAD` of the lock.
    released: StatusCode,
    after_release: StatusCode,
}

/// The bucket and S3 key of `vendor`, from the variables the person running the case set.
#[expect(clippy::disallowed_methods, reason = "A vendor's credential reaches a trial through the variables its secret stores hold, which no argument of a test carries")]
fn reached(vendor: Vendor) -> Result<(Bucket, Credentials), Untried> {
    let [key, secret, endpoint, bucket] = match vendor {
        Vendor::B2 => ["BACKBLAZE_ACCESS_KEY_ID", "BACKBLAZE_SECRET_ACCESS_KEY", "BACKBLAZE_S3_ENDPOINT", "BACKBLAZE_BUCKET"],
        Vendor::R2 => ["R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY", "R2_ENDPOINT", "R2_BUCKET"],
    }
    .map(|name| std::env::var(name).map_err(|source| Untried::Unset { name, source }));
    let endpoint = endpoint?;
    let region = match vendor {
        Vendor::B2 => endpoint.split('.').nth(1).ok_or_else(|| io::Error::other(format!("`{endpoint}` names no region as `s3.<region>.backblazeb2.com`")))?,
        Vendor::R2 => "auto",
    }
    .to_owned();
    let bucket = Bucket::new(endpoint.parse().map_err(io::Error::other)?, UrlStyle::Path, bucket?, region).map_err(io::Error::other)?;
    Ok((bucket, Credentials::new(key?, secret?)))
}

/// Presigns `action` with each of `headers` signed, then sends it carrying them and `payload`, and reads the whole answer.
async fn acted<'action, A>(client: &Https, mut action: A, headers: &[(&'action str, &'action str)], payload: &str) -> Result<Answer, Untried>
where A: S3Action<'action> {
    /// How long a presigned request stays valid, long past its send.
    const EXPIRES: Duration = Duration::from_secs(60);
    /// The header naming the version a write or a delete made, on a bucket that keeps versions.
    const VERSION: &str = "x-amz-version-id";
    for &(name, value) in headers {
        action.headers_mut().insert(name, value);
    }
    let url = action.sign(EXPIRES);
    let request = headers.iter().fold(Request::builder().method(A::METHOD.to_str()).uri(url.as_str()), |request, &(name, value)| request.header(name, value));
    let answer = client.request(request.body(payload.to_owned())?).await?;
    let header = |name: &str| answer.headers().get(name).and_then(|value| value.to_str().ok()).map(str::to_owned);
    let (status, etag, version) = (answer.status(), header(ETAG.as_str()), header(VERSION));
    let body = String::from_utf8_lossy(&answer.into_body().collect().await?.to_bytes()).into_owned();
    Ok(Answer { status, etag, version, body })
}

/// Races two writers for each round's lock under `prefix`, then changes a record by `If-Match` and deletes it, keeping each object version
/// it wrote in `written`.
async fn held(client: &Https, (bucket, key): &(Bucket, Credentials), prefix: &str, written: &mut Vec<(String, Option<String>)>) -> Result<Held, Untried> {
    let absent = [(IF_NONE_MATCH.as_str(), "*")];
    let mut kept = |name: &str, answer: &Answer| {
        if answer.status.is_success() {
            written.push((name.to_owned(), answer.version.clone()));
        }
    };
    let (mut rounds, mut read_back) = (Vec::with_capacity(ROUNDS), 0);
    for round in 0..ROUNDS {
        let lock = format!("{prefix}/unit-{round:02}/lock");
        let (first, second) =
            tokio::join!(acted(client, bucket.put_object(Some(key), &lock), &absent, r#"{"holder":"first"}"#), acted(client, bucket.put_object(Some(key), &lock), &absent, r#"{"holder":"second"}"#),);
        let (first, second) = (first?, second?);
        kept(&lock, &first);
        kept(&lock, &second);
        let read = acted(client, bucket.get_object(Some(key), &lock), &[], "").await?;
        let winner = [(&first, "first"), (&second, "second")].into_iter().find(|(answer, _)| answer.status == StatusCode::OK).map(|(_, holder)| format!(r#"{{"holder":"{holder}"}}"#));
        read_back += usize::from(match winner {
            Some(body) => read.status == StatusCode::OK && read.body == body,
            None => read.status == StatusCode::NOT_FOUND,
        });
        let mut pair = [first.status, second.status];
        pair.sort();
        rounds.push(pair);
    }
    let (lock, record) = (format!("{prefix}/unit-00/lock"), format!("{prefix}/unit-00/credentials.age"));
    let late = acted(client, bucket.put_object(Some(key), &lock), &absent, r#"{"holder":"third"}"#).await?;
    kept(&lock, &late);
    let earlier = acted(client, bucket.put_object(Some(key), &record), &[], "first record").await?;
    kept(&record, &earlier);
    let now = acted(client, bucket.put_object(Some(key), &record), &[], "second record").await?;
    kept(&record, &now);
    let untagged = || Untried::Untagged(record.clone());
    let (earlier, now) = (earlier.etag.ok_or_else(untagged)?, now.etag.ok_or_else(untagged)?);
    let stale = acted(client, bucket.put_object(Some(key), &record), &[(IF_MATCH.as_str(), &earlier)], "stale record").await?;
    kept(&record, &stale);
    let current = acted(client, bucket.put_object(Some(key), &record), &[(IF_MATCH.as_str(), &now)], "current record").await?;
    kept(&record, &current);
    let stale_delete = acted(client, bucket.delete_object(Some(key), &record), &[(IF_MATCH.as_str(), &earlier)], "").await?;
    kept(&record, &stale_delete);
    let after_stale_delete = acted(client, bucket.head_object(Some(key), &record), &[], "").await?;
    let released = acted(client, bucket.delete_object(Some(key), &lock), &[], "").await?;
    kept(&lock, &released);
    let after_release = acted(client, bucket.head_object(Some(key), &lock), &[], "").await?;
    Ok(Held {
        rounds,
        kept: read_back,
        late: late.status,
        stale: stale.status,
        current: current.status,
        stale_delete: stale_delete.status,
        after_stale_delete: after_stale_delete.status,
        released: released.status,
        after_release: after_release.status,
    })
}

/// Removes each version in `written`, refusing an answer that leaves one. B2 keeps every version, so a plain `DELETE` there would add a delete
/// marker; R2 names a version in `x-amz-version-id` yet answers 501 to a `DELETE` of it, keeping only the current object, which a plain
/// `DELETE` then removes.
async fn removed(client: &Https, (bucket, key): &(Bucket, Credentials), written: &[(String, Option<String>)]) -> Result<(), Untried> {
    for (name, version) in written {
        let mut delete = bucket.delete_object(Some(key), name);
        if let Some(version) = version {
            delete.query_mut().insert("versionId", version.as_str());
        }
        let status = match acted(client, delete, &[], "").await?.status {
            StatusCode::NOT_IMPLEMENTED if version.is_some() => acted(client, bucket.delete_object(Some(key), name), &[], "").await?.status,
            status => status,
        };
        (status.is_success() || status == StatusCode::NOT_FOUND).ok_or_else(|| Untried::Left { object: format!("{name} {version:?}"), status })?;
    }
    Ok(())
}

#[rstest]
#[case::r2(Vendor::R2, Held {
    rounds: vec![[StatusCode::OK, StatusCode::PRECONDITION_FAILED]; ROUNDS],
    kept: ROUNDS,
    late: StatusCode::PRECONDITION_FAILED,
    stale: StatusCode::PRECONDITION_FAILED,
    current: StatusCode::OK,
    // R2 lists no conditional header on `DeleteObject` (`plan-07-vendors` row 10), and this case's first run on 2026-11-25 answered 412 to it.
    stale_delete: StatusCode::PRECONDITION_FAILED,
    after_stale_delete: StatusCode::OK,
    released: StatusCode::NO_CONTENT,
    after_release: StatusCode::NOT_FOUND,
})]
#[case::b2(Vendor::B2, Held {
    rounds: vec![[StatusCode::NOT_IMPLEMENTED, StatusCode::NOT_IMPLEMENTED]; ROUNDS],
    kept: ROUNDS,
    late: StatusCode::NOT_IMPLEMENTED,
    stale: StatusCode::NOT_IMPLEMENTED,
    current: StatusCode::NOT_IMPLEMENTED,
    stale_delete: StatusCode::NOT_IMPLEMENTED,
    after_stale_delete: StatusCode::OK,
    released: StatusCode::NO_CONTENT,
    after_release: StatusCode::NOT_FOUND,
})]
#[tokio::test]
async fn a_second_writer_of_a_held_lock_is_refused(#[case] vendor: Vendor, #[case] want: Held) -> Result<(), Untried> {
    let began = Instant::now();
    let client: Https = Client::builder(TokioExecutor::new()).build(HttpsConnectorBuilder::new().with_native_roots()?.https_only().enable_http1().build());
    let store = reached(vendor)?;
    let prefix = format!("trial-{}", hex::encode(UnwrapErr(SysRng).random::<[u8; 6]>()));
    let mut written = Vec::new();
    let got = held(&client, &store, &prefix, &mut written).await;
    let cleaned = removed(&client, &store, &written).await;
    let got = got?;
    cleaned?;
    let took = format!("`{}` answered under `{prefix}` in {:.1} s\n", store.0.name(), began.elapsed().as_secs_f64());
    tokio::io::stdout().write_all(took.as_bytes()).await?;
    assert_eq!(got, want, "R2 evaluates `If-None-Match` and `If-Match` atomically and answers 412 (`plan-07-bucket` row 37), B2 answers 501 to either (`plan-07-vendors` row 4)");
    Ok(())
}
