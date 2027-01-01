use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use core::{assert_matches, error::Error, future::ready, iter::repeat_n};
use std::io::{self, ErrorKind};
use std::sync::Arc;

use aws_smithy_runtime_api::client::result::{ConnectorError, SdkError};
use aws_smithy_types::error::ErrorMetadata;
use futures::{TryStreamExt, future::OptionFuture};
use reqwest::{Method, StatusCode, redirect::Policy};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::sync::{Semaphore, SemaphorePermit, TryAcquireError};
use tokio::time::{Instant, advance};
use zirbana_accounts::http::{Client, Grant};
use zirbana_accounts::{Provider, ProviderError, Scope, aws_sdk::write_error, cloudflare, digitalocean, fail_fast, neon};
use zirbana_accounts_tests::Outcome;

use crate::fixtures::{answer, serve, unreachable};

// --- [VALUES] --------------------------------------------------------------------------

const CUT: &str = "HTTP/1.1 200 OK\r\ncontent-length: 8\r\nconnection: close\r\n\r\n{";
const WHOLE: &str = "HTTP/1.1 200 OK\r\ncontent-length: 8\r\nconnection: close\r\n\r\n{\"id\":7}";

const DONE: (&str, &str) = ("200 OK", "{}");
const FOUND: (&str, &str) = ("200 OK", r#"{"id":7}"#);
const SIGNED_OUT: (&str, &str) = ("401 Unauthorized", "{}");
const ORGANIZATIONS: (&str, &str) = ("200 OK", r#"{"organizations":[{"id":"org-1","name":"Shop","plan":"launch"},{"id":"org-2","name":"Lab","plan":"free"}]}"#);

const REFUSED: (&str, &str) =
    ("400 Bad Request", r#"{"success":false,"errors":[{"code":1004,"message":"DNS Validation Error","error_chain":[{"code":9021,"message":"Invalid TTL"}]}],"messages":[],"result":null}"#);

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct TokenIssuer {
    issued: Arc<AtomicUsize>,
    endpoint: Option<Client>,
}

impl TokenIssuer {
    fn sign_in(&self, client: &Client) -> Client {
        let issuer = self.clone();
        client.clone().issued(move || issuer.clone().issue(), None)
    }

    async fn issue(self) -> Result<Grant, ProviderError> {
        let issued = self.issued.fetch_add(1, Ordering::Relaxed);
        OptionFuture::from(self.endpoint.as_ref().map(|client| client.get::<Value>(["token"], &[]))).await.transpose()?;
        Grant::new(Provider::Tailscale, "Bearer", &issued.to_string(), Some(Duration::from_hours(1)))
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

const fn turned_down(kind: ErrorKind) -> Result<Value, (ErrorKind, bool)> { Err((kind, true)) }
const fn left_open(kind: ErrorKind) -> Result<Value, (ErrorKind, bool)> { Err((kind, false)) }

async fn read(client: &Client) -> Result<Value, ProviderError> { client.get(["droplets", "7"], &[]).await }
async fn change(client: &Client) -> Result<Value, ProviderError> { client.submit(Method::POST, ["droplets"], Some(&json!({ "name": "web-1" }))).await.map(|_| Value::Null) }

async fn look_up_with_a_login_from(issuer: &Client) -> Result<Value, ProviderError> {
    let signed = TokenIssuer { endpoint: Some(issuer.clone()), ..TokenIssuer::default() }.sign_in(issuer);
    signed.find::<Value>(["devices", "1"]).await.map(Option::unwrap_or_default)
}

fn logins_of_three_changes(between: Duration) -> impl AsyncFn(&Client) -> Result<Value, ProviderError> {
    async move |client: &Client| {
        let issuer = TokenIssuer::default();
        let signed = issuer.sign_in(client);
        for _ in 0..3 {
            change(&signed).await.err().filter(|error| !error.is_rejected()).map_or(Ok(()), Err)?;
            advance(between).await;
        }
        Ok(json!(issuer.issued.load(Ordering::Relaxed)))
    }
}

fn rows_at_neon(limit: Option<&'static str>) -> impl AsyncFn(&Client) -> Result<Value, ProviderError> {
    async move |client: &Client| {
        let rows = |page: Value| page.get("rows").and_then(Value::as_array).cloned().unwrap_or_default();
        let listed = neon::Account::from(client.clone()).client.pages(["projects"], limit.map(|limit| ("limit", limit)), rows).try_collect::<Vec<_>>().await?;
        Ok(json!(listed.len()))
    }
}

fn organizations(declared: Option<&'static str>) -> impl AsyncFn(&Client) -> Result<Value, ProviderError> {
    async move |client: &Client| {
        let account = neon::Account { id: declared.map(str::to_owned), ..client.clone().into() };
        let ordered = account.account().await.ok().flatten();
        Ok(json!([ordered, account.reaches("org-1").await?, account.reaches("org-2").await?, account.reaches("org-3").await?]))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[rstest]
#[case::a_query_with_a_body_after_transient_failures(
    &[("503 Service Unavailable", ""), ("429 Too Many Requests", ""), FOUND],
    async |client: &Client| client.ask::<Value>(["query"], &json!({ "type": "ActualCost" })).await,
    Ok(json!({ "id": 7 }))
)]
#[case::a_read_of_what_was_renamed(&[("301 Moved Permanently\r\nlocation: /repositories/7", ""), FOUND], read, Ok(json!({ "id": 7 })))]
#[case::a_read_led_to_another_host(&[("301 Moved Permanently\r\nlocation: http://192.0.2.1/repositories/7", "")], read, turned_down(ErrorKind::InvalidInput))]
#[case::a_change_of_what_was_renamed(&[("301 Moved Permanently\r\nlocation: /repositories/7", "")], change, turned_down(ErrorKind::InvalidInput))]
#[case::a_listing_that_repeats_a_page(
    &[("200 OK", r#"{"droplets":[1],"links":{"pages":{"next":"/v2/droplets?page=2"}}}"#), ("200 OK", r#"{"droplets":[1],"links":{"pages":{"next":"/v2/droplets?per_page=200"}}}"#)],
    async |client: &Client| digitalocean::Team::from(client.clone()).client.list::<Value>(["droplets"], []).await.map(Value::Array),
    turned_down(ErrorKind::Other)
)]
#[case::a_pause_in_seconds(&[("429 Too Many Requests\r\nretry-after: 7", ""), FOUND], read, Ok(json!({ "id": 7 })), Some(Duration::from_secs(7)))]
#[case::a_pause_in_milliseconds(&[("429 Too Many Requests\r\nretry-after: 9\r\nx-ms-retry-after-ms: 1500", ""), FOUND], read, Ok(json!({ "id": 7 })), Some(Duration::from_millis(1_500)))]
#[case::the_longest_of_several_pauses(
    &[("429 Too Many Requests\r\nx-ms-ratelimit-microsoft.costmanagement-tenant-retry-after: 20\r\nx-ms-ratelimit-microsoft.costmanagement-client-retry-after: 45", ""), FOUND],
    read,
    Ok(json!({ "id": 7 })),
    Some(Duration::from_secs(45))
)]
#[case::a_pause_longer_than_a_request_may_wait(&[("429 Too Many Requests\r\nretry-after: 61", "")], read, turned_down(ErrorKind::ResourceBusy), Some(Duration::ZERO))]
#[case::a_change_that_met_no_host(&[], async |_: &Client| change(&unreachable()?).await, turned_down(ErrorKind::HostUnreachable))]
#[case::a_change_over_plain_http_to_a_hosted_api(
    &[],
    async |_: &Client| change(&Client::hosted(Provider::Netbird, "http://netbird.lan:33073/api/")?).await,
    turned_down(ErrorKind::InvalidInput)
)]
#[case::a_change_of_an_sdk_that_met_no_host(
    &[],
    async |_: &Client| {
        let refused = |failure: reqwest::Error| write_error(Provider::Aws)(SdkError::<ErrorMetadata, _>::dispatch_failure(ConnectorError::io(failure.into())));
        reqwest::get("http://127.0.0.1:0").await.map(|_| Value::Null).map_err(refused)
    },
    turned_down(ErrorKind::HostUnreachable)
)]
#[case::a_change_out_of_time(&[("408 Request Timeout", "")], change, left_open(ErrorKind::TimedOut))]
#[case::a_change_in_conflict(&[("409 Conflict", "")], change, turned_down(ErrorKind::ResourceBusy))]
#[case::a_change_the_plan_of_neon_lacks(
    &[("412 Precondition Failed", "")],
    async |client: &Client| change(&neon::Account::from(client.clone()).client).await,
    turned_down(ErrorKind::Unsupported)
)]
#[case::a_change_that_broke_its_server(&[("500 Internal Server Error", "")], change, left_open(ErrorKind::Other))]
#[case::a_change_by_an_unknown_method(&[("501 Not Implemented", "")], change, turned_down(ErrorKind::Unsupported))]
#[case::a_refusal_of_cloudflare_with_the_codes_of_its_causes(
    &[REFUSED],
    async |client: &Client| change(&cloudflare::Account::from(client.clone()).client).await.or_else(|refused| Ok(json!(refused.codes()))),
    Ok(json!([1_004, 9_021]))
)]
#[case::a_path_with_a_slash_in_a_name(&[], async |client: &Client| client.url(["images", "web/1"]).map(|url| json!(url.path())), Ok(json!("/v2/images/web%2F1")))]
#[case::a_path_to_the_parent(&[], async |client: &Client| client.url(["droplets", "..", "account"]).map(|url| json!(url.path())), turned_down(ErrorKind::InvalidInput))]
#[case::a_link_to_another_host(&[], async |client: &Client| client.to(Method::GET, "http://192.0.2.1/v2/droplets").map(|_| Value::Null), turned_down(ErrorKind::InvalidInput))]
#[case::a_link_with_a_login_of_its_own(
    &[],
    async |client: &Client| client.to(Method::GET, &client.url(["droplets"])?.as_str().replace("//", "//ada:secret@")).map(|_| Value::Null),
    turned_down(ErrorKind::InvalidInput)
)]
#[case::a_login_that_lasts(&[DONE; 3], logins_of_three_changes(Duration::from_mins(25)), Ok(json!(1)))]
#[case::a_login_shortly_before_its_end(&[DONE; 3], logins_of_three_changes(Duration::from_mins(55)), Ok(json!(3)))]
#[case::a_login_refused_once(&[DONE, SIGNED_OUT, DONE, DONE], logins_of_three_changes(Duration::ZERO), Ok(json!(2)))]
#[case::a_login_refused_for_good(&[SIGNED_OUT; 6], logins_of_three_changes(Duration::ZERO), Ok(json!(4)))]
#[case::a_lookup_without_a_token_server(&[("404 Not Found", "")], look_up_with_a_login_from, turned_down(ErrorKind::HostUnreachable))]
#[case::a_lookup_the_token_server_refuses(&[SIGNED_OUT], look_up_with_a_login_from, turned_down(ErrorKind::PermissionDenied))]
#[case::projects_of_neon_with_a_cursor_on_the_last_page(
    &[("200 OK", r#"{"rows":[1,2],"pagination":{"cursor":"a"}}"#), ("200 OK", r#"{"rows":[3],"pagination":{"cursor":"b"}}"#)],
    rows_at_neon(Some("2")),
    Ok(json!(3))
)]
#[case::projects_of_neon_without_a_limit(
    &[("200 OK", r#"{"rows":[1,2],"pagination":{"cursor":"a"}}"#), ("200 OK", r#"{"rows":[3],"pagination":{"cursor":"b"}}"#), ("200 OK", r#"{"rows":[],"pagination":{"cursor":"b"}}"#)],
    rows_at_neon(None),
    Ok(json!(3))
)]
#[case::branches_of_neon(
    &[("200 OK", r#"{"rows":[1],"pagination":{"next":"a"}}"#), ("200 OK", r#"{"rows":[2],"pagination":{"sort_by":"updated_at"}}"#)],
    rows_at_neon(Some("2")),
    Ok(json!(2))
)]
#[case::several_organizations_of_a_neon_key(&[ORGANIZATIONS], organizations(None), Ok(json!([null, true, true, false])))]
#[case::a_declared_organization_of_a_neon_key(&[ORGANIZATIONS], organizations(Some("org-2")), Ok(json!(["org-2", false, true, false])))]
#[case::a_declared_organization_out_of_reach(&[ORGANIZATIONS], organizations(Some("org-3")), Ok(json!([null, false, false, false])))]
#[tokio::test(start_paused = true)]
async fn a_request_ends_by_what_answers_it(
    #[case] answers: &'static [(&'static str, &'static str)],
    #[case] ask: impl AsyncFn(&Client) -> Result<Value, ProviderError>,
    #[case] want: Result<Value, (ErrorKind, bool)>,
    #[case(default(None))] waited: Option<Duration>,
) -> Outcome {
    let (client, all_answered) = serve(answers.iter().map(|(head, body)| answer(head, body)))?;
    let began = Instant::now();
    let ended = ask(&client).await;
    let elapsed = began.elapsed();
    assert_eq!(ended.as_ref().map_err(|error| (error.kind(), error.is_rejected())), want.as_ref().map_err(|want| *want), "{ended:?}");
    assert!(waited.is_none_or(|waited| waited.abs_diff(elapsed) <= Duration::from_millis(1)), "after {elapsed:?}");
    all_answered()
}

