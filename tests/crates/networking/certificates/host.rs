use core::{assert_matches, error::Error, str::FromStr, time::Duration};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};

use jiff::Timestamp;
use nonempty_collections::{NEBTreeSet, NEVec, nev};
use reqwest::{Client, header::USER_AGENT};
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};
use zirbana_certificates::acme::{Account, AccountKey, Basis, CertificateId, Order, Problem, Progress, RequestError};
use zirbana_certificates::{Certificate, Domain, ExternalAccountKey, PrivateKey, SubjectName};
use zirbana_docker_tests::{Service, docker, image, unique_name};
use zirbana_faults::cancel_after;

// --- [VALUES] --------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(20);

// --- [TYPES] ---------------------------------------------------------------------------

struct Authority {
    client: Client,
    directory: String,
    management: String,
    zone: String,
}

impl Authority {
    fn start(configuration: &str) -> Result<Self, Box<dyn Error>> {
        let zone = start(&["--publish", "127.0.0.1::8055"], &[image("pebble_challtestsrv")?.as_str(), "-defaultIPv4", "", "-defaultIPv6", ""])?;
        let resolver = format!("{}:8053", docker(&["inspect", "--format", "{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}", &zone], "")?);
        let service = Service::pebble(&resolver, &format!("/test/config/{configuration}.json"), &["--publish=127.0.0.1::15000"])?;
        let address = |name: &str, port: u16| docker(&["port", name, &format!("{port}/tcp")], "");
        Ok(Self {
            client: Client::builder().tls_danger_accept_invalid_certs(true).timeout(Duration::from_secs(10)).build()?,
            directory: format!("https://{}/dir", service.address),
            management: format!("https://{}", address(&service.container, 15_000)?),
            zone: format!("http://{}", address(&zone, 8055)?),
        })
    }

    async fn register(&self, key: &AccountKey, binding: Option<&ExternalAccountKey>) -> Result<Account, RequestError> {
        let deadline = Instant::now() + WITHIN;
        loop {
            match Account::register(self.client.clone(), &self.directory, key, &["mailto:ops@example.test"], binding).await {
                Err(RequestError::Unanswered(_)) if Instant::now() < deadline => sleep(Duration::from_millis(100)).await,
                answer => return answer,
            }
        }
    }

    async fn post(&self, url: String, contents: &Value) -> Result<(), Box<dyn Error>> {
        let answer = self.client.post(url).header(USER_AGENT, env!("CARGO_PKG_NAME")).body(contents.to_string()).send().await?;
        match answer.error_for_status_ref().map(drop) {
            Ok(()) => Ok(()),
            Err(refused) => Err(format!("{refused} to {contents}: {}", answer.text().await?).into()),
        }
    }

    async fn publish(&self, name: &str, values: &BTreeSet<String>) -> Result<(), Box<dyn Error>> {
        for value in values {
            self.post(format!("{}/set-txt", self.zone), &json!({ "host": name, "value": value })).await?;
        }
        Ok(())
    }

