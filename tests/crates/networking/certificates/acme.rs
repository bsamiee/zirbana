use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::{
    assert_matches,
    error::Error,
    future::{pending, ready},
    time::Duration,
};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use axum::http::{HeaderMap, StatusCode};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use data_encoding::BASE64URL_NOPAD;
use hex_literal::hex;
use jiff::Timestamp;
use nonempty_collections::nebts;
use rcgen::{CertificateParams, Issuer, KeyIdMethod, KeyPair, SerialNumber, date_time_ymd};
use reqwest::Client;
use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::task::JoinSet;
use zirbana_certificates::acme::{Account, AccountCredentials, AccountKey, Basis, CertificateId, ExternalAccountKey, Order, OrderRequest, ProblemKind, Progress, RequestError};
use zirbana_certificates::{Certificate, PrivateKey};
use zirbana_faults::wire::served;

// --- [FIXTURES] ------------------------------------------------------------------------

const DAY: Duration = Duration::from_hours(24);
const RFC_9773_ID: &str = "aYhba4dGQEHhs3uEe6CuLN4ByNQ.AIdlQyE";

// --- [REQUESTS]

#[derive(Deserialize)]
struct Signed {
    payload: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Registration {
    #[serde(default)]
    only_return_existing: bool,
    external_account_binding: Option<Value>,
}

impl TryFrom<Signed> for Registration {
    type Error = Box<dyn Error>;

    fn try_from(Signed { payload }: Signed) -> Result<Self, Self::Error> {
        Ok(serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_slice(&BASE64URL_NOPAD.decode(payload.as_bytes())?))?)
    }
}

// --- [CERTIFICATES]

fn issue(issued: Timestamp, lifetime: Duration) -> Result<Certificate, Box<dyn Error>> {
    let mut authority = CertificateParams::default();
    authority.key_identifier_method = KeyIdMethod::PreSpecified(hex!("69 88 5B 6B 87 46 40 41 E1 B3 7B 84 7B A0 AE 2C DE 01 C8 D4").to_vec());
    let (signer, key) = (KeyPair::generate()?, KeyPair::generate()?);
    let mut leaf = CertificateParams::new(["example.com".to_owned()])?;
    leaf.serial_number = Some(SerialNumber::from_slice(&hex!("87 65 43 21")));
    leaf.use_authority_key_identifier_extension = true;
    [leaf.not_before, leaf.not_after] = [issued, issued + lifetime].map(|at| date_time_ymd(1970, 1, 1) + at.duration_since(Timestamp::UNIX_EPOCH).unsigned_abs());
    Ok([leaf.signed_by(&key, &Issuer::from_params(&authority, &signer))?.pem(), key.serialize_pem()].concat().parse()?)
}

// --- [AUTHORITIES]

fn url(headers: &HeaderMap, path: &str) -> String { format!("http://{}/{path}", headers.get("host").and_then(|host| host.to_str().ok()).unwrap_or_default()) }

async fn authority(renewal_info: Option<&'static str>, routes: Router) -> io::Result<(String, JoinSet<io::Result<()>>)> {
    let directory = move |headers: HeaderMap| {
        let url = |path: &str| url(&headers, path);
        ready(json!({ "newNonce": url("nonce"), "newAccount": url("account"), "newOrder": url("order"), "renewalInfo": renewal_info.map(url) }).to_string())
    };
    served(routes.route("/directory", get(directory)).route("/nonce", get([("replay-nonce", "bm9uY2U")]))).await
}

async fn opened(renewal_info: Option<&'static str>, routes: Router) -> Result<(Account, JoinSet<io::Result<()>>), Box<dyn Error>> {
    let (endpoint, server) = authority(renewal_info, routes).await?;
    let credentials = AccountCredentials { directory: format!("{endpoint}/directory"), id: format!("{endpoint}/account/1"), key: AccountKey::generate()? };
    Ok((Account::open(Client::new(), credentials).await?, server))
}