#[tokio::test(start_paused = true)]
async fn losing_ownership_stops_mutation_retries_but_allows_queries() -> Outcome {
    let retries = [answer("429 Too Many Requests", ""), answer("401 Unauthorized", "")];
    let permits = Semaphore::new(retries.len());
    let (server, all_answered) = serve(retries.into_iter().chain([answer("200 OK", "{}")]))?;
    let endpoint = server.url([])?;
    let retry = reqwest::retry::for_host(endpoint.host_str().ok_or("missing loopback host")?.to_owned()).no_budget().classify_fn(|attempt| match attempt.status() {
        Some(StatusCode::TOO_MANY_REQUESTS) => attempt.retryable(),
        _ => attempt.success(),
    });
    let client = Client::new(Provider::Digitalocean, reqwest::Client::builder().retry(retry).redirect(Policy::none()).build()?, endpoint)?;
    let client = TokenIssuer::default().sign_in(&client.fenced(move || ready(permits.try_acquire().map(SemaphorePermit::forget).map_err(io::Error::other))));
    let removal = client.delete(["droplets", "1"]).await;
    assert_matches!(removal, Err(ProviderError::NotSent(source)) if source.get_ref().is_some_and(<dyn Error + Send + Sync>::is::<TryAcquireError>), "the refreshed login must respect the lost claim");
    client.ask::<Value>(["query"], &json!({})).await?;
    all_answered()
}