    async fn issue(&self, account: &Account, orders: &mut NEVec<Order>) -> Result<Certificate, Box<dyn Error>> {
        match obtain(account, &PrivateKey::generate()?, orders, async |domain, values| self.publish(&domain.validation_name(), values).await).await? {
            Progress::Issued(certificate) => Ok(certificate),
            progress => Err(format!("no certificate, as {progress:?}").into()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn start(options: &[&str], command: &[&str]) -> io::Result<String> {
    let name = unique_name(env!("CARGO_PKG_NAME"))?;
    docker(&[&["run", "--detach", "--name", &name], options, command].concat(), "").map(|_| name)
}

async fn obtain(account: &Account, key: &PrivateKey, orders: &mut NEVec<Order>, publish: impl AsyncFn(&Domain, &BTreeSet<String>) -> Result<(), Box<dyn Error>>) -> Result<Progress, Box<dyn Error>> {
    loop {
        for (domain, values) in &orders.last().proofs {
            publish(domain, values).await?;
        }
        match account.advance(orders.last(), key, WITHIN).await? {
            Progress::Next(order) => orders.push(serde_path_to_error::deserialize(serde_json::to_value(order)?)?),
            Progress::Wait { .. } => (),
            progress => return Ok(progress),
        }
    }
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn names<Name: Ord + FromStr<Err: Error + 'static>>(names: &[&str]) -> Result<NEBTreeSet<Name>, Box<dyn Error>> {
    let names = names.iter().map(|name| name.parse()).collect::<Result<BTreeSet<_>, _>>()?;
    NEBTreeSet::try_from_set(names).ok_or_else(|| "no names".into())
}

fn refused(problem: &Problem) -> BTreeSet<String> { problem.subproblems.iter().filter_map(|part| Some(part.identifier.as_ref()?.authorized(false).to_string())).collect() }

fn request(domains: &[&str]) -> Result<Order, Box<dyn Error>> { Ok(Order { names: names(domains)?, .. }) }

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_order_killed_at_every_point_ends_in_one_certificate_for_a_domain_its_wildcard_and_a_customer_who_points_at_the_team() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config")?;
    let (customer, target) = ("shop.customer.test".parse::<Domain>()?, "customer-1.proofs.example.test");
    authority.post(format!("{}/set-cname", authority.zone), &json!({ "host": customer.validation_name(), "target": target })).await?;
    let publish = async |domain: &Domain, values: &BTreeSet<String>| {
        let own = domain.validation_name();
        authority.publish(if *domain == customer { target } else { &own }, values).await
    };

    let ordered = ["example.test", "*.example.test", "shop.customer.test"];
    let (account, key) = (authority.register(&AccountKey::generate()?, None).await?, PrivateKey::generate()?);
    let mut orders = nev![request(&ordered)?];
    let mut last = None;
    for polls in 0..500 {
        last = cancel_after(polls, obtain(&account, &key, &mut orders, &publish)).await;
        if matches!(last, Some(Ok(_))) {
            break;
        }
    }
    let Some(Ok(Progress::Issued(certificate))) = last else { return Err(format!("{last:?} after {orders:?}").into()) };
    let again = obtain(&account, &key, &mut orders, async |_, _| Ok(())).await?;
    let Progress::Issued(again) = again else { return Err(format!("the finished order gives {again:?}").into()) };
    let placed = orders.iter().filter_map(|order| order.url.as_ref()).collect::<BTreeSet<_>>();
    assert_eq!((placed.len(), &certificate, certificate.key.expose_secret()), (1, &again, key.expose_secret()));
    let proofs = orders.last().proofs.iter().map(|(domain, values)| (domain.to_string(), values.len())).collect::<Vec<_>>();
    assert_eq!((proofs, certificate.names), (vec![("example.test".to_owned(), 2), (customer.to_string(), 1)], BTreeSet::from(names::<SubjectName>(&ordered)?)));
    Ok(())
}

#[tokio::test]
async fn an_order_goes_on_under_the_next_key_of_its_account_and_none_is_placed_once_that_is_deactivated() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config-external-account-bindings")?;
    let (key, next, request) = (AccountKey::generate()?, AccountKey::generate()?, request(&["example.test"])?);
    let unbound = authority.register(&key, None).await.map(drop);
    assert_eq!(unbound.map_err(|error| error.kind()), Err(ErrorKind::PermissionDenied));
    let binding = ExternalAccountKey { id: "kid-1".to_owned(), key: "zWNDZM6eQGHWpSRTPal5eIUYFTu7EajVIoguysqZ9wG44nMEtx3MUAsUDkMTQ12W".into() };
    let former = authority.register(&key, Some(&binding)).await?;
    let mut orders = nev![request.clone()];
    let stopped = obtain(&former, &PrivateKey::generate()?, &mut orders, async |_, _| Err("the run ends before it publishes".into())).await;
    assert_matches!((stopped, orders.last().proofs.len()), (Err(_), 1));

    let [replaced, repeated] = [former.replace_key(&next).await?, former.replace_key(&next).await?];
    assert_eq!((replaced.credentials(), &replaced.credentials().id), (repeated.credentials(), &former.credentials().id), "a lost reply asks for a second call");
    let opened = Account::open(authority.client.clone(), serde_path_to_error::deserialize(serde_json::to_value(replaced.credentials())?)?).await?;
    let place = async |account: &Account| account.advance(&request, &PrivateKey::generate()?, WITHIN).await;
    assert_matches!(place(&former).await, Err(_), "the former key still orders");
    assert!(authority.issue(&opened, &mut orders).await?.answers_for(&"example.test".parse()?));
    for account in [replaced, repeated] {
        account.deactivate().await?;
    }
    assert_matches!(place(&opened).await, Err(error) if error.kind() == ErrorKind::PermissionDenied);
    Ok(())
}

#[tokio::test]
async fn an_order_that_cannot_succeed_ends_with_the_names_its_authority_refuses() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config")?;
    let (account, key, late) = (authority.register(&AccountKey::generate()?, None).await?, PrivateKey::generate()?, "late.example.test".parse::<Domain>()?);
    let publish = async |domain: &Domain, values: &BTreeSet<String>| if *domain == late { Ok(()) } else { authority.publish(&domain.validation_name(), values).await };
    let mut orders = nev![request(&["example.test", "late.example.test"])?];
    for turn in ["the proof of one name never came", "an ended order says so again"] {
        let ended = obtain(&account, &key, &mut orders, &publish).await?;
        assert_matches!(&ended, Progress::Ended(error @ RequestError::Refused { problem, .. }) if refused(problem) == BTreeSet::from([late.to_string()]) && error.kind() == ErrorKind::InvalidInput, "{turn}");
    }

    let advance = async |order: &Order| account.advance(order, &key, WITHIN).await;
    let Progress::Next(placed) = advance(&request(&["example.test"])?).await? else { return Err("a request is no order yet".into()) };
    let (address, _) = placed.url.as_deref().and_then(|url| url.rsplit_once('/')).ok_or("the order has another address")?;
    let forgotten = advance(&Order { url: Some(format!("{address}/0")), ..placed.clone() }).await?;
    assert_matches!(&forgotten, Progress::Ended(error) if error.kind() == ErrorKind::NotFound);
    let forbidden = advance(&request(&["example.test", "blocked-domain.example"])?).await;
    assert_matches!(&forbidden, Err(error @ RequestError::Refused { problem, .. }) if refused(problem) == BTreeSet::from(["blocked-domain.example".to_owned()]) && error.kind() == ErrorKind::InvalidInput);
    Ok(())
}

#[tokio::test]
async fn a_renewal_replaces_its_predecessor_once_and_is_due_when_the_authority_says_so() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config")?;
    let account = authority.register(&AccountKey::generate()?, None).await?;
    let request = Order { profile: Some("shortlived".to_owned()), ..request(&["example.test"])? };
    let former = authority.issue(&account, &mut nev![request.clone()]).await?;
    let renewal = account.renewal(&former, None).await;
    assert_eq!(renewal.basis, Basis::Window { explanation: None });
    assert!(Timestamp::now() < renewal.at && former.validity.contains(&renewal.at), "{renewal:?} within {:?}", former.validity);

    let window = json!({ "suggestedWindow": { "start": "2026-01-01T00:00:00Z", "end": "2026-01-02T00:00:00Z" } }).to_string();
    authority.post(format!("{}/set-renewal-info/", authority.management), &json!({ "Certificate": former.chain, "ARIResponse": window })).await?;
    assert!(account.renewal(&former, Some(&renewal)).await.at < Timestamp::now(), "a window that passed makes the renewal due");

    let renewing = Order { replaces: Some(CertificateId::try_from(&former)?), ..request };
    let [mut first, mut second] = [nev![renewing.clone()], nev![renewing]];
    let [next, repeated] = [authority.issue(&account, &mut first).await?, authority.issue(&account, &mut second).await?];
    assert_eq!([first, second].map(|orders| orders.last().replaces.is_some()), [true, false], "a certificate is replaced once");
    assert_eq!([former, next, repeated].iter().map(Certificate::fingerprint).collect::<BTreeSet<_>>().len(), 3);
    Ok(())
}
