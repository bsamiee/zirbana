use core::error::Error;
use core::sync::atomic::{AtomicUsize, Ordering};
use core::time::Duration;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use async_trait::async_trait;
use aws_credential_types::provider::error::CredentialsError;
use aws_smithy_runtime_api::client::result::{ConnectorError, SdkError};
use aws_smithy_runtime_api::http::Response;
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::error::ErrorMetadata;
use bytes::Bytes;
use futures::TryStreamExt;
use google_cloud_gax::error;
use google_cloud_gax::error::rpc::Status;
use reqwest::header::{HeaderMap, RETRY_AFTER};
use reqwest::redirect::Policy;
use reqwest::{Method, StatusCode, Url};
use rstest::rstest;
use serde_json::{Value, json};
use tokio::time::{Instant, advance};
use zirbana_accounts::aws_sdk::write_error;
use zirbana_accounts::http::{Client, Grant, Issuer};
use zirbana_accounts::{Location, Operation, Progress, Provider, ProviderError, Scope as _, azure, cloudflare, digitalocean, google, look_once};

// --- [FIXTURES] ------------------------------------------------------------------------

fn client(address: impl core::fmt::Display) -> Result<Client, Box<dyn Error>> {
    let http = reqwest::Client::builder().redirect(Policy::none()).build()?;
    Ok(Client::new(Provider::Digitalocean, http, Url::parse(&format!("http://{address}/v2/"))?)?)
}

fn serve(answers: Vec<String>) -> Result<(Client, JoinHandle<io::Result<usize>>), Box<dyn Error>> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let address = listener.local_addr()?;
    let served = thread::spawn(move || {
        answers.iter().try_fold(0, |count, answer| {
            let (mut stream, _) = listener.accept()?;
            let mut request = BufReader::new(stream.try_clone()?);
            let head = request.by_ref().lines().map_while(Result::ok).take_while(|line| !line.is_empty()).collect::<Vec<_>>();
            let length = head.iter().find_map(|line| line.to_ascii_lowercase().strip_prefix("content-length: ")?.parse().ok()).unwrap_or_default();
            io::copy(&mut request.take(length), &mut io::sink())?;
            stream.write_all(answer.as_bytes())?;
            Ok(count + 1)
        })
    });
    Ok((client(address)?, served))
}

fn answer(status: &str, body: &str) -> String { format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()) }

fn limited(body: &'static str) -> error::Error {
    let status = Status::try_from(&Bytes::from_static(body.as_bytes())).unwrap_or_default();
    error::Error::service_with_http_metadata(status, Some(403), None)
}

#[derive(Debug, Default)]
struct Desk(AtomicUsize);

