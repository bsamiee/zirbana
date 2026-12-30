use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use core::{error::Error, future::ready, iter::repeat_n, mem::discriminant, net::SocketAddr, num::NonZero};
use std::collections::BTreeMap;
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::{net::TcpListener, sync::Arc, thread};

use async_trait::async_trait;
use aws_credential_types::provider::error::CredentialsError;
use aws_smithy_runtime_api::client::result::{ConnectorError, SdkError};
use aws_smithy_runtime_api::http::Response;
use aws_smithy_types::{body::SdkBody, error::ErrorMetadata};
use bytes::Bytes;
use futures::{TryStreamExt, future::OptionFuture};
use google_cloud_gax::{error, error::rpc::Status};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::{Method, StatusCode, Url, redirect::Policy};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit, TryAcquireError};
use tokio::time::{Instant, advance};
#[cfg(feature = "aws")]
use zirbana_accounts::aws;
use zirbana_accounts::aws_sdk::write_error;
use zirbana_accounts::http::{Client, Grant, Issuer};
use zirbana_accounts::{Answer, Call, Limits, Location, MutationBatch, Operation, Progress, Provider, ProviderError, Refusal, Scope, cloudflare, digitalocean, fail_fast, google, neon, uncontended};
use zirbana_accounts_tests::{Outcome, Shelf, online};

// --- [FIXTURES] ------------------------------------------------------------------------

const OPERATION: &str = "22acbb37-209b-4b90-a39c-8460090e1329";

fn client(address: SocketAddr) -> Outcome<Client> {
    let http = reqwest::Client::builder().redirect(Policy::none()).build()?;
    Ok(Client::new(Provider::Digitalocean, http, Url::parse(&format!("http://{address}/v2/"))?)?)
}

fn unreachable() -> Outcome<Client> { client(SocketAddr::from(([127, 0, 0, 1], 0))) }

fn cause(error: &ProviderError) -> Option<*const ProviderError> { if let ProviderError::Unreachable { source, .. } = error { Some(Arc::as_ptr(source)) } else { None } }

fn serve(answers: impl IntoIterator<Item = String> + Send + 'static) -> Outcome<(Client, impl FnOnce() -> Outcome<usize>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let client = client(listener.local_addr()?)?;
    let server = thread::spawn(move || -> io::Result<usize> {
        answers.into_iter().try_fold(0, |count, answer| {
            let (mut stream, _) = listener.accept()?;
            let mut request = BufReader::new(&stream);
            let head = request.by_ref().lines().map_while(Result::ok).take_while(|line| !line.is_empty()).collect::<Vec<_>>();
            let length = head.iter().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or_default();
            io::copy(&mut request.take(length), &mut io::sink())?;
            stream.write_all(answer.as_bytes())?;
            Ok(count + 1)
        })
    });
    Ok((client, move || -> Outcome<usize> { Ok(server.join().map_err(|_| "loopback server stopped")??) }))
}

fn answer(status: &str, body: &str) -> String { format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()) }

fn google_forbidden(body: &'static str) -> error::Error {
    let status = Status::try_from(&Bytes::from_static(body.as_bytes())).unwrap_or_default();
    error::Error::service_with_http_metadata(status, Some(403), None)
}

#[derive(Debug, Default)]
struct TokenIssuer {
    issued: AtomicUsize,
    endpoint: Option<Client>,
}