async fn renewing(answer: Option<(StatusCode, &'static str, String)>) -> Result<(Account, JoinSet<io::Result<()>>), Box<dyn Error>> {
    let routes =
        answer.clone().map_or_else(Router::new, |(status, retry_after, contents)| Router::new().route(&format!("/renewal/{RFC_9773_ID}"), any((status, [("retry-after", retry_after)], contents))));
    opened(answer.map(|_| "renewal"), routes).await
}

fn refusal(problem: &str) -> String { json!({ "type": format!("urn:ietf:params:acme:error:{problem}"), "detail": "no" }).to_string() }

fn window(start: &str, end: &str) -> String { json!({ "suggestedWindow": { "start": start, "end": end }, "explanationURL": "https://authority.test/why" }).to_string() }

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::rate_limit(429, "rateLimited", ErrorKind::ResourceBusy, Some(ProblemKind::RateLimited), "120", |now: Timestamp| Some(now + Duration::from_mins(2)))]
#[case::limit_until_a_date(503, "", ErrorKind::ResourceBusy, None, "Fri, 31 Dec 2100 23:59:59 GMT", |_: Timestamp| Some(Timestamp::UNIX_EPOCH + Duration::from_secs(4_133_980_799)))]
#[case::failure_of_the_authority(500, "serverInternal", ErrorKind::Other, Some(ProblemKind::ServerInternal))]
#[case::page_of_a_proxy(502, "", ErrorKind::Other, None)]
#[case::missing_right(403, "unauthorized", ErrorKind::PermissionDenied, Some(ProblemKind::Unauthorized))]
#[case::unknown_resource(404, "", ErrorKind::NotFound, None)]
#[case::key_of_another_account(409, "", ErrorKind::AlreadyExists, None)]
#[case::rejected_name(400, "rejectedIdentifier", ErrorKind::InvalidInput, Some(ProblemKind::RejectedIdentifier))]
#[tokio::test]
async fn a_refusal_says_what_it_asks_of_the_caller_and_until_when(
    #[case] status: u16,
    #[case] problem: &'static str,
    #[case] want: ErrorKind,
    #[case] kind: Option<ProblemKind>,
    #[case(default(""))] retry_after: &'static str,
    #[case(default(|_: Timestamp| None))] until: fn(Timestamp) -> Option<Timestamp>,
) -> Result<(), Box<dyn Error>> {
    let contents = if problem.is_empty() { "<html></html>".to_owned() } else { refusal(problem) };
    let (endpoint, _server) = served(Router::new().fallback((StatusCode::from_u16(status)?, [("retry-after", retry_after)], contents))).await?;

    let earliest = Timestamp::now();
    let refused = Account::register(Client::new(), &endpoint, &AccountKey::generate()?, &[], None).await;
    let Err(error @ RequestError::Refused { problem, .. }) = &refused else { return Err(format!("{status} gave {refused:?}").into()) };
    assert_eq!((error.kind(), problem.kind), (want, kind), "{status}");
    let expected = until(earliest).zip(until(Timestamp::now())).map(|(first, last)| first..=last);
    assert!(error.retry_at().map_or(expected.is_none(), |at| expected.is_some_and(|range| range.contains(&at))), "{:?} after {retry_after}", error.retry_at());
    Ok(())
}

#[tokio::test]
async fn a_request_without_an_answer_ends_at_the_limit_of_the_client() -> Result<(), Box<dyn Error>> {
    let (endpoint, _server) = served(Router::new().fallback(pending::<StatusCode>)).await?;
    let client = Client::builder().timeout(Duration::from_millis(100)).build()?;
    let unanswered = Account::register(client, &endpoint, &AccountKey::generate()?, &[], None).await.map(drop);
    assert_eq!(unanswered.map_err(|error| error.kind()), Err(ErrorKind::TimedOut));
    Ok(())
}

#[tokio::test]
async fn a_registration_whose_nonce_expired_goes_out_again() -> Result<(), Box<dyn Error>> {
    let attempts = Arc::new(AtomicUsize::new(0));
    let earlier = Arc::clone(&attempts);
    let register = move || {
        ready(match earlier.fetch_add(1, Ordering::Relaxed) {
            0 => (StatusCode::BAD_REQUEST, [("location", "")], refusal("badNonce")),
            _ => (StatusCode::CREATED, [("location", "https://authority.test/account/1")], String::new()),
        })
    };
    let (endpoint, _server) = authority(None, Router::new().route("/account", post(register))).await?;
    let account = Account::register(Client::new(), &format!("{endpoint}/directory"), &AccountKey::generate()?, &[], None).await?;
    assert_eq!((account.credentials().id.as_str(), attempts.load(Ordering::Relaxed)), ("https://authority.test/account/1", 2));
    Ok(())
}

