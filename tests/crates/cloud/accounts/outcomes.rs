use core::error::Error;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::thread::{self, JoinHandle};

use aws_smithy_runtime_api::client::result::SdkError;
use aws_smithy_runtime_api::http::{Response, StatusCode};
use aws_smithy_types::body::SdkBody;
use aws_smithy_types::error::ErrorMetadata;
use futures::TryStreamExt;
use reqwest::{Method, Url};
use rstest::rstest;
use serde_json::{Value, json};
use zirbana_accounts::aws_sdk::write_error;
use zirbana_accounts::http::Client;
use zirbana_accounts::{Location, Provider, ProviderError};

// --- [FIXTURES] ------------------------------------------------------------------------

fn client(address: impl core::fmt::Display) -> Result<Client, Box<dyn Error>> { Ok(Client::new(Provider::Digitalocean, reqwest::Client::new(), Url::parse(&format!("http://{address}/v2/"))?)?) }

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

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::refused_by_the_provider(&answer("422 Unprocessable Entity", "{}"), true)]
#[case::lost_after_it_was_sent("", false)]
#[case::failed_inside_the_provider(&answer("500 Internal Server Error", "{}"), false)]
#[case::met_a_change_under_way(&answer("409 Conflict", "{}"), false)]
#[case::answered_unreadably(&answer("201 Created", "<html>"), false)]
#[tokio::test]
async fn a_change_is_rejected_only_when_it_cannot_have_taken_effect(#[case] reply: &str, #[case] rejected: bool) -> Result<(), Box<dyn Error>> {
    let (client, served) = serve(vec![reply.to_owned()])?;
    let written = client.write::<Value>(Method::POST, ["droplets"], &json!({ "name": "web-1" })).await;
    assert_eq!(written.err().as_ref().map(ProviderError::rejected), Some(rejected));
    assert_eq!(served.join().map_err(|_| "the server stopped")??, 1, "a change is sent once");
    Ok(())
}

#[tokio::test]
async fn a_change_no_server_received_is_rejected() -> Result<(), Box<dyn Error>> {
    let closed = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let written = client(closed)?.delete(["droplets", "1"]).await;
    assert_eq!(written.err().as_ref().map(ProviderError::rejected), Some(true));
    Ok(())
}

#[tokio::test]
async fn a_read_is_repeated_until_the_provider_answers() -> Result<(), Box<dyn Error>> {
    let (client, served) = serve(vec![answer("503 Service Unavailable", ""), answer("429 Too Many Requests", ""), answer("200 OK", r#"{"id":7}"#)])?;
    assert_eq!(client.get::<Value>(["droplets", "7"], &[]).await?, json!({ "id": 7 }));
    assert_eq!(served.join().map_err(|_| "the server stopped")??, 3);
    Ok(())
}

#[tokio::test]
async fn a_query_sent_with_a_body_is_repeated_as_a_read() -> Result<(), Box<dyn Error>> {
    let (client, served) = serve(vec![answer("503 Service Unavailable", ""), answer("200 OK", r#"{"rows":[]}"#)])?;
    let answered = client.query(client.request(Method::POST, ["query"])?.json(&json!({ "type": "ActualCost" }))).await?.decode::<Value>()?;
    assert_eq!((answered, served.join().map_err(|_| "the server stopped")??), (json!({ "rows": [] }), 2));
    Ok(())
}

#[rstest]
#[case::throttled("RequestLimitExceeded", true)]
#[case::failed_inside("InternalError", false)]
fn a_throttled_aws_write_took_no_effect(#[case] code: &str, #[case] rejected: bool) -> Result<(), Box<dyn Error>> {
    let answer = Response::new(StatusCode::try_from(503)?, SdkBody::empty());
    let failure = write_error(Provider::Aws, "start the snapshot")(SdkError::service_error(ErrorMetadata::builder().code(code).build(), answer));
    assert_eq!(failure.rejected(), rejected, "{failure}");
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

#[tokio::test]
async fn a_listing_that_returns_to_a_page_it_gave_is_refused() -> Result<(), Box<dyn Error>> {
    let pages = [r#"{"items":[1],"next":"?page=2"}"#, r#"{"items":[2],"next":"?page=1"}"#];
    let (client, served) = serve(pages.map(|page| answer("200 OK", page)).to_vec())?;
    let first = client.request(Method::GET, ["droplets"])?.query(&[("page", "1")]).build()?;
    let listed = client.follow(first.url().clone(), |page: &mut Value| page.get("next")?.as_str().map(str::to_owned));
    let listed: Result<Vec<Value>, _> = listed.try_collect().await;
    assert!(listed.is_err(), "{listed:?}");
    assert_eq!(served.join().map_err(|_| "the server stopped")??, 2);
    Ok(())
}
