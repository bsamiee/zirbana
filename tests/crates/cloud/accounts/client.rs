use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use core::{error::Error, future::ready, iter::repeat_n, net::SocketAddr};
use std::io::{self, BufRead, BufReader, Read, Write};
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
use zirbana_accounts::aws_sdk::write_error;
use zirbana_accounts::http::{Client, Grant, Issuer};
use zirbana_accounts::{Location, MutationBatch, Operation, Progress, Provider, ProviderError, Refusal, Scope, azure, cloudflare, digitalocean, fail_fast, google, uncontended};
use zirbana_accounts_tests::{Outcome, Shelf, online};

// --- [FIXTURES] ------------------------------------------------------------------------

fn client(address: SocketAddr) -> Outcome<Client> {
    let http = reqwest::Client::builder().redirect(Policy::none()).build()?;
    Ok(Client::new(Provider::Digitalocean, http, Url::parse(&format!("http://{address}/v2/"))?)?)
}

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
#[case::conflict("409 Conflict", true)]
#[case::internal_error("500 Internal Server Error", false)]
#[case::unsupported_method("501 Not Implemented", true)]
#[tokio::test(start_paused = true)]
async fn mutation_status_distinguishes_rejection_from_uncertainty(#[case] reply: &str, #[case] rejected: bool) -> Outcome {
    let (client, requests) = serve([answer(reply, "{}")])?;
    let written = client.write::<Value>(Method::POST, ["droplets"], &json!({ "name": "web-1" })).await;
    assert_eq!(written.err().as_ref().map(ProviderError::is_rejected), Some(rejected));
    assert_eq!(requests()?, 1, "mutation request count");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn contention_retry_does_not_dispatch_after_deadline() {
    let start = Instant::now();
    let send = async || match start.elapsed() {
        Duration::ZERO => {
            advance(Duration::from_mins(4) - Duration::from_millis(1)).await;
            Err(Provider::Azure.refuse("disk", Refusal::State("busy")))
        }
        _ => Ok(()),
    };
    let result = uncontended(|error| matches!(error.refusal(), Some(Refusal::State(_))), send).await;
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
    let client = client.fenced(move || ready(permits.try_acquire().map(SemaphorePermit::forget))).issued(Arc::new(TokenIssuer::default()));
    let removal = client.delete(["droplets", "1"]).await;
    core::assert_matches!(removal, Err(ProviderError::NotSent(source)) if source.is::<TryAcquireError>(), "the refreshed login must respect the lost claim");
    client.ask::<Value>(["query"], &json!({})).await?;
    requests().map(drop)
}

#[tokio::test(start_paused = true)]
async fn unsent_mutations_are_rejected() -> Outcome {
    let closed = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let written = client(closed)?.delete(["droplets", "1"]).await;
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
        assert!(error.is_rejected() && error.to_string().ends_with("answered 403 Forbidden: 10000: Authentication error"), "{error}");
    }
    requests().map(drop)
}

// --- [REACHABILITY]

#[tokio::test(start_paused = true)]
async fn fail_fast_caches_an_unreachable_host_until_the_scope_ends() -> Outcome {
    let (client, requests) = serve(repeat_n(String::new(), 4))?;
    let look = async || client.get::<Value>(["droplets"], &[]).await.err().ok_or("unexpected response");
    let (first, at) = fail_fast(async {
        let (first, at) = (look().await?, Instant::now());
        let again = [look().await?, client.delete(["droplets", "1"]).await.err().ok_or("unexpected mutation success")?];
        assert_eq!(again.map(|error| (error.to_string(), error.is_rejected())), [(); 2].map(|()| (first.to_string(), true)));
        Ok::<_, Box<dyn Error>>((first, at))
    })
    .await?;
    assert_eq!((at.elapsed(), requests()?), (Duration::ZERO, 4));
    assert!(look().await?.to_string() != first.to_string() && at.elapsed() > Duration::ZERO, "a new scope must retry the host");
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
#[case::renamed(&Method::GET, 2, Some(json!({ "id": 7 })))]
#[case::mutation(&Method::PATCH, 1, None)]
#[tokio::test(start_paused = true)]
async fn only_reads_follow_redirects(#[case] method: &Method, #[case] count: usize, #[case] want: Option<Value>) -> Outcome {
    let moved = "HTTP/1.1 301 Moved Permanently\r\nlocation: /repositories/7\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned();
    let (client, requests) = serve([moved, answer("200 OK", r#"{"id":7}"#)].into_iter().take(count))?;
    let read = client.send(client.request(method.clone(), ["repos", "shop"])?).await?;
    assert_eq!((read.decode::<Value>().ok(), requests()?), (want, count));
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
    assert_eq!(zirbana_accounts::object_store::status(&failure).as_ref().map(StatusCode::as_u16), status, "{failure}");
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
    let issuer = Arc::new(TokenIssuer { endpoint: Some(client(TcpListener::bind("127.0.0.1:0")?.local_addr()?)?), ..TokenIssuer::default() });
    let (client, requests) = serve([answer("200 OK", r#"{"id":7}"#)])?;
    let signed = client.clone().issued(issuer.clone());
    fail_fast(async {
        let read = signed.get::<Value>(["droplets"], &[]).await.err().ok_or("unexpected credential")?;
        let removed = signed.delete(["droplets", "1"]).await.err().ok_or("unexpected mutation success")?;
        assert_eq!((read.to_string(), read.is_rejected(), removed.is_rejected()), (removed.to_string(), true, true));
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
#[test]
fn regions_in_the_isolated_partitions_stay_in_their_partition() {
    for (region, home) in [("us-iso-west-1", "us-iso-east-1"), ("us-isob-east-1", "us-isob-east-1"), ("eu-isoe-west-1", "eu-isoe-west-1"), ("us-isof-east-1", "us-isof-south-1")] {
        assert_eq!(zirbana_accounts::aws::home_region(region), home, "{region}");
    }
}

#[rstest]
#[case::plain("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/disks/data")]
#[case::not_ascii("/subscriptions/prod/resourceGroups/größe/providers/Microsoft.Compute/disks/data")]
fn azure_resource_paths_round_trip_without_double_encoding(#[case] id: &str) -> Outcome {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    let subscription = azure::Subscription { client, id: "prod".to_owned(), group: None, location: Location::default() };
    let address = |named: &str| subscription.url(azure::ResourceType { namespace: "Microsoft.Compute", name: "disks", version: azure::DISK_API }, named);
    let read = address(id)?;
    assert_eq!(address(read.path())?, read, "Azure path changed after a second encoding");
    Ok(())
}

#[rstest]
#[case::done("completed", Some(Progress::Finished))]
#[case::under_way("in-progress", Some(Progress::Pending { after: None }))]
#[case::ended_with_an_error("errored", Some(Progress::Failed { reason: "action 9 ended with an error".to_owned() }))]
#[case::unknown_status("paused", None)]
#[tokio::test(start_paused = true)]
async fn digitalocean_maps_action_status_to_progress(#[case] status: &str, #[case] want: Option<Progress>) -> Outcome {
    let (client, requests) = serve([answer("200 OK", &json!({ "action": { "id": 9, "status": status } }).to_string())])?;
    let followed = digitalocean::Team::new(client.into(), None).status(&Operation::new(Provider::Digitalocean, 9.into())).await;
    assert_eq!(followed.ok(), want);
    requests().map(drop)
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