#[async_trait]
impl Issuer for TokenIssuer {
    async fn issue(&self) -> Result<Grant, ProviderError> {
        let issued = self.issued.fetch_add(1, Ordering::Relaxed);
        OptionFuture::from(self.endpoint.as_ref().map(|client| client.get::<Value>(["token"], &[]))).await.transpose()?;
        Grant::new(Provider::Tailscale, "Bearer", &issued.to_string(), Some(Duration::from_hours(1)))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [MUTATIONS]

#[rstest]
#[case::malformed(StatusCode::UNPROCESSABLE_ENTITY, true, ErrorKind::InvalidInput)]
#[case::without_the_right(StatusCode::FORBIDDEN, true, ErrorKind::PermissionDenied)]
#[case::missing(StatusCode::NOT_FOUND, true, ErrorKind::NotFound)]
#[case::conflict(StatusCode::CONFLICT, true, ErrorKind::ResourceBusy)]
#[case::locked(StatusCode::LOCKED, true, ErrorKind::ResourceBusy)]
#[case::unsupported_method(StatusCode::NOT_IMPLEMENTED, true, ErrorKind::Other)]
#[case::request_timeout(StatusCode::REQUEST_TIMEOUT, false, ErrorKind::TimedOut)]
#[case::internal_error(StatusCode::INTERNAL_SERVER_ERROR, false, ErrorKind::Other)]
#[case::overloaded(StatusCode::SERVICE_UNAVAILABLE, false, ErrorKind::Other)]
fn a_status_says_whether_a_change_was_rejected_and_what_it_asks_of_the_caller(#[case] status: StatusCode, #[case] rejected: bool, #[case] kind: ErrorKind) {
    let failure = Answer { status: Some(status), ..Answer::default() }.error(Provider::Digitalocean, "create the Droplet", "no Droplet").mutation();
    assert_eq!((failure.is_rejected(), failure.kind()), (rejected, kind), "{failure}");
}

#[rstest]
#[case::plan_that_lacks_the_request(Provider::Neon, ErrorKind::Unsupported)]
#[case::object_that_changed_since_it_was_read(Provider::Azure, ErrorKind::ResourceBusy)]
fn a_failed_precondition_asks_of_the_caller_what_its_provider_means_by_it(#[case] provider: Provider, #[case] kind: ErrorKind) -> Outcome {
    let call = Call { provider, endpoint: Box::new(Url::parse("https://api.example.com/")?) };
    let failure = ProviderError::Answered { call, status: StatusCode::PRECONDITION_FAILED, after: None, codes: Vec::new(), body: String::new() }.mutation();
    assert_eq!((failure.is_rejected(), failure.kind()), (true, kind), "{failure}");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_change_with_an_unknown_outcome_is_sent_once() -> Outcome {
    let (client, requests) = serve([answer("500 Internal Server Error", "{}")])?;
    let written = client.write::<Value>(Method::POST, ["droplets"], &json!({ "name": "web-1" })).await;
    assert_eq!((written.err().as_ref().map(ProviderError::is_rejected), requests()?), (Some(false), 1));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn contention_retry_does_not_dispatch_after_deadline() {
    let start = Instant::now();
    let send = async || match start.elapsed() {
        Duration::ZERO => {
            advance(Limits::default().contention.saturating_sub(Duration::from_millis(1))).await;
            Err(Provider::Azure.refuse("disk", Refusal::State("busy")))
        }
        _ => Ok(()),
    };
    let result = uncontended(Limits::default(), |error| matches!(error.refusal(), Some(Refusal::State(_))), send).await;
    core::assert_matches!(result, Err(ProviderError::Refused { refusal: Refusal::State(_), .. }));
}

#[tokio::test(start_paused = true)]
async fn losing_ownership_stops_mutation_retries_but_allows_queries() -> Outcome {
    let retries = [answer("429 Too Many Requests", ""), answer("401 Unauthorized", "")];
    let permits = Semaphore::new(retries.len());
    let (server, requests) = serve(retries.into_iter().chain([answer("200 OK", "{}")]))?;
    let endpoint = server.url([])?;
    let retry = reqwest::retry::for_host(endpoint.host_str().ok_or("missing loopback host")?.to_owned()).no_budget().classify_fn(|attempt| match attempt.status() {
        Some(StatusCode::TOO_MANY_REQUESTS) => attempt.retryable(),
        _ => attempt.success(),
    });
    let client = Client::new(Provider::Digitalocean, reqwest::Client::builder().retry(retry).redirect(Policy::none()).build()?, endpoint)?;
    let client = client.fenced(move || ready(permits.try_acquire().map(SemaphorePermit::forget).map_err(io::Error::other))).issued(Arc::new(TokenIssuer::default()));
    let removal = client.delete(["droplets", "1"]).await;
    core::assert_matches!(removal, Err(ProviderError::NotSent(source)) if source.get_ref().is_some_and(<dyn Error + Send + Sync>::is::<TryAcquireError>), "the refreshed login must respect the lost claim");
    client.ask::<Value>(["query"], &json!({})).await?;
    requests().map(drop)
}

#[tokio::test(start_paused = true)]
async fn unsent_mutations_are_rejected() -> Outcome {
    let written = unreachable()?.delete(["droplets", "1"]).await;
    assert_eq!(written.err().as_ref().map(ProviderError::is_rejected), Some(true));
    let unbuilt = Client::hosted(Provider::Netbird, "http://netbird.lan:33073/api/")?.write::<Value>(Method::POST, ["setup-keys"], &json!({})).await;
    assert_eq!(unbuilt.err().as_ref().map(ProviderError::is_rejected), Some(true));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cloudflare_reports_the_same_refusal_for_put_and_delete() -> Outcome {
    let refusal = answer("403 Forbidden", r#"{"success":false,"errors":[{"code":10000,"message":"Authentication error"}],"messages":[],"result":null}"#);
    let (client, requests) = serve(repeat_n(refusal, 2))?;
    let client = cloudflare::Client::from(client);
    let written = client.write::<Value>(client.request(Method::PUT, ["zones", "1"])?).await.map(drop);
    for refused in [written, client.delete(["zones", "1"]).await] {
        let error = refused.err().ok_or("unexpected mutation success")?;
        assert_eq!((error.is_rejected(), error.status(), error.codes()), (true, Some(StatusCode::FORBIDDEN), [10_000].as_slice()), "{error}");
    }
    requests().map(drop)
}

#[tokio::test(start_paused = true)]
async fn cloudflare_names_the_cause_inside_a_refusal() -> Outcome {
    let cause = json!({ "code": 9_021, "message": "Invalid TTL. Must be between 60 and 86400 seconds, or 1 for automatic" });
    let body = json!({ "success": false, "errors": [{ "code": 1_004, "message": "DNS Validation Error", "error_chain": [cause] }], "messages": [], "result": null });
    let (client, requests) = serve([answer("400 Bad Request", &body.to_string())])?;
    let client = cloudflare::Client::from(client);
    let refused = client.write::<Value>(client.request(Method::POST, ["zones", "1", "dns_records"])?).await.err().ok_or("unexpected mutation success")?;
    assert_eq!((refused.is_rejected(), refused.codes()), (true, [1_004, 9_021].as_slice()), "{refused}");
    requests().map(drop)
}

// --- [REACHABILITY]

#[tokio::test(start_paused = true)]
async fn fail_fast_caches_an_unreachable_host_until_the_scope_ends() -> Outcome {
    let (client, requests) = serve(repeat_n(String::new(), 4))?;
    let look = async || client.get::<Value>(["droplets"], &[]).await.err().ok_or("unexpected response");
    let at = fail_fast(async {
        let (first, at) = (look().await?, Instant::now());
        let again = [look().await?, client.delete(["droplets", "1"]).await.err().ok_or("unexpected mutation success")?];
        assert!(cause(&first).is_some() && again.iter().all(|error| error.is_rejected() && cause(error) == cause(&first)), "{first:?} and then {again:?}");
        Ok::<_, Box<dyn Error>>(at)
    })
    .await?;
    assert_eq!((at.elapsed(), requests()?), (Duration::ZERO, 4));
    core::assert_matches!(look().await?, ProviderError::Exchange { .. }, "a new scope must ask the host again");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn fail_fast_retries_hosts_that_previously_responded() -> Outcome {
    let found = answer("200 OK", r#"{"id":7}"#);
    let truncated = "HTTP/1.1 200 OK\r\ncontent-length: 8\r\nconnection: close\r\n\r\n{".to_owned();
    let (client, requests) = serve(repeat_n(truncated, 4).chain([found.clone()]).chain(repeat_n(String::new(), 4)).chain([found]))?;
    let read = async || client.get::<Value>(["droplets", "7"], &[]).await.ok();
    assert_eq!(fail_fast(async { [read().await, read().await, read().await, read().await] }).await, [None, Some(json!({ "id": 7 })), None, Some(json!({ "id": 7 }))]);
    assert_eq!(requests()?, 10);
    Ok(())
}

// --- [REQUESTS]

#[tokio::test(start_paused = true)]
async fn queries_retry_transport_errors_and_transient_responses() -> Outcome {
    let (client, requests) = serve([String::new(), answer("503 Service Unavailable", ""), answer("429 Too Many Requests", ""), answer("200 OK", r#"{"id":7}"#)])?;
    let query = client.request(Method::POST, ["query"])?.json(&json!({ "type": "ActualCost" }));
    assert_eq!(client.query(query).await?.decode::<Value>()?, json!({ "id": 7 }), "a query with a body is a read too");
    assert_eq!(requests()?, 4);
    Ok(())
}

#[rstest]
#[case::renamed(&Method::GET, "/repositories/7", 2, Some(json!({ "id": 7 })))]
#[case::mutation(&Method::PATCH, "/repositories/7", 1, None)]
#[case::another_host(&Method::GET, "http://192.0.2.1/repositories/7", 1, None)]
#[tokio::test(start_paused = true)]
async fn only_reads_follow_a_redirect_and_only_inside_the_api(#[case] method: &Method, #[case] location: &str, #[case] count: usize, #[case] want: Option<Value>) -> Outcome {
    let moved = format!("HTTP/1.1 301 Moved Permanently\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let (client, requests) = serve([moved, answer("200 OK", r#"{"id":7}"#)].into_iter().take(count))?;
    let read = client.send(client.request(method.clone(), ["repos", "shop"])?).await?;
    assert_eq!((read.decode::<Value>().ok(), requests()?), (want, count));
    Ok(())
}

#[rstest]
#[case::another_host("http://192.0.2.1/v2/droplets")]
#[case::another_port("http://127.0.0.1:8001/v2/droplets")]
#[case::another_scheme("https://127.0.0.1:8000/v2/droplets")]
#[case::login_of_its_own("http://ada:secret@127.0.0.1:8000/v2/droplets")]
fn a_link_that_leads_away_from_the_api_gets_no_request(#[case] link: &str) -> Outcome {
    let followed = client(SocketAddr::from(([127, 0, 0, 1], 8_000)))?.to(Method::GET, link);
    core::assert_matches!(followed.err().and_then(|error| error.refusal()), Some(Refusal::Invalid(_)), "{link}");
    Ok(())
}

#[rstest]
#[case::slash_in_a_name(&["images", "web/1"], Some("/v2/images/web%2F1"))]
#[case::parent(&["droplets", "..", "account"], None)]
#[case::current(&["droplets", "."], None)]
#[case::empty(&["droplets", ""], None)]
fn a_path_names_one_resource_below_the_endpoint(#[case] path: &[&str], #[case] want: Option<&str>) -> Outcome {
    let url = client(SocketAddr::from(([127, 0, 0, 1], 8_000)))?.url(path.iter().copied());
    assert_eq!(url.as_ref().map(Url::path).ok(), want);
    Ok(())
}

#[rstest]
#[case::seconds("retry-after: 7", Duration::from_secs(7), 2)]
#[case::milliseconds("retry-after: 9\r\nx-ms-retry-after-ms: 1500", Duration::from_millis(1_500), 2)]
#[case::longest_of_several("x-ms-ratelimit-microsoft.costmanagement-tenant-retry-after: 20\r\nx-ms-ratelimit-microsoft.costmanagement-client-retry-after: 45", Duration::from_secs(45), 2)]
#[case::longer_than_a_request_may_wait("retry-after: 61", Duration::ZERO, 1)]
#[tokio::test(start_paused = true)]
async fn a_request_waits_as_long_as_the_supplier_asks_up_to_a_minute(#[case] headers: &str, #[case] waited: Duration, #[case] count: usize) -> Outcome {
    let limited = format!("HTTP/1.1 429 Too Many Requests\r\n{headers}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    let (client, requests) = serve([limited, answer("200 OK", "{}")].into_iter().take(count))?;
    let start = Instant::now();
    let read = client.get::<Value>(["droplets"], &[]).await;
    assert_eq!((read.is_ok(), start.elapsed().as_millis().abs_diff(waited.as_millis()) <= 1, requests()?), (count == 2, true, count), "{read:?} after {:?}", start.elapsed());
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn pagination_rejects_a_repeated_page() -> Outcome {
    let pages = [r#"{"items":[1],"next":"/v2/droplets?page=2"}"#, r#"{"items":[2],"next":"/v2/droplets?page=1"}"#];
    let (client, requests) = serve(pages.map(|page| answer("200 OK", page)))?;
    let first = client.request(Method::GET, ["droplets"])?.query(&[("page", "1")]).build()?;
    let listing = client.follow(first.url().clone(), |page: Value| (page.get("items").cloned().into_iter().collect(), page.get("next").and_then(Value::as_str).map(str::to_owned)));
    let listed = listing.try_collect::<Vec<_>>().await;
    core::assert_matches!(listed, Err(ProviderError::Sdk { operation: "read the next page", .. }), "repeated page in {pages:?}");
    assert_eq!(requests()?, 2);
    Ok(())
}

// --- [SDK_ERRORS]

#[tokio::test(start_paused = true)]
async fn aws_distinguishes_rejected_mutations_from_unknown_outcomes() -> Outcome {
    let closed = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let refused = reqwest::get(format!("http://{closed}")).await.err().ok_or("the port is open")?;
    let unavailable: aws_smithy_runtime_api::http::StatusCode = 503.try_into()?;
    let answered = |code: &str| SdkError::service_error(ErrorMetadata::builder().code(code).build(), Response::new(unavailable, SdkBody::empty()));
    let failures = [
        (answered("RequestLimitExceeded"), true, Some(429)),
        (answered("InsufficientAddressCapacity"), true, Some(503)),
        (answered("InternalError"), false, Some(503)),
        (SdkError::dispatch_failure(ConnectorError::io(refused.into())), true, None),
        (SdkError::dispatch_failure(ConnectorError::other(CredentialsError::not_loaded("no profile").into(), None)), true, Some(401)),
        (SdkError::dispatch_failure(ConnectorError::io("connection reset by peer".into())), false, None),
    ];
    for (source, rejected, status) in failures {
        let failure = write_error(Provider::Aws, "launch the instance")(source);
        assert_eq!((failure.is_rejected(), failure.status().as_ref().map(StatusCode::as_u16)), (rejected, status), "{failure}");
    }
    Ok(())
}

#[rstest]
#[case::rate_limit(google_forbidden(r#"{"error":{"code":403,"message":"Rate Limit Exceeded","errors":[{"domain":"usageLimits","reason":"rateLimitExceeded"}]}}"#), Some(429), true)]
#[case::concurrent_operation_quota(
    google_forbidden(r#"{"error":{"code":403,"message":"Rate Limit Exceeded","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"CONCURRENT_OPERATIONS_QUOTA_EXCEEDED"}]}}"#),
    Some(429),
    true
)]
#[case::forbidden(google_forbidden(r#"{"error":{"code":403,"message":"Required permission","errors":[{"domain":"global","reason":"forbidden"}]}}"#), Some(403), true)]
#[case::timeout(error::Error::timeout("no answer within a minute"), None, false)]
#[case::unavailable(error::Error::exhausted(error::Error::http(503, HeaderMap::new(), Bytes::new())), Some(503), false)]
#[case::authentication_failure(error::Error::authentication(error::CredentialsError::from_msg(false, "invalid_grant")), Some(401), true)]
fn google_preserves_the_last_mutation_status(#[case] source: error::Error, #[case] status: Option<u16>, #[case] rejected: bool) {
    let failure = google::write_error("insert the instance")(source);
    assert_eq!((failure.status().as_ref().map(StatusCode::as_u16), failure.is_rejected()), (status, rejected), "{failure}");
}

#[rstest]
#[case::invalid_grant(ProviderError::sdk(Provider::Google, "issue an access token")(error::CredentialsError::from_msg(false, "invalid_grant")).into(), Some(401))]
#[case::unreachable_token_endpoint(ProviderError::sdk(Provider::Google, "issue an access token")(error::CredentialsError::from_msg(true, "connection reset by peer")).into(), None)]
#[case::connection_reset("connection reset by peer".into(), None)]
fn object_store_preserves_authentication_status(#[case] source: Box<dyn Error + Send + Sync>, #[case] status: Option<u16>) {
    let failure = object_store::Error::Generic { store: "account", source };
    assert_eq!(Answer::of(&failure).status.as_ref().map(StatusCode::as_u16), status, "{failure}");
}

#[test]
fn google_preserves_retry_after_when_retries_run_out() {
    let throttled = error::Error::http(429, HeaderMap::from_iter([(RETRY_AFTER, 7.into())]), Bytes::new());
    let failure = google::write_error("insert the instance")(error::Error::exhausted(throttled));
    assert_eq!((failure.status(), failure.is_rejected(), failure.retry_after()), (Some(StatusCode::TOO_MANY_REQUESTS), true, Some(Duration::from_secs(7))));
}

// --- [CREDENTIALS]

#[rstest]
#[case::valid_token(&["200 OK"; 3], Duration::from_mins(25), 1)]
#[case::near_expiry(&["200 OK"; 3], Duration::from_mins(55), 3)]
#[case::unauthorized(&["200 OK", "401 Unauthorized", "200 OK", "200 OK"], Duration::ZERO, 2)]
#[case::repeated_unauthorized(&["401 Unauthorized"; 6], Duration::ZERO, 4)]
#[tokio::test(start_paused = true)]
async fn credentials_refresh_on_expiry_or_rejection(#[case] answers: &'static [&'static str], #[case] between: Duration, #[case] issued: usize) -> Outcome {
    let (client, requests) = serve(answers.iter().map(|status| answer(status, "{}")))?;
    let issuer = Arc::new(TokenIssuer::default());
    let signed = client.issued(issuer.clone());
    for _ in 0..3 {
        signed.submit(Method::POST, ["devices"], Some(&json!({}))).await.err().filter(|error| !error.is_rejected()).map_or(Ok(()), Err)?;
        advance(between).await;
    }
    assert_eq!((requests()?, issuer.issued.load(Ordering::Relaxed)), (answers.len(), issued));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn fail_fast_isolates_an_unreachable_issuer_by_login() -> Outcome {
    let issuer = Arc::new(TokenIssuer { endpoint: Some(unreachable()?), ..TokenIssuer::default() });
    let (client, requests) = serve([answer("200 OK", r#"{"id":7}"#)])?;
    let signed = client.clone().issued(issuer.clone());
    fail_fast(async {
        let read = signed.get::<Value>(["droplets"], &[]).await.err().ok_or("unexpected credential")?;
        let removed = signed.delete(["droplets", "1"]).await.err().ok_or("unexpected mutation success")?;
        assert!(cause(&read).is_some() && cause(&read) == cause(&removed) && removed.is_rejected(), "{read:?} and then {removed:?}");
        assert_eq!(client.get::<Value>(["droplets", "7"], &[]).await?, json!({ "id": 7 }));
        Ok::<_, Box<dyn Error>>(())
    })
    .await?;
    assert_eq!((issuer.issued.load(Ordering::Relaxed), requests()?), (1, 1));
    Ok(())
}

#[rstest]
#[case::gone("404 Not Found", None)]
#[case::broken("501 Not Implemented", None)]
#[case::unauthorized("401 Unauthorized", Some(401))]
#[tokio::test(start_paused = true)]
async fn issuer_errors_preserve_authentication_status_only(#[case] reply: &str, #[case] status: Option<u16>) -> Outcome {
    let (endpoint, token_requests) = serve(repeat_n(answer(reply, "{}"), 2))?;
    let (client, requests) = serve([])?;
    let signed = client.issued(Arc::new(TokenIssuer { endpoint: Some(endpoint), ..TokenIssuer::default() }));
    let removed = signed.delete(["devices", "1"]).await.err().ok_or("the device counts as removed")?;
    let found = signed.find::<Value>(["devices", "1"]).await.err().ok_or("the device counts as absent")?;
    assert_eq!([&removed, &found].map(|error| (error.status().as_ref().map(StatusCode::as_u16), error.is_rejected())), [(status, true); 2], "token endpoint failure");
    assert_eq!((token_requests()?, requests()?), (2, 0));
    Ok(())
}

// --- [RESOURCES]

#[cfg(feature = "aws")]
#[rstest]
#[case::no_region_yet("", "us-east-1", None)]
#[case::china("cn-north-1", "cn-northwest-1", Some("cn-north-1.amazonaws.com.cn"))]
fn a_region_stays_in_its_partition(#[case] region: &str, #[case] home: &str, #[case] domain: Option<&str>) {
    assert_eq!((aws::home_region(region).as_str(), aws::regional_domain(region).ok().as_deref()), (home, domain));
}

#[cfg(feature = "hostinger")]
#[rstest]
#[case::cents("USD", Some("17.99"))]
#[case::no_smaller_unit("JPY", Some("1799"))]
#[case::thousandths("KWD", Some("1.799"))]
#[case::no_currency_of_iso_4217("???", None)]
#[tokio::test(start_paused = true)]
async fn hostinger_reads_an_amount_in_the_smallest_unit_of_its_currency(#[case] currency: &str, #[case] want: Option<&str>) -> Outcome {
    let subscription = json!({ "id": "1", "currency_code": currency, "total_price": 1_799, "upgrade_prices": [{ "price": 1_799 }] });
    let (client, requests) = serve([answer("200 OK", &json!([subscription]).to_string())])?;
    let found = zirbana_accounts::hostinger::Client::from(client).subscription("1").await?.ok_or("the subscription is missing")?;
    let upgrade = found.upgrade_prices.iter().flatten().find_map(|upgrade| upgrade.price);
    assert_eq!([found.total_price, upgrade].map(|amount| amount.map(|amount| amount.to_string())), [want; 2].map(|amount| amount.map(str::to_owned)));
    requests().map(drop)
}

#[rstest]
#[case::done("completed", Progress::Finished)]
#[case::under_way("in-progress", Progress::Pending { after: None })]
#[case::ended_with_an_error("errored", Progress::Failed { reason: String::new() })]
#[case::unknown("paused", Progress::Awaiting(String::new()))]
#[tokio::test(start_paused = true)]
async fn digitalocean_maps_action_status_to_progress(#[case] status: &str, #[case] want: Progress) -> Outcome {
    let (client, requests) = serve([answer("200 OK", &json!({ "action": { "id": 9, "status": status } }).to_string())])?;
    let followed = digitalocean::Team::new(client.into(), None).status(&Operation::new(Provider::Digitalocean, 9.into())).await?;
    assert_eq!(discriminant(&followed), discriminant(&want), "{followed:?}");
    requests().map(drop)
}

#[rstest]
#[case::queued("200 OK", "scheduling", Progress::Pending { after: None })]
#[case::done("200 OK", "finished", Progress::Finished)]
#[case::cancelled("200 OK", "cancelled", Progress::Failed { reason: String::new() })]
#[case::unknown("200 OK", "paused", Progress::Awaiting(String::new()))]
#[case::forgotten("404 Not Found", "finished", Progress::Expired)]
#[tokio::test]
async fn neon_maps_operation_status_to_progress(#[case] reply: &str, #[case] status: &str, #[case] want: Progress) -> Outcome {
    let operation = json!({ "id": OPERATION, "project_id": "quiet-sun-1", "action": "start_compute", "status": status, "error": "no capacity" });
    let started = json!({ "endpoint": { "id": "ep-1" }, "operations": [operation] });
    let (client, requests) = serve([answer("200 OK", &started.to_string()), answer(reply, &json!({ "operation": operation }).to_string())])?;
    let account = neon::Account::new(client.into(), None, None);
    let neon::Started { content, operation } = account.client.change::<Value>(Method::PATCH, &["projects", "quiet-sun-1", "endpoints", "ep-1"], &json!({})).await?;
    assert_eq!(content, json!({ "endpoint": { "id": "ep-1" } }));
    let followed = account.status(&operation.ok_or("the change started nothing")?).await?;
    assert_eq!(discriminant(&followed), discriminant(&want), "{followed:?}");
    requests().map(drop)
}

#[tokio::test]
async fn a_change_at_neon_waits_tenths_of_a_second_for_its_project_and_for_its_operation() -> Outcome {
    let operation = |status: &str| json!({ "id": OPERATION, "project_id": "quiet-sun-1", "action": "delete_timeline", "status": status });
    let locked = answer("423 Locked", r#"{"code":"","message":"project already has running operations, scheduling of new ones is prohibited"}"#);
    let started = answer("200 OK", &json!({ "branch": {}, "operations": [operation("scheduling")] }).to_string());
    let [running, finished] = ["running", "finished"].map(|status| answer("200 OK", &json!({ "operation": operation(status) }).to_string()));
    let (client, requests) = serve([locked.clone(), locked, started, running.clone(), running, finished])?;
    let (account, start) = (neon::Account::new(client.into(), None, None), Instant::now());
    let sent = account.client.delete(&["projects", "quiet-sun-1", "branches", "br-1"]).await?;
    account.finish(sent.as_ref(), "delete the branch", Duration::from_mins(1)).await?;
    let waited = start.elapsed();
    assert_eq!(((Duration::from_millis(600)..Duration::from_secs(3)).contains(&waited), requests()?), (true, 6), "after {waited:?}");
    Ok(())
}

#[rstest]
#[case::project_listing_with_a_cursor_on_its_last_page(vec![(2, json!({ "cursor": "a" })), (1, json!({ "cursor": "b" }))])]
#[case::project_listing_that_ends_with_a_full_page(vec![(2, json!({ "cursor": "a" })), (0, json!({ "cursor": "a" }))])]
#[case::branch_listing(vec![(1, json!({ "next": "a" })), (1, json!({ "sort_by": "updated_at" }))])]
#[case::listing_without_pages(vec![(3, json!({}))])]
#[tokio::test(start_paused = true)]
async fn neon_reads_each_listing_to_its_end(#[case] pages: Vec<(usize, Value)>) -> Outcome {
    let want = (pages.iter().map(|(count, _)| count).sum::<usize>(), pages.len());
    let (client, requests) = serve(pages.into_iter().map(|(count, pagination)| answer("200 OK", &json!({ "rows": vec![0; count], "pagination": pagination }).to_string())))?;
    let (client, size) = (neon::Client::from(client), NonZero::new(2).ok_or("a page has rows")?);
    let listed = client.rows(["projects"], [("org_id", "org-1")], size, |page: BTreeMap<String, Vec<u8>>| page.into_values().flatten().collect()).try_collect::<Vec<_>>().await?;
    assert_eq!((listed.len(), requests()?), want);
    Ok(())
}

#[rstest]
#[case::only_one(&["org-1"], None, Some("org-1"))]
#[case::several(&["org-1", "org-2"], None, None)]
#[case::declared(&["org-1", "org-2"], Some("org-2"), Some("org-2"))]
#[case::out_of_reach(&["org-1"], Some("org-2"), None)]
#[tokio::test(start_paused = true)]
async fn neon_takes_the_organization_its_key_leaves_no_doubt_about(#[case] listed: &[&str], #[case] declared: Option<&str>, #[case] want: Option<&str>) -> Outcome {
    let organizations = listed.iter().map(|id| json!({ "id": id, "name": "Shop", "plan": "launch" })).collect::<Value>();
    let (client, requests) = serve([answer("200 OK", &json!({ "organizations": organizations }).to_string())])?;
    let account = neon::Account::new(client.into(), declared.map(str::to_owned), None);
    assert_eq!(account.account().await.ok().flatten().as_deref(), want);
    requests().map(drop)
}

#[rstest]
#[case::one_of_several(None, "org-2", true)]
#[case::the_declared_one(Some("org-2"), "org-2", true)]
#[case::beside_the_declared_one(Some("org-1"), "org-2", false)]
#[case::out_of_reach(None, "org-3", false)]
#[tokio::test(start_paused = true)]
async fn a_neon_key_of_two_organizations_reaches_the_one_an_object_was_recorded_in(#[case] declared: Option<&str>, #[case] recorded: &str, #[case] want: bool) -> Outcome {
    let organizations = ["org-1", "org-2"].map(|id| json!({ "id": id, "name": "Shop", "plan": "launch" }));
    let (client, _) = serve([answer("200 OK", &json!({ "organizations": organizations }).to_string())])?;
    assert_eq!(neon::Account::new(client.into(), declared.map(str::to_owned), None).reaches(recorded).await?, want);
    Ok(())
}

#[test]
fn a_batch_reports_a_failed_action_even_when_the_last_succeeds() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| {
        objects.stock("actions", "actions/9", &json!({ "id": 9, "status": "errored" }));
        objects.stock("actions", "actions/10", &json!({ "id": 10, "status": "completed" }));
    });
    online(shelf, async |_| {
        let team = digitalocean::Team::new(digitalocean::Client::connect("token")?, None);
        let sent = MutationBatch::default().then([9, 10].map(|id| ready(Ok(Some(Operation::new(team.provider(), id.into())))))).await?;
        let saved = serde_json::to_value(sent.operation.ok_or("both actions are missing")?)?;
        let progress = team.status(&team.provider().decode(&saved)?).await?;
        assert!(matches!(progress, Progress::Failed { .. }), "{progress:?}");
        Ok(())
    })
}

#[rstest]
#[case::region_of_the_zone(Provider::Google, "europe-west1", true)]
#[case::another_region(Provider::Google, "us-central1", false)]
#[case::zone_that_names_no_region(Provider::Aws, "us-east-1", true)]
fn zone_constraints_follow_provider_region_rules(#[case] provider: Provider, #[case] region: &str, #[case] contained: bool) {
    let selected = Location { region: None, zone: Some("europe-west1-b".to_owned()) };
    assert_eq!(selected.contains(provider, &Location { region: Some(region.to_owned()), zone: None }), contained);
}
