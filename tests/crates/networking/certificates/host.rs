use core::{assert_matches, error::Error, str::FromStr, time::Duration};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, ErrorKind};

use jiff::Timestamp;
use nonempty_collections::{NEBTreeSet, NEVec, nev};
use reqwest::{Client, header::USER_AGENT};
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio::time::{Instant, sleep};
use zirbana_certificates::acme::{Account, AccountKey, Basis, CertificateId, ExternalAccountKey, Order, OrderRequest, Progress, RequestError};
use zirbana_certificates::{Certificate, Domain, PrivateKey, SubjectName};
use zirbana_docker_tests::{Service, docker, image, unique_name};
use zirbana_faults::cancel_after;

// --- [FIXTURES] ------------------------------------------------------------------------

const WITHIN: Duration = Duration::from_secs(20);

// --- [AUTHORITIES]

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

    async fn answer(&self, name: &str, values: &BTreeSet<String>) -> Result<(), Box<dyn Error>> {
        for value in values {
            self.post(format!("{}/set-txt", self.zone), &json!({ "host": name, "value": value })).await?;
        }
        Ok(())
    }

    async fn publish(&self, proofs: &BTreeMap<Domain, BTreeSet<String>>) -> Result<(), Box<dyn Error>> {
        for (domain, values) in proofs {
            self.answer(&domain.validation_name(), values).await?;
        }
        Ok(())
    }

    async fn issue(&self, account: &Account, orders: &mut NEVec<Order>) -> Result<Certificate, Box<dyn Error>> {
        match obtain(account, &PrivateKey::generate()?, orders, async |proofs| self.publish(proofs).await).await? {
            Progress::Issued(certificate) => Ok(certificate),
            progress => Err(format!("no certificate, as {progress:?}").into()),
        }
    }
}

fn start(options: &[&str], command: &[&str]) -> io::Result<String> {
    let name = unique_name(env!("CARGO_PKG_NAME"))?;
    docker(&[&["run", "--detach", "--name", &name], options, command].concat(), "").map(|_| name)
}

// --- [ORDERS]

fn names<Name: Ord + FromStr<Err: Error + 'static>>(names: &[&str]) -> Result<NEBTreeSet<Name>, Box<dyn Error>> {
    let names = names.iter().map(|name| name.parse()).collect::<Result<BTreeSet<_>, _>>()?;
    NEBTreeSet::try_from_set(names).ok_or_else(|| "no names".into())
}

fn request(domains: &[&str]) -> Result<OrderRequest, Box<dyn Error>> { Ok(OrderRequest { names: names(domains)?, profile: Some("default".to_owned()), .. }) }

