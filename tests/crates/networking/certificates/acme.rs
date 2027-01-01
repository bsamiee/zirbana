use core::sync::atomic::{AtomicUsize, Ordering};
use core::{
    error::Error,
    future::{pending, ready},
    time::Duration,
};
use std::io::{self, ErrorKind};
use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::{Engine, prelude::BASE64_URL_SAFE_NO_PAD};
use jiff::Timestamp;
use nonempty_collections::nebts;
use reqwest::Client;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::task::JoinSet;
use zirbana_certificates::acme::{Account, AccountCredentials, AccountKey, Basis, CertificateId, Order, Progress, Renewal};
use zirbana_certificates::{Authority, Certificate, Domain, ExternalAccountKey, PrivateKey, Scope};
use zirbana_faults::wire::served;

// --- [VALUES] --------------------------------------------------------------------------

const DAY: Duration = Duration::from_hours(24);

// --- [FIXTURES] ------------------------------------------------------------------------

fn issue(issued: Timestamp) -> Result<Certificate, Box<dyn Error>> {
    let (name, validity) = ("example.com".parse::<Domain>()?, issued..=issued + 90 * DAY);
    Ok(Authority::new("authority", nebts![Scope::from(name.clone())], &validity)?.issue(&nebts![name.into()], &validity)?)
}

async fn opened(routes: Router) -> Result<(Account, JoinSet<io::Result<()>>), Box<dyn Error>> {
    let directory = |headers: HeaderMap| {
        let url = |path: &str| format!("http://{}/{path}", headers.get("host").and_then(|host| host.to_str().ok()).unwrap_or_default());
        ready(json!({ "newNonce": url("nonce"), "newAccount": url("account"), "newOrder": url("order"), "renewalInfo": url("renewal") }).to_string())
    };
    let (endpoint, server) = served(routes.route("/directory", get(directory)).route("/nonce", get([("replay-nonce", "bm9uY2U")]))).await?;
    let credentials = AccountCredentials { directory: format!("{endpoint}/directory"), id: format!("{endpoint}/account/1"), key: AccountKey::generate()? };
    Ok((Account::open(Client::new(), credentials).await?, server))
}

fn refusal(problem: &str) -> String { json!({ "type": format!("urn:ietf:params:acme:error:{problem}"), "detail": "no" }).to_string() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::a_rate_limit(Some(429), "rateLimited", "120", ErrorKind::ResourceBusy, |now: Timestamp| Some(now + Duration::from_mins(2)))]
#[case::a_limit_until_a_date(Some(503), "", "Fri, 31 Dec 2100 23:59:59 GMT", ErrorKind::ResourceBusy, |_: Timestamp| Some(Timestamp::UNIX_EPOCH + Duration::from_secs(4_133_980_799)))]
#[case::a_failure_of_the_authority(Some(500), "serverInternal", "", ErrorKind::Other)]
#[case::a_page_of_a_proxy(Some(502), "", "", ErrorKind::Other)]
#[case::the_key_of_another_account(Some(409), "", "", ErrorKind::AlreadyExists)]
#[case::silence(None, "", "", ErrorKind::TimedOut)]
#[tokio::test]
async fn an_answer_says_what_it_asks_of_the_caller_and_until_when(
    #[case] status: Option<u16>,
    #[case] problem: &'static str,
    #[case] retry_after: &'static str,
    #[case] want: ErrorKind,
    #[case(default(|_: Timestamp| None))] until: fn(Timestamp) -> Option<Timestamp>,
) -> Result<(), Box<dyn Error>> {
    let contents = if problem.is_empty() { "<html></html>".to_owned() } else { refusal(problem) };
    let answer = status.map(StatusCode::from_u16).transpose()?.map(|status| (status, [("retry-after", retry_after)], contents));
    let answering = async || match answer {
        Some(answer) => answer,
        None => pending().await,
    };
    let (endpoint, _server) = served(Router::new().fallback(answering)).await?;
    let client = Client::builder().timeout(Duration::from_secs(1)).build()?;

    let earliest = Timestamp::now();
    let error = Account::register(client, &endpoint, &AccountKey::generate()?, &[], None).await.err().ok_or("there is no account")?;
    let expected = until(earliest).zip(until(Timestamp::now())).map(|(first, last)| first..=last);
    assert_eq!((error.kind(), error.retry_at().is_some()), (want, expected.is_some()), "{error:?}");
    assert!(error.retry_at().zip(expected).is_none_or(|(at, expected)| expected.contains(&at)), "{error:?} after {retry_after}");
    Ok(())
}

#[tokio::test]
async fn a_key_the_authority_knows_uses_no_external_account_up() -> Result<(), Box<dyn Error>> {
    let register = |Json(signed): Json<Value>| {
        let request = signed.get("payload").and_then(Value::as_str).and_then(|payload| BASE64_URL_SAFE_NO_PAD.decode(payload).ok()).unwrap_or_default();
        let is_bound = String::from_utf8_lossy(&request).contains("externalAccountBinding");
        ready(if is_bound { (StatusCode::UNAUTHORIZED, [("location", "")], refusal("unauthorized")) } else { (StatusCode::OK, [("location", "https://authority.test/account/1")], String::new()) })
    };
    let (known, _server) = opened(Router::new().route("/account", post(register))).await?;
    let (used, credentials) = (ExternalAccountKey { id: "team".to_owned(), key: "a2V5".into() }, known.credentials());
    let account = Account::register(Client::new(), &credentials.directory, &credentials.key, &[], Some(&used)).await?;
    assert_eq!(account.credentials().id, "https://authority.test/account/1", "the reply to an earlier registration was lost");
    Ok(())
}