#[rstest]
#[case::first_registration(false, &[(true, false), (false, true)])]
#[case::lost_reply_to_an_earlier_one(true, &[(true, false)])]
#[tokio::test]
async fn an_external_account_binds_a_key_only_while_the_authority_knows_no_account_of_it(#[case] is_known: bool, #[case] want: &[(bool, bool)]) -> Result<(), Box<dyn Error>> {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&requests);
    let register = async move |Json(signed): Json<Signed>| {
        let Ok(Registration { only_return_existing, external_account_binding }) = signed.try_into() else { return (StatusCode::BAD_REQUEST, [("location", "")], refusal("malformed")) };
        seen.lock().await.push((only_return_existing, external_account_binding.is_some()));
        if only_return_existing && !is_known {
            (StatusCode::BAD_REQUEST, [("location", "")], refusal("accountDoesNotExist"))
        } else {
            (StatusCode::OK, [("location", "https://authority.test/account/1")], String::new())
        }
    };
    let (endpoint, _server) = authority(None, Router::new().route("/account", post(register))).await?;
    let binding = ExternalAccountKey { id: "team".to_owned(), key: "a2V5".into() };
    let account = Account::register(Client::new(), &format!("{endpoint}/directory"), &AccountKey::generate()?, &[], Some(&binding)).await?;
    assert_eq!((account.credentials().id.as_str(), requests.lock().await.as_slice()), ("https://authority.test/account/1", want), "requests as (asks for an existing account, binds)");
    Ok(())
}

#[tokio::test]
async fn an_interrupted_order_publishes_the_proof_the_authority_already_looks_for_too() -> Result<(), Box<dyn Error>> {
    let is_validating = Arc::new(AtomicBool::new(false));
    let order = async |headers: HeaderMap| {
        let state = json!({ "status": "pending", "authorizations": [url(&headers, "authorization/domain"), url(&headers, "authorization/wildcard")], "finalize": url(&headers, "finalize") });
        (StatusCode::CREATED, [("location", url(&headers, "order/1"))], state.to_string())
    };
    let authorization = |status: fn(bool) -> &'static str, token: &'static str| {
        let is_validating = Arc::clone(&is_validating);
        post(move || {
            let challenge = json!({ "type": "dns-01", "url": "https://authority.test/challenge", "token": token, "status": status(is_validating.load(Ordering::Relaxed)) });
            ready(json!({ "identifier": { "type": "dns", "value": "example.com" }, "status": "pending", "challenges": [challenge] }).to_string())
        })
    };
    let domain = authorization(|is_validating| if is_validating { "processing" } else { "pending" }, "domain");
    let routes =
        Router::new().route("/order", post(order)).route("/order/1", post(order)).route("/authorization/domain", domain).route("/authorization/wildcard", authorization(|_| "pending", "wildcard"));
    let (account, _server) = opened(None, routes).await?;
    let (key, mut published) = (PrivateKey::generate()?, None);
    let unpublished = async |_: &_| Err::<(), Box<dyn Error>>("the order has no recorded proofs to publish yet".into());

    let request = OrderRequest { names: nebts!["example.com".parse()?, "*.example.com".parse()?], .. };
    let Progress::Next(placed) = account.advance(&request.into(), &key, DAY, unpublished).await? else { return Err("the order was not placed".into()) };
    let Progress::Next(recorded) = account.advance(&placed, &key, DAY, unpublished).await? else { return Err("the proofs were not recorded".into()) };
    is_validating.store(true, Ordering::Relaxed);
    let interrupted = account.advance(&recorded, &key, DAY, async |proofs| {
        published = Some(proofs.clone());
        Err::<(), Box<dyn Error>>("interrupted".into())
    });
    let interrupted = interrupted.await.map(drop).map_err(|error| error.to_string());
    let values = recorded.proofs().values().map(BTreeSet::len).collect::<Vec<_>>();
    assert_eq!((interrupted, values, published.as_ref()), (Err("interrupted".to_owned()), vec![2], Some(recorded.proofs())));
    Ok(())
}