// --- [REACHABILITY]

#[rstest]
#[case::one_that_never_answered(&[("", 4), (WHOLE, 1)], [Err(ErrorKind::HostUnreachable); 4])]
#[case::one_that_answered_before(&[(CUT, 4), (WHOLE, 1), ("", 4), (WHOLE, 2)], [Err(ErrorKind::Other), Ok(()), Err(ErrorKind::Other), Ok(())])]
#[tokio::test(start_paused = true)]
async fn a_silent_host_is_asked_again_while_failing_fast_only_where_it_has_answered(#[case] answers: &'static [(&'static str, usize)], #[case] want: [Result<(), ErrorKind>; 4]) -> Outcome {
    let (client, all_answered) = serve(answers.iter().flat_map(|(answer, times)| repeat_n((*answer).to_owned(), *times)))?;
    let read = async || read(&client).await.map(drop).map_err(|error| error.kind());
    let read_fast = fail_fast(async { [read().await, read().await, read().await, read().await] }).await;
    assert_eq!((read_fast, read().await), (want, Ok(())), "the last read asks the host in any case");
    all_answered()
}

#[tokio::test(start_paused = true)]
async fn failing_fast_at_the_issuer_of_one_login_leaves_the_others_alone() -> Outcome {
    let issuer = TokenIssuer { endpoint: Some(unreachable()?), ..TokenIssuer::default() };
    let (client, all_answered) = serve([WHOLE.to_owned()])?;
    let signed = issuer.sign_in(&client);
    let (refused, removed, other) = fail_fast(async { (read(&signed).await, signed.delete(["droplets", "1"]).await, read(&client).await) }).await;
    assert_matches!((&refused, &removed), (Err(ProviderError::Unreachable { .. }), Err(removal @ ProviderError::Unreachable { .. })) if removal.is_rejected());
    assert_eq!((other?, issuer.issued.load(Ordering::Relaxed)), (json!({ "id": 7 }), 1));
    all_answered()
}
