use core::{assert_matches, error::Error, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use rcgen::{CertificateParams, DistinguishedName, KeyPair};
use secrecy::SecretString;
use zirbana_certificates::ExternalAccountKey;
use zirbana_docker_tests::{Service, docker, image};
use zirbana_faults::Fault;
use zirbana_reverse_proxy::traefik::startup::{EntryPoint, Resolver, Startup, Tls};
use zirbana_reverse_proxy::traefik::{Backend, Certificate, CertificateName, Domain, Host, Http, Proxy, Revision, Route, RouteError, Routes, SubjectName};

use super::fixtures::{DIRECTORY, WITHIN, connect, create_network, interrupted, start_backends, start_container, start_proxy};

// --- [VALUES] --------------------------------------------------------------------------

const HOST: &str = "shop.example.test";
const NEXT: &str = "blog.example.test";

const SECURE: EntryPoint<'static> = EntryPoint { name: "tls", port: 443, tls: Tls::Terminated, .. };
const WEB: EntryPoint<'static> = EntryPoint { name: "web", port: 80, tls: Tls::Redirect { port: SECURE.port }, .. };

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn served(proxy: &Proxy<impl Host>, hosts: &[&str]) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let loaded = proxy.loaded().await?;
    let hosts = hosts.iter().map(|host| Ok(((*host).to_owned(), loaded.certificate(&host.parse()?).map(|certificate| certificate.fingerprint.clone()))));
    Ok(hosts.collect::<Result<Vec<_>, Box<dyn Error>>>()?.into_iter().filter_map(|(host, fingerprint)| Some((host, fingerprint?))).collect())
}