#[rstest]
#[case::certificate_replaced_before(409, "alreadyReplaced", Ok(()))]
#[case::certificate_of_another_account(403, "unauthorized", Ok(()))]
#[case::certificate_of_another_authority(404, "malformed", Ok(()))]
#[case::rejected_name(400, "rejectedIdentifier", Err(ErrorKind::InvalidInput))]
#[case::unknown_profile(400, "invalidProfile", Err(ErrorKind::InvalidInput))]
#[case::rate_limit(429, "rateLimited", Err(ErrorKind::ResourceBusy))]
#[case::failure_of_the_authority(500, "serverInternal", Err(ErrorKind::Other))]
#[tokio::test]
async fn an_order_goes_on_without_its_replacement_exactly_when_the_authority_refuses_that(
    #[case] status: u16,
    #[case] problem: &str,
    #[case] want: Result<(), ErrorKind>,
) -> Result<(), Box<dyn Error>> {
    let requests = Arc::new(AtomicUsize::new(0));
    let (earlier, answer) = (Arc::clone(&requests), (StatusCode::from_u16(status)?, refusal(problem)));
    let order = move || {
        earlier.fetch_add(1, Ordering::Relaxed);
        ready(answer.clone())
    };
    let (account, _server) = opened(Some("renewal"), Router::new().route("/order", post(order))).await?;
    let former = CertificateId::try_from(&issue(Timestamp::now() - DAY, 90 * DAY)?)?;
    let request = OrderRequest { names: nebts!["example.com".parse()?], replaces: Some(former), .. };

    let progress = account.advance(&request.clone().into(), &PrivateKey::generate()?, DAY, async |_| Ok::<_, RequestError>(())).await;
    let next = progress.map(|progress| if let Progress::Next(order) = progress { Some(order) } else { None });
    let without = Order::from(OrderRequest { replaces: None, ..request });
    assert_eq!((next.map_err(|error| error.kind()), requests.load(Ordering::Relaxed)), (want.map(|()| Some(without)), 1), "{problem}");
    Ok(())
}

#[rstest]
#[case::window_to_come(["2101-01-02T04:00:00Z", "2101-01-03T04:00:00Z"], "21600", Duration::from_hours(6))]
#[case::window_that_passed(["2025-01-02T04:00:00Z", "2025-01-03T04:00:00Z"], "1", Duration::from_mins(1))]
#[case::authority_asked_rarely(["2101-01-02T04:00:00Z", "2101-01-03T04:00:00Z"], "604800", DAY)]
#[tokio::test]
async fn a_certificate_renews_at_one_moment_of_the_window_its_authority_suggests(
    #[case] bounds: [&str; 2],
    #[case] retry_after: &'static str,
    #[case] interval: Duration,
) -> Result<(), Box<dyn Error>> {
    let certificate = issue(Timestamp::now() - DAY, 90 * DAY)?;
    let (account, _server) = renewing(Some((StatusCode::OK, retry_after, window(bounds[0], bounds[1])))).await?;
    let earliest = Timestamp::now();
    let [renewal, again] = [account.renewal(&certificate).await, account.renewal(&certificate).await];
    let [start, end] = bounds.map(str::parse::<Timestamp>);
    assert_eq!((&renewal.basis, renewal.at), (&Basis::Window { explanation: Some("https://authority.test/why".to_owned()) }, again.at));
    assert!((start?..=end?).contains(&renewal.at), "{renewal:?}");
    assert!((earliest + interval..=Timestamp::now() + interval).contains(&renewal.ask_again), "{renewal:?}");
    Ok(())
}

#[rstest]
#[case::no_renewal_information(None)]
#[case::window_without_length(Some((StatusCode::OK, "21600", window("2101-01-02T04:00:00Z", "2101-01-02T04:00:00Z"))))]
#[case::unreadable_window(Some((StatusCode::OK, "21600", "{}".to_owned())))]
#[case::failure_of_the_authority(Some((StatusCode::INTERNAL_SERVER_ERROR, "", String::new())))]
#[tokio::test]
async fn a_certificate_whose_authority_suggests_nothing_renews_with_a_third_of_its_lifetime_left(#[case] renewal: Option<(StatusCode, &'static str, String)>) -> Result<(), Box<dyn Error>> {
    let issued = Timestamp::from_second(Timestamp::now().as_second())? - DAY;
    let (account, _server) = renewing(renewal).await?;
    let renewal = account.renewal(&issue(issued, 90 * DAY)?).await;
    assert_matches!(renewal.basis, Basis::Lifetime { .. });
    assert_eq!(renewal.at, issued + 60 * DAY);
    assert!(renewal.ask_again > Timestamp::now(), "{renewal:?}");
    Ok(())
}