async fn obtain(
    account: &Account,
    key: &PrivateKey,
    orders: &mut NEVec<Order>,
    publish: impl AsyncFn(&BTreeMap<Domain, BTreeSet<String>>) -> Result<(), Box<dyn Error>>,
) -> Result<Progress, Box<dyn Error>> {
    loop {
        match account.advance(orders.last(), key, WITHIN, &publish).await? {
            Progress::Next(order) => orders.push(serde_path_to_error::deserialize(serde_json::to_value(order)?)?),
            Progress::Wait { .. } => (),
            progress => return Ok(progress),
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn an_order_killed_at_every_point_ends_in_the_one_certificate_of_its_first_key() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config")?;
    let (account, key) = (authority.register(&AccountKey::generate()?, None).await?, PrivateKey::generate()?);
    let mut orders = nev![Order::Requested(request(&["example.test", "*.example.test"])?)];
    let mut last = None;
    for polls in 0..500 {
        last = cancel_after(polls, obtain(&account, &key, &mut orders, async |proofs| authority.publish(proofs).await)).await;
        if matches!(last, Some(Ok(_))) {
            break;
        }
    }
    let Some(Ok(Progress::Issued(certificate))) = last else { return Err(format!("{last:?} after {orders:?}").into()) };
    let again = obtain(&account, &key, &mut orders, async |_| Err("a finished order needs no proof".into())).await?;
    let Progress::Issued(again) = again else { return Err(format!("the finished order gives {again:?}").into()) };
    let placed = orders.iter().filter_map(|order| if let Order::Placed { url, .. } = order { Some(url) } else { None }).collect::<BTreeSet<_>>();
    assert_eq!((placed.len(), &certificate, certificate.key.expose_secret()), (1, &again, key.expose_secret()));
    Ok(())
}

#[tokio::test]
async fn an_order_goes_on_after_the_key_of_its_account_was_replaced() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config")?;
    let former = authority.register(&AccountKey::generate()?, None).await?;
    let mut orders = nev![Order::Requested(request(&["example.test"])?)];
    let stopped = obtain(&former, &PrivateKey::generate()?, &mut orders, async |_| Err("the run ends before it publishes".into())).await;
    assert_matches!((stopped, orders.last().proofs().len()), (Err(_), 1));

    let next = AccountKey::generate()?;
    let replaced = former.replace_key(&next).await?;
    let repeated = former.replace_key(&next).await?;
    assert_eq!((replaced.credentials(), &replaced.credentials().id), (repeated.credentials(), &former.credentials().id), "a lost reply asks for a second call");
    let refused = former.advance(&request(&["example.test"])?.into(), &PrivateKey::generate()?, WITHIN, async |proofs| authority.publish(proofs).await).await;
    assert!(refused.is_err(), "the former key still orders: {refused:?}");
    assert!(authority.issue(&replaced, &mut orders).await?.answers_for(&"example.test".parse()?));
    Ok(())
}

#[tokio::test]
async fn one_certificate_answers_for_a_domain_its_wildcard_and_a_customer_who_points_at_the_team() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config")?;
    let account = authority.register(&AccountKey::generate()?, None).await?;
    let (customer, target) = ("shop.customer.test".parse::<Domain>()?, "customer-1.proofs.example.test");
    authority.post(format!("{}/set-cname", authority.zone), &json!({ "host": customer.validation_name(), "target": target })).await?;

    let ordered = ["example.test", "*.example.test", "shop.customer.test"];
    let (key, mut orders) = (PrivateKey::generate()?, nev![Order::Requested(request(&ordered)?)]);
    let progress = obtain(&account, &key, &mut orders, async |proofs| {
        for (domain, values) in proofs {
            let name = if *domain == customer { target.to_owned() } else { domain.validation_name() };
            authority.answer(&name, values).await?;
        }
        Ok(())
    });
    let progress = progress.await?;
    let Progress::Issued(certificate) = progress else { return Err(format!("{progress:?}").into()) };
    let values = orders.last().proofs().iter().map(|(domain, values)| (domain.to_string(), values.len())).collect::<Vec<_>>();
    assert_eq!(values, [("example.test".to_owned(), 2), ("shop.customer.test".to_owned(), 1)]);
    assert_eq!(certificate.names, BTreeSet::from(names::<SubjectName>(&ordered)?));
    Ok(())
}

#[tokio::test]
async fn an_unproven_name_ends_its_order_and_the_next_order_succeeds() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config")?;
    let (account, key, late) = (authority.register(&AccountKey::generate()?, None).await?, PrivateKey::generate()?, "late.example.test".parse::<Domain>()?);
    let request = request(&["example.test", "late.example.test"])?;
    let mut orders = nev![Order::Requested(request.clone())];
    let ended = obtain(&account, &key, &mut orders, async |proofs| {
        let visible = proofs.iter().filter(|(domain, _)| **domain != late).map(|(domain, values)| (domain.clone(), values.clone()));
        authority.publish(&visible.collect()).await
    });
    let ended = ended.await?;
    let Progress::Ended(error @ RequestError::Unproven { names }) = &ended else { return Err(format!("{ended:?}").into()) };
    assert_eq!((names.keys().collect::<Vec<_>>(), error.kind()), (vec![&late], ErrorKind::InvalidInput));
    let reread = obtain(&account, &key, &mut orders, async |proofs| authority.publish(proofs).await).await?;
    assert_matches!(reread, Progress::Ended(RequestError::Unproven { .. }), "an ended order says so again");
    assert!(authority.issue(&account, &mut nev![Order::Requested(request)]).await?.answers_for(&late.into()));
    Ok(())
}