#[async_trait]
impl Issuer for Desk {
    async fn issue(&self) -> Result<Grant, ProviderError> {
        let issued = self.0.fetch_add(1, Ordering::Relaxed);
        Grant::new(Provider::Tailscale, "Bearer", &issued.to_string(), Some(Duration::from_hours(1)))
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::met_a_change_under_way("409 Conflict", true)]
#[case::failed_inside_the_provider("500 Internal Server Error", false)]
#[case::unknown_to_the_provider("501 Not Implemented", true)]
#[tokio::test(start_paused = true)]
async fn a_change_is_rejected_only_when_it_cannot_have_taken_effect(#[case] reply: &str, #[case] rejected: bool) -> Result<(), Box<dyn Error>> {
    let (client, served) = serve(vec![answer(reply, "{}")])?;
    let written = client.write::<Value>(Method::POST, ["droplets"], &json!({ "name": "web-1" })).await;
    assert_eq!(written.err().as_ref().map(ProviderError::is_rejected), Some(rejected));
    assert_eq!(served.join().map_err(|_| "the server stopped")??, 1, "a change is sent once");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_change_no_server_received_is_rejected() -> Result<(), Box<dyn Error>> {
    let closed = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let written = client(closed)?.delete(["droplets", "1"]).await;
    assert_eq!(written.err().as_ref().map(ProviderError::is_rejected), Some(true));
    let unbuilt = Client::hosted(Provider::Netbird, "http://netbird.lan:33073/api/")?.write::<Value>(Method::POST, ["setup-keys"], &json!({})).await;
    assert_eq!(unbuilt.err().as_ref().map(ProviderError::is_rejected), Some(true));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn one_work_asks_a_provider_that_never_answered_once() -> Result<(), Box<dyn Error>> {
    let (client, served) = serve(vec![String::new(); 4])?;
    let look = async || client.get::<Value>(["droplets"], &[]).await.err().ok_or("the provider answered");
    let (first, at) = look_once(async {
        let (first, at) = (look().await?, Instant::now());
        let again = [look().await?, client.delete(["droplets", "1"]).await.err().ok_or("the change was sent")?];
        assert_eq!(again.map(|error| (error.to_string(), error.is_rejected())), [(); 2].map(|()| (first.to_string(), true)));
        Ok::<_, Box<dyn Error>>((first, at))
    })
    .await?;
    assert_eq!((at.elapsed(), served.join().map_err(|_| "the server stopped")??), (Duration::ZERO, 4));
    assert!(look().await?.to_string() != first.to_string() && at.elapsed() > Duration::ZERO, "another work looks again");
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_provider_that_answered_once_is_asked_again_after_a_failure() -> Result<(), Box<dyn Error>> {
    let (found, cut) = (|| answer("200 OK", r#"{"id":7}"#), "HTTP/1.1 200 OK\r\ncontent-length: 8\r\nconnection: close\r\n\r\n{".to_owned());
    let (client, served) = serve([vec![cut; 4], vec![found()], vec![String::new(); 4], vec![found()]].concat())?;
    let read = async || client.get::<Value>(["droplets", "7"], &[]).await.ok();
    assert_eq!(look_once(async { [read().await, read().await, read().await, read().await] }).await, [None, Some(json!({ "id": 7 })), None, Some(json!({ "id": 7 }))]);
    assert_eq!(served.join().map_err(|_| "the server stopped")??, 10);
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn cloudflare_says_why_it_refuses_a_deletion_as_it_does_for_a_write() -> Result<(), Box<dyn Error>> {
    let refusal = answer("403 Forbidden", r#"{"success":false,"errors":[{"code":10000,"message":"Authentication error"}],"messages":[],"result":null}"#);
    let (client, _) = serve(vec![refusal.clone(), refusal])?;
    let client = cloudflare::Client::from(client);
    let written = client.write::<Value>(client.request(Method::PUT, ["zones", "1"])?).await.map(drop);
    for refused in [written, client.delete(["zones", "1"]).await] {
        let told = refused.err().ok_or("the change counts as made")?;
        assert!(told.is_rejected() && told.to_string().ends_with("answered 403 Forbidden: 10000: Authentication error"), "{told}");
    }
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_read_is_repeated_until_the_provider_answers() -> Result<(), Box<dyn Error>> {
    let (client, served) = serve(vec![String::new(), answer("503 Service Unavailable", ""), answer("429 Too Many Requests", ""), answer("200 OK", r#"{"id":7}"#)])?;
    let query = client.request(Method::POST, ["query"])?.json(&json!({ "type": "ActualCost" }));
    assert_eq!(client.query(query).await?.decode::<Value>()?, json!({ "id": 7 }), "a query with a body is a read too");
    assert_eq!(served.join().map_err(|_| "the server stopped")??, 4);
    Ok(())
}

#[rstest]
#[case::renamed(&Method::GET, 2, Some(json!({ "id": 7 })))]
#[case::a_change_is_not_sent_elsewhere(&Method::PATCH, 1, None)]
#[tokio::test(start_paused = true)]
async fn a_read_follows_what_the_provider_moved(#[case] method: &Method, #[case] requests: usize, #[case] want: Option<Value>) -> Result<(), Box<dyn Error>> {
    let moved = "HTTP/1.1 301 Moved Permanently\r\nlocation: /repositories/7\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_owned();
    let (client, served) = serve([moved, answer("200 OK", r#"{"id":7}"#)].into_iter().take(requests).collect())?;
    let read = client.send(client.request(method.clone(), ["repos", "shop"])?).await?;
    assert_eq!((read.decode::<Value>().ok(), served.join().map_err(|_| "the server stopped")??), (want, requests));
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn an_aws_write_is_rejected_only_when_it_cannot_have_taken_effect() -> Result<(), Box<dyn Error>> {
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
#[case::over_the_rate_of_an_older_service(limited(r#"{"error":{"code":403,"message":"Rate Limit Exceeded","errors":[{"domain":"usageLimits","reason":"rateLimitExceeded"}]}}"#), Some(429), true)]
#[case::over_the_operations_it_may_run(
    limited(r#"{"error":{"code":403,"message":"Rate Limit Exceeded","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":"CONCURRENT_OPERATIONS_QUOTA_EXCEEDED"}]}}"#),
    Some(429),
    true
)]
#[case::without_the_permission(limited(r#"{"error":{"code":403,"message":"Required permission","errors":[{"domain":"global","reason":"forbidden"}]}}"#), Some(403), true)]
#[case::unanswered(error::Error::timeout("no answer within a minute"), None, false)]
#[case::failed_inside(error::Error::exhausted(error::Error::http(503, HeaderMap::new(), Bytes::new())), Some(503), false)]
#[case::without_a_credential(error::Error::authentication(error::CredentialsError::from_msg(false, "invalid_grant")), Some(401), true)]
fn a_google_write_keeps_what_the_last_answer_said(#[case] source: error::Error, #[case] status: Option<u16>, #[case] rejected: bool) {
    let failure = google::write_error("insert the instance")(source);
    assert_eq!((failure.status().as_ref().map(StatusCode::as_u16), failure.is_rejected()), (status, rejected), "{failure}");
}

#[rstest]
#[case::whose_token_was_refused(ProviderError::sdk(Provider::Google, "issue an access token")(error::CredentialsError::from_msg(false, "invalid_grant")).into(), Some(401))]
#[case::whose_token_endpoint_was_lost(ProviderError::sdk(Provider::Google, "issue an access token")(error::CredentialsError::from_msg(true, "connection reset by peer")).into(), None)]
#[case::whose_own_answer_was_lost("connection reset by peer".into(), None)]
fn an_object_store_keeps_what_its_credential_was_told(#[case] source: Box<dyn Error + Send + Sync>, #[case] status: Option<u16>) {
    let failure = object_store::Error::Generic { store: "account", source };
    assert_eq!(zirbana_accounts::object_store::status(&failure).as_ref().map(StatusCode::as_u16), status, "{failure}");
}

#[test]
fn a_google_write_throttled_to_the_end_says_when_to_ask_again() {
    let throttled = error::Error::http(429, HeaderMap::from_iter([(RETRY_AFTER, 7.into())]), Bytes::new());
    let failure = google::write_error("insert the instance")(error::Error::exhausted(throttled));
    assert_eq!((failure.status(), failure.is_rejected(), failure.retry_after()), (Some(StatusCode::TOO_MANY_REQUESTS), true, Some(Duration::from_secs(7))));
}

#[rstest]
#[case::while_it_lasts(&["200 OK", "200 OK", "200 OK"], Duration::from_mins(25), 1)]
#[case::once_it_ended(&["200 OK", "200 OK", "200 OK"], Duration::from_mins(55), 3)]
#[case::once_it_was_refused(&["200 OK", "401 Unauthorized", "200 OK", "200 OK"], Duration::ZERO, 2)]
#[case::and_never_again_for_a_right_it_lacks(&["401 Unauthorized", "401 Unauthorized", "401 Unauthorized", "401 Unauthorized", "401 Unauthorized", "401 Unauthorized"], Duration::ZERO, 4)]
#[tokio::test(start_paused = true)]
async fn a_credential_is_issued_again_only_when_it_ended(#[case] answers: &[&str], #[case] between: Duration, #[case] issued: usize) -> Result<(), Box<dyn Error>> {
    let (client, served) = serve(answers.iter().map(|status| answer(status, "{}")).collect())?;
    let desk = Arc::new(Desk::default());
    let signed = client.issued(Arc::clone(&desk) as Arc<dyn Issuer>);
    for _ in 0..3 {
        signed.submit(Method::POST, ["devices"], Some(&json!({}))).await.err().filter(|error| !error.is_rejected()).map_or(Ok(()), Err)?;
        advance(between).await;
    }
    assert_eq!((served.join().map_err(|_| "the server stopped")??, desk.0.load(Ordering::Relaxed)), (answers.len(), issued));
    Ok(())
}

#[derive(Debug)]
struct Vault(AtomicUsize, String);

#[async_trait]
impl Issuer for Vault {
    async fn issue(&self) -> Result<Grant, ProviderError> {
        self.0.fetch_add(1, Ordering::Relaxed);
        let token = reqwest::get(&self.1).await.map_err(ProviderError::sdk(Provider::Azure, "issue an access token"))?;
        Grant::new(Provider::Azure, "Bearer", token.status().as_str(), None)
    }
}

#[tokio::test(start_paused = true)]
async fn an_issuer_nobody_reaches_is_asked_once_and_closes_the_provider_to_no_other_login() -> Result<(), Box<dyn Error>> {
    let vault = Arc::new(Vault(AtomicUsize::default(), format!("http://{}", TcpListener::bind("127.0.0.1:0")?.local_addr()?)));
    let (client, served) = serve(vec![answer("200 OK", r#"{"id":7}"#)])?;
    let signed = client.clone().issued(Arc::clone(&vault) as Arc<dyn Issuer>);
    look_once(async {
        let read = signed.get::<Value>(["droplets"], &[]).await.err().ok_or("nobody issued a credential")?;
        let removed = signed.delete(["droplets", "1"]).await.err().ok_or("the change was sent")?;
        assert_eq!((read.to_string(), read.is_rejected(), removed.is_rejected()), (removed.to_string(), true, true));
        assert_eq!(client.get::<Value>(["droplets", "7"], &[]).await?, json!({ "id": 7 }));
        Ok::<_, Box<dyn Error>>(())
    })
    .await?;
    assert_eq!((vault.0.load(Ordering::Relaxed), served.join().map_err(|_| "the server stopped")??), (1, 1));
    Ok(())
}

#[derive(Debug)]
struct Office(Client);

#[async_trait]
impl Issuer for Office {
    async fn issue(&self) -> Result<Grant, ProviderError> { Grant::new(Provider::Tailscale, "Bearer", &self.0.get::<String>(["token"], &[]).await?, None) }
}

#[rstest]
#[case::gone("404 Not Found", None)]
#[case::broken("501 Not Implemented", None)]
#[case::refusing_the_login("401 Unauthorized", Some(401))]
#[tokio::test(start_paused = true)]
async fn a_token_endpoint_says_nothing_about_the_resource(#[case] reply: &str, #[case] status: Option<u16>) -> Result<(), Box<dyn Error>> {
    let (office, issued) = serve(vec![answer(reply, "{}"), answer(reply, "{}")])?;
    let (client, served) = serve(Vec::new())?;
    let signed = client.issued(Arc::new(Office(office)));
    let removed = signed.delete(["devices", "1"]).await.err().ok_or("the device counts as removed")?;
    let found = signed.find::<Value>(["devices", "1"]).await.err().ok_or("the device counts as absent")?;
    assert_eq!([&removed, &found].map(|error| (error.status().as_ref().map(StatusCode::as_u16), error.is_rejected())), [(status, true); 2], "nothing was sent to the device");
    assert_eq!((issued.join().map_err(|_| "the server stopped")??, served.join().map_err(|_| "the server stopped")??), (2, 0));
    Ok(())
}

#[rstest]
#[case::plain("/subscriptions/prod/resourceGroups/shop/providers/Microsoft.Compute/disks/data")]
#[case::not_ascii("/subscriptions/prod/resourceGroups/größe/providers/Microsoft.Compute/disks/data")]
fn an_azure_id_addresses_one_resource_however_often_it_is_read_back(#[case] id: &str) -> Result<(), Box<dyn Error>> {
    let client = azure::Client::connect(azure::Credential::AccessToken("token"), Some("login.microsoftonline.com"))?;
    let subscription = azure::Subscription { client, id: "prod".to_owned(), group: None, location: Location::default() };
    let address = |named: &str| subscription.url(azure::ResourceType { namespace: "Microsoft.Compute", name: "disks", version: azure::DISK_API }, named);
    let read = address(id)?;
    assert_eq!(address(read.path())?, read, "an ID that a read gave back names another resource");
    Ok(())
}

#[rstest]
#[case::done("completed", Some(Progress::Finished))]
#[case::under_way("in-progress", Some(Progress::Pending { after: None }))]
#[case::ended_with_an_error("errored", Some(Progress::Failed { reason: "action 9 ended with an error".to_owned() }))]
#[case::in_a_state_nobody_named("paused", None)]
#[tokio::test(start_paused = true)]
async fn an_action_fails_only_when_the_provider_says_so(#[case] status: &str, #[case] want: Option<Progress>) -> Result<(), Box<dyn Error>> {
    let (client, _) = serve(vec![answer("200 OK", &json!({ "action": { "id": 9, "status": status } }).to_string())])?;
    let followed = digitalocean::Team::new(client.into(), None).status(&Operation::new(Provider::Digitalocean, 9.into())).await;
    assert_eq!(followed.ok(), want);
    Ok(())
}

#[rstest]
#[case::region_of_the_zone(Provider::Google, "europe-west1", true)]
#[case::another_region(Provider::Google, "us-central1", false)]
#[case::zone_that_names_no_region(Provider::Aws, "us-east-1", true)]
fn a_zone_selects_the_region_it_names(#[case] provider: Provider, #[case] region: &str, #[case] contained: bool) {
    let selected = Location { region: None, zone: Some("europe-west1-b".to_owned()) };
    assert_eq!(selected.contains(provider, &Location { region: Some(region.to_owned()), zone: None }), contained);
}

#[tokio::test(start_paused = true)]
async fn a_listing_that_returns_to_a_page_it_gave_is_refused() -> Result<(), Box<dyn Error>> {
    let pages = [r#"{"items":[1],"next":"/v2/droplets?page=2"}"#, r#"{"items":[2],"next":"/v2/droplets?page=1"}"#];
    let (client, served) = serve(pages.map(|page| answer("200 OK", page)).to_vec())?;
    let first = client.request(Method::GET, ["droplets"])?.query(&[("page", "1")]).build()?;
    let listed = client.follow(first.url().clone(), |page: &mut Value| page.get("next")?.as_str().map(str::to_owned));
    let listed: Result<Vec<Value>, _> = listed.try_collect().await;
    assert!(listed.is_err(), "{listed:?}");
    assert_eq!(served.join().map_err(|_| "the server stopped")??, 2);
    Ok(())
}
