use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use core::{assert_matches, error::Error, future::ready, iter::repeat_n, net::SocketAddr};
use std::{borrow::Cow, io, sync::Arc};

use async_trait::async_trait;
use aws_smithy_runtime_api::client::result::{ConnectorError, SdkError};
use aws_smithy_types::error::ErrorMetadata;
use futures::future::OptionFuture;
use reqwest::{Method, StatusCode, Url, redirect::Policy};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit, TryAcquireError};
use tokio::time::{Instant, advance};
use zirbana_accounts::http::{Client, Grant, Issuer};
use zirbana_accounts::{Provider, ProviderError, Refusal, aws_sdk::write_error, digitalocean, fail_fast};
use zirbana_accounts_tests::Outcome;

use crate::fixtures::{answer, client, serve, unreachable};

// --- [FIXTURES] ------------------------------------------------------------------------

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

// --- [CHANGES]

#[rstest]
#[case::missing("404 Not Found", true)]
#[case::request_timeout("408 Request Timeout", false)]
#[case::conflict("409 Conflict", true)]
#[case::internal_error("500 Internal Server Error", false)]
#[case::unsupported_method("501 Not Implemented", true)]
#[case::overloaded("503 Service Unavailable", false)]
#[tokio::test(start_paused = true)]
async fn a_change_goes_out_once_and_stays_open_unless_its_answer_turns_it_down(#[case] status: &str, #[case] rejected: bool) -> Outcome {
    let (client, requests) = serve([answer(status, "{}")])?;
    let sent = client.submit(Method::POST, ["droplets"], Some(&json!({ "name": "web-1" }))).await;
    assert_eq!((sent.err().as_ref().map(ProviderError::is_rejected), requests()?), (Some(rejected), 1));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_change_that_never_left_was_turned_down() -> Outcome {
    let unconnected = reqwest::get("http://127.0.0.1:0").await.err().ok_or("nobody listens on port 0")?;
    let failures = [
        unreachable()?.delete(["droplets", "1"]).await.err(),
        Client::hosted(Provider::Netbird, "http://netbird.lan:33073/api/")?.write::<Value>(Method::POST, ["setup-keys"], &json!({})).await.err(),
        Some(write_error(Provider::Aws)(SdkError::<ErrorMetadata, _>::dispatch_failure(ConnectorError::io(unconnected.into())))),
    ];
    assert_eq!(failures.each_ref().map(|failure| failure.as_ref().map(ProviderError::is_rejected)), [Some(true); 3], "{failures:?}");
    Ok(())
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
    assert_matches!(removal, Err(ProviderError::NotSent(source)) if source.get_ref().is_some_and(<dyn Error + Send + Sync>::is::<TryAcquireError>), "the refreshed login must respect the lost claim");
    client.ask::<Value>(["query"], &json!({})).await?;
    requests().map(drop)
}

// --- [REACHABILITY]

#[tokio::test(start_paused = true)]
async fn a_host_out_of_reach_is_asked_again_only_after_failing_fast_has_ended() -> Outcome {
    let (client, requests) = serve(repeat_n(String::new(), 4))?;
    let read = async || client.get::<Value>(["droplets"], &[]).await.err();
    let at = fail_fast(async {
        let (first, at) = (read().await, Instant::now());
        let again = [first, read().await, client.delete(["droplets", "1"]).await.err()];
        assert_matches!(&again, [Some(ProviderError::Unreachable { .. }), Some(ProviderError::Unreachable { .. }), Some(removal @ ProviderError::Unreachable { .. })] if removal.is_rejected());
        at
    })
    .await;
    assert_eq!((at.elapsed(), requests()?), (Duration::ZERO, 4));
    assert_matches!(read().await, Some(ProviderError::Sdk { .. }), "a new scope must ask the host again");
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

#[tokio::test(start_paused = true)]
async fn failing_fast_at_the_issuer_of_one_login_leaves_the_others_alone() -> Outcome {
    let issuer = Arc::new(TokenIssuer { endpoint: Some(unreachable()?), ..TokenIssuer::default() });
    let (client, requests) = serve([answer("200 OK", r#"{"id":7}"#)])?;
    let signed = client.clone().issued(issuer.clone());
    let (read, removed, other) = fail_fast(async { (signed.get::<Value>(["droplets"], &[]).await, signed.delete(["droplets", "1"]).await, client.get::<Value>(["droplets", "7"], &[]).await) }).await;
    assert_matches!((&read, &removed), (Err(ProviderError::Unreachable { .. }), Err(removal @ ProviderError::Unreachable { .. })) if removal.is_rejected());
    assert_eq!((other?, issuer.issued.load(Ordering::Relaxed), requests()?), (json!({ "id": 7 }), 1, 1));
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
    let read = client.send(client.request(method.clone(), ["repos", "shop"])?).await.and_then(|answer| answer.decode::<Value>());
    assert_eq!((read.ok(), requests()?), (want, count));
    Ok(())
}

#[rstest]
#[case::another_host("http://192.0.2.1/v2/droplets")]
#[case::another_port("http://127.0.0.1:8001/v2/droplets")]
#[case::another_scheme("https://127.0.0.1:8000/v2/droplets")]
#[case::login_of_its_own("http://ada:secret@127.0.0.1:8000/v2/droplets")]
fn a_link_that_leads_away_from_the_api_gets_no_request(#[case] link: &str) -> Outcome {
    let followed = client(SocketAddr::from(([127, 0, 0, 1], 8_000)))?.to(Method::GET, link);
    assert_matches!(followed.err().and_then(|error| error.refusal()), Some(Refusal::Invalid(_)), "{link}");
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
    let pages = ["page=2", "per_page=200"].map(|next| json!({ "droplets": [1], "links": { "pages": { "next": format!("/v2/droplets?{next}") } } }));
    let (client, requests) = serve(pages.clone().map(|page| answer("200 OK", &page.to_string())))?;
    let listed = digitalocean::Client::from(client).list::<Value>(["droplets"], []).await;
    assert_matches!(listed, Err(ProviderError::Sdk { operation: Cow::Borrowed("read the next page"), .. }), "repeated page in {pages:?}");
    assert_eq!(requests()?, 2);
    Ok(())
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