#[tokio::test]
async fn an_order_the_authority_forgot_ends_and_a_forbidden_name_is_refused_by_itself() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config")?;
    let (account, key) = (authority.register(&AccountKey::generate()?, None).await?, PrivateKey::generate()?);
    let advance = async |order: &Order| account.advance(order, &key, WITHIN, async |proofs| authority.publish(proofs).await).await;
    let Progress::Next(placed) = advance(&request(&["example.test"])?.into()).await? else { return Err("a request is no order yet".into()) };
    let (placed, url) = (serde_json::to_string(&placed)?, "/my-order/");
    let forgotten = placed.split_once(url).map(|(before, after)| [before, url, "0", after].concat()).ok_or("the order has another address")?;
    let ended = advance(&serde_path_to_error::deserialize(&mut serde_json::Deserializer::from_str(&forgotten))?).await?;
    assert_matches!(&ended, Progress::Ended(error) if error.kind() == ErrorKind::NotFound);

    let refused = account.advance(&request(&["example.test", "blocked-domain.example"])?.into(), &key, WITHIN, async |_| Ok::<_, RequestError>(())).await;
    let Err(error @ RequestError::Refused { names, .. }) = &refused else { return Err(format!("{refused:?}").into()) };
    assert_eq!((names.keys().map(Domain::to_string).collect::<Vec<_>>(), error.kind()), (vec!["blocked-domain.example".to_owned()], ErrorKind::InvalidInput));
    Ok(())
}

#[tokio::test]
async fn a_renewal_replaces_its_predecessor_once_and_is_due_when_the_authority_says_so() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config")?;
    let account = authority.register(&AccountKey::generate()?, None).await?;
    let request = OrderRequest { profile: Some("shortlived".to_owned()), ..request(&["example.test"])? };
    let former = authority.issue(&account, &mut nev![Order::Requested(request.clone())]).await?;
    let renewal = account.renewal(&former).await;
    assert_eq!(renewal.basis, Basis::Window { explanation: None });
    assert!(Timestamp::now() < renewal.at && former.validity.contains(&renewal.at), "{renewal:?} within {:?}", former.validity);

    let window = json!({ "suggestedWindow": { "start": "2026-01-01T00:00:00Z", "end": "2026-01-02T00:00:00Z" } }).to_string();
    authority.post(format!("{}/set-renewal-info/", authority.management), &json!({ "Certificate": former.chain, "ARIResponse": window })).await?;
    assert!(account.renewal(&former).await.at < Timestamp::now(), "a window that passed makes the renewal due");

    let renewing = OrderRequest { replaces: Some(CertificateId::try_from(&former)?), ..request };
    let [mut first, mut second] = [nev![Order::Requested(renewing.clone())], nev![Order::Requested(renewing)]];
    let [next, repeated] = [authority.issue(&account, &mut first).await?, authority.issue(&account, &mut second).await?];
    assert_eq!([first, second].map(|orders| orders.last().request().replaces.is_some()), [true, false], "a certificate is replaced once");
    assert_eq!([former, next, repeated].iter().map(Certificate::fingerprint).collect::<BTreeSet<_>>().len(), 3);
    Ok(())
}

#[tokio::test]
async fn one_key_has_one_account_until_it_is_deactivated() -> Result<(), Box<dyn Error>> {
    let authority = Authority::start("pebble-config-external-account-bindings")?;
    let key = AccountKey::generate()?;
    let unbound = authority.register(&key, None).await.map(drop);
    assert_eq!(unbound.map_err(|error| error.kind()), Err(ErrorKind::PermissionDenied));
    let binding = ExternalAccountKey { id: "kid-1".to_owned(), key: "zWNDZM6eQGHWpSRTPal5eIUYFTu7EajVIoguysqZ9wG44nMEtx3MUAsUDkMTQ12W".into() };
    let account = authority.register(&key, Some(&binding)).await?;
    let repeated = authority.register(&key, None).await?;
    assert_eq!(repeated.credentials(), account.credentials(), "a lost reply asks for a second registration, which needs no binding");

    let stored = serde_path_to_error::deserialize(serde_json::to_value(account.credentials())?)?;
    let (opened, order) = (Account::open(authority.client.clone(), stored).await?, Order::from(OrderRequest { profile: None, ..request(&["example.test"])? }));
    let place = async |account: &Account| account.advance(&order, &PrivateKey::generate()?, WITHIN, async |_| Ok::<_, RequestError>(())).await;
    assert_matches!(place(&opened).await, Ok(Progress::Next(_)));
    account.deactivate().await?;
    assert_matches!(place(&opened).await, Err(error) if error.kind() == ErrorKind::PermissionDenied);
    Ok(())
}