#[rstest]
#[case::it_ended_before_and_the_reply_was_lost(403, "unauthorized", Ok(()))]
#[case::nobody_knows_it(400, "accountDoesNotExist", Ok(()))]
#[case::new_terms_come_first(403, "userActionRequired", Err(ErrorKind::PermissionDenied))]
#[tokio::test]
async fn an_account_has_ended_exactly_when_its_authority_admits_it_no_more(#[case] status: u16, #[case] problem: &str, #[case] want: Result<(), ErrorKind>) -> Result<(), Box<dyn Error>> {
    let (account, _server) = opened(Router::new().route("/account/1", post((StatusCode::from_u16(status)?, refusal(problem))))).await?;
    assert_eq!(account.deactivate().await.map_err(|error| error.kind()), want, "{problem}");
    Ok(())
}

#[rstest]
#[case::certificate_of_another_account(403, "unauthorized", Ok(()))]
#[case::certificate_of_another_authority(404, "malformed", Ok(()))]
#[case::rate_limit(429, "rateLimited", Err(ErrorKind::ResourceBusy))]
#[tokio::test]
async fn an_order_goes_on_without_its_replacement_exactly_when_the_authority_refuses_that(
    #[case] status: u16,
    #[case] problem: &str,
    #[case] want: Result<(), ErrorKind>,
) -> Result<(), Box<dyn Error>> {
    let requests = Arc::new(AtomicUsize::new(0));
    let (earlier, answer) = (Arc::clone(&requests), (StatusCode::from_u16(status)?, refusal(problem)));
    let refused = move || {
        earlier.fetch_add(1, Ordering::Relaxed);
        ready(answer.clone())
    };
    let (account, _server) = opened(Router::new().route("/order", post(refused))).await?;
    let former = CertificateId::try_from(&issue(Timestamp::now())?)?;
    let order = Order { names: nebts!["example.com".parse()?], replaces: Some(former), .. };

    let progress = account.advance(&order, &PrivateKey::generate()?, DAY).await;
    let next = progress.map(|progress| if let Progress::Next(next) = progress { Some(next) } else { None });
    let without = Order { replaces: None, ..order };
    assert_eq!((next.map_err(|error| error.kind()), requests.load(Ordering::Relaxed)), (want.map(|()| Some(without)), 1), "{problem}");
    Ok(())
}

#[rstest]
#[case::a_window_to_come(StatusCode::OK, ["2101-01-02T04:00:00Z", "2101-01-03T04:00:00Z"], "21600", true, Duration::from_hours(6))]
#[case::a_window_that_passed(StatusCode::OK, ["2025-01-02T04:00:00Z", "2025-01-03T04:00:00Z"], "1", true, Duration::from_mins(1))]
#[case::a_window_it_wants_to_be_asked_for_rarely(StatusCode::OK, ["2101-01-02T04:00:00Z", "2101-01-03T04:00:00Z"], "604800", true, DAY)]
#[case::a_window_without_length(StatusCode::OK, ["2101-01-02T04:00:00Z", "2101-01-02T04:00:00Z"], "1", false, Duration::from_hours(6))]
#[case::nothing(StatusCode::INTERNAL_SERVER_ERROR, ["2101-01-02T04:00:00Z", "2101-01-03T04:00:00Z"], "", false, Duration::from_hours(1))]
#[case::no_such_question(StatusCode::NOT_FOUND, ["2101-01-02T04:00:00Z", "2101-01-03T04:00:00Z"], "", false, Duration::from_hours(6))]
#[tokio::test]
async fn a_certificate_renews_at_one_moment_of_its_window_or_with_a_third_of_its_lifetime_left_when_its_authority_suggests(
    #[case] status: StatusCode,
    #[case] window: [&str; 2],
    #[case] retry_after: &'static str,
    #[case] is_followed: bool,
    #[case] interval: Duration,
) -> Result<(), Box<dyn Error>> {
    let issued = Timestamp::from_second(Timestamp::now().as_second())? - DAY;
    let [start, end] = window.try_map(str::parse::<Timestamp>)?;
    let suggested = json!({ "suggestedWindow": { "start": start, "end": end } }).to_string();
    let (account, _server) = opened(Router::new().route("/renewal/{id}", any((status, [("retry-after", retry_after)], suggested)))).await?;
    let (certificate, earliest) = (issue(issued)?, Timestamp::now());
    let renewal = account.renewal(&certificate, None).await;
    let (again, known) = (account.renewal(&certificate, Some(&renewal)).await, Renewal { at: issued + DAY, ..renewal.clone() });
    assert_eq!(account.renewal(&certificate, Some(&known)).await.at, if is_followed { renewal.at } else { known.at }, "without an answer, an earlier moment that was given before stays");
    let moments = if is_followed { start..=end } else { issued + 60 * DAY..=issued + 60 * DAY };
    assert_eq!((matches!(renewal.basis, Basis::Window { .. }), moments.contains(&renewal.at), renewal.at), (is_followed, true, again.at), "{renewal:?}");
    assert!((earliest + interval..=Timestamp::now() + interval).contains(&renewal.ask_again), "{renewal:?}");
    Ok(())
}