async fn install<const COUNT: usize>(proxy: &Proxy<impl Host>, files: [(CertificateName<'_>, Option<&Certificate>); COUNT]) -> Result<(), RouteError> {
    let (loaded, desired) = (proxy.loaded().await?, files.iter().filter_map(|(name, certificate)| Some((*name, (*certificate)?))));
    proxy.install_certificates(&loaded.certificate_changes(desired, |name| files.contains(&(name, None)), |_| false), WITHIN).await
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn issue(name: &str) -> Result<Certificate, Box<dyn Error>> {
    let mut params = CertificateParams::new([name.to_owned()])?;
    params.distinguished_name = DistinguishedName::new();
    let key = KeyPair::generate()?;
    Ok([params.self_signed(&key)?.pem(), key.serialize_pem()].concat().parse()?)
}

fn fingerprints<const COUNT: usize>(certificates: [(&str, &Certificate); COUNT]) -> BTreeMap<String, String> {
    certificates.map(|(host, certificate)| (host.to_owned(), certificate.fingerprint())).into()
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn issued_certificates_serve_until_they_are_replaced_or_taken_away() -> Result<(), Box<dyn Error>> {
    let (engine, network) = (connect()?, create_network()?);
    let startup = Startup { directory: DIRECTORY, entry_points: &[WEB, SECURE], .. };
    let proxy = start_proxy(&engine, &network, &[], startup.arguments()).await?;
    let [shop, wild, spare] = ["shop", "wildcard", "spare"].map(CertificateName::Named);
    let (wildcard, first, second) = (issue("*.example.test")?, issue(HOST)?, issue(HOST)?);
    install(&proxy, [(shop, Some(&first)), (wild, Some(&wildcard))]).await?;
    assert_eq!(served(&proxy, &[HOST, NEXT]).await?, fingerprints([(HOST, &first), (NEXT, &wildcard)]), "each name has the certificate that fits it best");
    let modes = proxy.host.exec(&format!("stat -c %a {DIRECTORY}/*"))?;
    assert_eq!(modes.lines().collect::<BTreeSet<_>>(), BTreeSet::from(["600"]), "the files hold private keys");

    install(&proxy, [(shop, Some(&second))]).await?;
    assert_eq!(served(&proxy, &[HOST, NEXT]).await?, fingerprints([(HOST, &second), (NEXT, &wildcard)]), "a renewed certificate serves at once, although the former one still covered its name");
    let shadowed = install(&proxy, [(spare, Some(&first))]).await;
    assert_matches!(&shadowed, Err(RouteError::Unloaded { files, .. }) if files.len() == 1, "two files with a certificate for the same names");
    install(&proxy, [(shop, None), (spare, None)]).await?;
    assert_eq!(served(&proxy, &[HOST, NEXT]).await?, fingerprints([(HOST, &wildcard), (NEXT, &wildcard)]), "without a certificate of its own, a name falls back to the wildcard");
    assert_matches!(proxy.certify(&"example.test".parse()?, WITHIN).await, Err(RouteError::ResolverAbsent), "nobody can order here");
    Ok(())
}

#[tokio::test]
async fn clients_reach_one_address_plain_or_with_the_default_certificate() -> Result<(), Box<dyn Error>> {
    const FRONT: EntryPoint<'static> = EntryPoint { name: "front", port: 9000, tls: Tls::Optional, .. };
    let (engine, network) = (connect()?, create_network()?);
    let (_, [backend, ..]) = start_backends(&network)?;
    let startup = Startup { directory: DIRECTORY, entry_points: &[FRONT], .. };
    let proxy = start_proxy(&engine, &network, &[], startup.arguments()).await?;
    let [named, own, next] = [issue(HOST)?, issue(&proxy.host.address)?, issue(&proxy.host.address)?];
    let backends = [Backend { endpoint: backend.into(), .. }].into();
    let routes = Routes::new([Route { entry_point: FRONT.into(), http: Some(Http { .. }), revisions: BTreeMap::from([("v1".to_owned(), Revision { backends, .. })]) }])?;
    let files = Startup { routes: &[("front", &routes)], certificates: &[(CertificateName::Named("shop"), &named), (CertificateName::Default, &own)], ..startup }.files();
    proxy.host.restart_with(&files).await?;
    proxy.answering(WITHIN).await?;

    let answer = |scheme: &str, trusted: &Certificate| {
        let url = format!("{scheme}://{}:{}", proxy.host.address, FRONT.port);
        docker(&["run", "--rm", "--interactive", "--network", &network, "--entrypoint", "curl", &image("curl")?, "--silent", "--show-error", "--cacert", "/dev/stdin", &url], &trusted.chain)
    };
    assert_eq!(served(&proxy, &[HOST]).await?, fingerprints([(HOST, &named)]), "a name keeps its own certificate");
    assert_eq!([answer("http", &own)?, answer("https", &own)?], [backend.to_string(), backend.to_string()], "a client that dials an address sends no name");
    install(&proxy, [(CertificateName::Default, Some(&next))]).await?;
    assert_eq!(answer("https", &next)?, backend.to_string(), "renewed");
    Ok(())
}

#[tokio::test]
async fn a_proxy_orders_certificates_beside_installed_ones_and_a_name_moves_to_a_file_and_back() -> Result<(), Box<dyn Error>> {
    let (engine, network) = (connect()?, create_network()?);
    let (_, names) = start_container(&network, &[image("pebble_challtestsrv")?.as_str(), "-defaultIPv4", "", "-defaultIPv6", ""])?;
    let options = ["--network", &network, "--network-alias=pebble", "--volume=/test/certs"];
    let authority = Service::pebble(&format!("{names}:8053"), "/test/config/pebble-config-external-account-bindings.json", &options)?;
    let account = ExternalAccountKey { id: "kid-1".to_owned(), key: SecretString::from("zWNDZM6eQGHWpSRTPal5eIUYFTu7EajVIoguysqZ9wG44nMEtx3MUAsUDkMTQ12W") };
    let resolver = Resolver {
        email: "team@example.test",
        http: WEB,
        directory: "https://pebble:14000/dir",
        external_account: Some(&account),
        profile: Some("default"),
        lifetime: Some(Duration::from_hours(90 * 24)),
        ..
    };
    let validated = EntryPoint { name: "validated", port: 5002, .. };
    let startup = Startup { directory: DIRECTORY, entry_points: &[validated, SECURE], resolver: Some(&resolver), .. };
    let trusted = ["--volumes-from", &authority.container, "--env", "LEGO_CA_CERTIFICATES=/test/certs/pebble.minica.pem"];
    let proxy = start_proxy(&engine, &network, &trusted, startup.arguments()).await?;
    assert_eq!(proxy.loaded().await?.entry_points, BTreeSet::from(["tls", "traefik", "validated", "web"].map(str::to_owned)), "the entry point of the resolver starts with the others");

    let [host, next] = [HOST.parse::<Domain>()?, NEXT.parse::<Domain>()?];
    let files = || Ok::<_, Box<dyn Error>>(proxy.host.exec(&format!("ls {DIRECTORY}"))?.lines().map(str::to_owned).collect::<BTreeSet<_>>());
    let without_orders = files()?;
    assert_matches!(proxy.account().await?, None, "nobody has ordered yet");
    let wildcard = proxy.certify(&"*.example.test".parse()?, Duration::from_hours(1)).await;
    assert_matches!(wildcard, Err(RouteError::Uncertified { .. }), "refused at once, as nobody can prove a wildcard over HTTP");
    let killed = async |host: &Domain| {
        let written = Fault::CrashAfter.at(3);
        written.run(interrupted(&proxy, &written).certify(host, WITHIN)).await
    };
    assert_matches!(killed(&host).await, None, "killed once the order is written");
    assert_ne!(files()?, without_orders, "an order waits in a file of its own");
    proxy.cancel_order(&host).await?;
    assert_eq!(files()?, without_orders, "a cancelled order leaves no file");
    let refused = proxy.certify(&host, Duration::from_secs(15)).await;
    assert_matches!(&refused, Err(RouteError::Uncertified { host, reasons }) if host == HOST && !reasons.is_empty(), "a name that leads nowhere");

    let lead = |host: &str, address: &str| {
        let record = format!(r#"{{"host":"{host}","addresses":["{address}"]}}"#);
        proxy.host.exec(&format!("for change in clear-a add-a; do wget -qO - --post-data='{record}' http://{names}:8055/$change || exit; done"))
    };
    for host in [HOST, NEXT] {
        lead(host, &proxy.host.address)?;
    }
    let issued = proxy.certify(&host, WITHIN).await?;
    assert_eq!(proxy.certify(&host, Duration::ZERO).await?, issued, "a covered host orders nothing again");
    assert_matches!(killed(&next).await, None);
    let ordered = proxy.certify(&next, WITHIN).await?;
    assert_eq!(files()?, without_orders, "no order leaves a file, whether it ended or was killed");

    let [shop, wild] = ["shop", "wildcard"].map(CertificateName::Named);
    let [own, covering, wildcard] = [issue(HOST)?, issue("*.example.test")?, issue("*.internal.test")?];
    let held = [HOST, NEXT].map(str::parse::<SubjectName>).into_iter().collect::<Result<BTreeSet<SubjectName>, _>>()?;
    let loaded = proxy.loaded().await?;
    let changes = loaded.certificate_changes([(wild, &covering)], |_| false, |_| false);
    assert_eq!((&loaded.ordered_names(), &changes.overlapping, changes.files.len(), changes.stops), (&held, &held, 0, false), "a wildcard keeps Traefik from ordering what it covers");
    install(&proxy, [(wild, Some(&wildcard))]).await?;
    let beside = fingerprints([(HOST, &issued), (NEXT, &ordered), ("news.internal.test", &wildcard)]);
    assert_eq!(served(&proxy, &[HOST, NEXT, "news.internal.test"]).await?, beside, "ordered and installed certificates serve beside each other");

    let account = proxy.account().await?.ok_or("the resolver keeps no account")?;
    let elsewhere = start_proxy(&engine, &network, &trusted, startup.arguments()).await?;
    elsewhere.import_account(&account).await?;
    elsewhere.answering(WITHIN).await?;
    assert_eq!(elsewhere.certify(&host, WITHIN).await?, issued, "the names lead to the former proxy, so an order of its own could not succeed");
    for (file, certificate, forgotten, left) in [(shop, &own, HOST, BTreeSet::from([NEXT.parse::<SubjectName>()?])), (wild, &covering, NEXT, BTreeSet::new())] {
        let (loaded, name) = (elsewhere.loaded().await?, forgotten.parse::<SubjectName>()?);
        let changes = loaded.certificate_changes([(file, certificate)], |_| false, |ordered| *ordered == name);
        elsewhere.install_certificates(&changes, WITHIN).await?;
        assert_eq!((elsewhere.loaded().await?.ordered_names(), changes.stops), (left, true), "{forgotten} moves from the resolver to a file, and no other name does");
    }
    assert_eq!(served(&elsewhere, &[HOST, NEXT]).await?, fingerprints([(HOST, &own), (NEXT, &covering)]));

    lead(HOST, &elsewhere.host.address)?;
    let returned = elsewhere.certify(&host, WITHIN).await?;
    install(&elsewhere, [(shop, None), (wild, None)]).await?;
    assert_eq!(served(&elsewhere, &[HOST]).await?, fingerprints([(HOST, &returned)]), "a name is ordered while a file still serves it, and goes back without a stop");
    Ok(())
}
