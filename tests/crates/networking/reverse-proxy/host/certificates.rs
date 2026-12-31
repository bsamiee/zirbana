use core::{assert_matches, error::Error, time::Duration};
use std::collections::{BTreeMap, BTreeSet};

use jiff::civil::Date;
use jiff::{Timestamp, ToSpan, tz::TimeZone};
use rcgen::{CertificateParams, DistinguishedName, KeyPair, date_time_ymd};
use secrecy::{ExposeSecret, SecretString};
use tokio::time::{sleep, timeout};
use zirbana_certificates::ExternalAccountKey;
use zirbana_docker_tests::{docker, image, unique_name};
use zirbana_faults::Fault;
use zirbana_reverse_proxy::traefik::startup::{Authority, EntryPoint, Profile, Resolver, Startup, Tls};
use zirbana_reverse_proxy::traefik::{Backend, Certificate, CertificateName, Domain, Endpoint, Host, Http, Proxy, Revision, Route, RouteError, Routes, SubjectName};

use super::fixtures::{DIRECTORY, WITHIN, connect, create_network, interrupted, start_backends, start_container, start_proxy};

// --- [VALUES] --------------------------------------------------------------------------

const HOST: &str = "shop.example.test";
const NEXT: &str = "blog.example.test";

const SECURE: EntryPoint<'static> = EntryPoint { name: "tls", port: 443, tls: Tls::Terminated, .. };
const WEB: EntryPoint<'static> = EntryPoint { name: "web", port: 80, tls: Tls::Redirect { port: SECURE.port }, .. };

// --- [FIXTURES] ------------------------------------------------------------------------

fn issue(name: &str) -> Result<Certificate, Box<dyn Error>> { issue_until(name, None) }

fn issue_until(name: &str, end: Option<Date>) -> Result<Certificate, Box<dyn Error>> {
    let mut params = CertificateParams::new([name.to_owned()])?;
    params.distinguished_name = DistinguishedName::new();
    params.not_after = end.map_or(params.not_after, |end| date_time_ymd(end.year().into(), end.month().cast_unsigned(), end.day().cast_unsigned()));
    let key = KeyPair::generate()?;
    Ok([params.self_signed(&key)?.pem(), key.serialize_pem()].concat().parse()?)
}

async fn served(proxy: &Proxy<impl Host>, hosts: &[&str]) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
    let certificates = proxy.certificates().await?;
    let hosts = hosts.iter().map(|host| Ok(((*host).to_owned(), certificates.served(&host.parse()?).map(|certificate| certificate.fingerprint.clone()))));
    Ok(hosts.collect::<Result<Vec<_>, Box<dyn Error>>>()?.into_iter().filter_map(|(host, fingerprint)| Some((host, fingerprint?))).collect())
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn issued_certificates_serve_until_they_are_replaced_or_taken_away() -> Result<(), Box<dyn Error>> {
    let (engine, network) = (connect()?, create_network()?);
    let startup = Startup { directory: DIRECTORY, entry_points: &[WEB, SECURE], .. };
    let proxy = start_proxy(&engine, &network, &[], startup.arguments()).await?;
    let both = |shop: &Certificate, blog: &Certificate| BTreeMap::from([(HOST.to_owned(), shop.fingerprint()), (NEXT.to_owned(), blog.fingerprint())]);

    let [shop, wild, spare] = ["shop", "wildcard", "spare"].map(CertificateName::Named);
    let (wildcard, first, second) = (issue("*.example.test")?, issue(HOST)?, issue(HOST)?);
    proxy.install_certificates([(shop, Some(&first)), (wild, Some(&wildcard))], WITHIN).await?;
    assert_eq!(served(&proxy, &[HOST, NEXT]).await?, both(&first, &wildcard), "each name has the certificate that fits it best");
    let modes = proxy.host.exec(&format!("stat -c %a {DIRECTORY}/*"))?;
    assert_eq!(modes.lines().collect::<BTreeSet<_>>(), BTreeSet::from(["600"]), "the files hold private keys");

    proxy.install_certificates([(shop, Some(&second))], WITHIN).await?;
    assert_eq!(served(&proxy, &[HOST, NEXT]).await?, both(&second, &wildcard), "a renewed certificate serves at once, although the former one still covered its name");
    let shadowed = proxy.install_certificates([(spare, Some(&first))], WITHIN).await;
    assert_matches!(&shadowed, Err(RouteError::Unloaded { files, .. }) if files.len() == 1, "two files with a certificate for the same names");
    proxy.install_certificates([(shop, None), (spare, None)], WITHIN).await?;
    assert_eq!(served(&proxy, &[HOST, NEXT]).await?, both(&wildcard, &wildcard), "without a certificate of its own, a name falls back to the wildcard");
    let covered = BTreeSet::from([HOST.parse::<SubjectName>()?]);
    assert_matches!(proxy.certify(&HOST.parse()?, WITHIN).await, Err(RouteError::Overlapping { names }) if names == covered, "a name whose certificate stands in a file orders none");
    assert_matches!(proxy.certify(&"example.test".parse()?, WITHIN).await, Err(RouteError::ResolverAbsent), "nobody can order here");
    Ok(())
}

#[tokio::test]
async fn clients_reach_one_address_plain_or_with_the_default_certificate() -> Result<(), Box<dyn Error>> {
    const FRONT: EntryPoint<'static> = EntryPoint { name: "front", port: 9000, tls: Tls::Optional, .. };
    let (engine, network) = (connect()?, create_network()?);
    let (_, [backend, ..]) = start_backends(&network)?;
    let proxy = start_proxy(&engine, &network, &[], Startup { directory: DIRECTORY, entry_points: &[FRONT], .. }.arguments()).await?;
    let backends = [Backend { endpoint: backend.into(), .. }].into();
    let route = Route { entry_point: FRONT.into(), http: Some(Http { .. }), revisions: BTreeMap::from([("v1".to_owned(), Revision { backends, .. })]) };
    proxy.install([("front", &Routes::new([route])?)], WITHIN).await?;

    let [named, own, next] = [issue(HOST)?, issue(&proxy.host.address)?, issue(&proxy.host.address)?];
    let answer = |scheme: &str, trusted: &Certificate| {
        let url = format!("{scheme}://{}:{}", proxy.host.address, FRONT.port);
        docker(&["run", "--rm", "--interactive", "--network", &network, "--entrypoint", "curl", &image("curl")?, "--silent", "--show-error", "--cacert", "/dev/stdin", &url], &trusted.chain)
    };
    proxy.install_certificates([(CertificateName::Named("shop"), Some(&named)), (CertificateName::Default, Some(&own))], WITHIN).await?;
    assert_eq!(served(&proxy, &[HOST]).await?, BTreeMap::from([(HOST.to_owned(), named.fingerprint())]), "a name keeps its own certificate");
    assert_eq!([answer("http", &own)?, answer("https", &own)?], [backend.to_string(), backend.to_string()], "a client that dials an address sends no name");
    proxy.install_certificates([(CertificateName::Default, Some(&next))], WITHIN).await?;
    assert_eq!(answer("https", &next)?, backend.to_string(), "renewed");
    Ok(())
}

#[tokio::test]
async fn a_proxy_orders_certificates_beside_those_installed_for_other_names() -> Result<(), Box<dyn Error>> {
    let (engine, network, volume) = (connect()?, create_network()?, unique_name(env!("CARGO_PKG_NAME"))?);
    let (_, names) = start_container(&network, &[image("pebble_challtestsrv")?.as_str(), "-defaultIPv4", "", "-defaultIPv6", ""])?;
    let options = ["--network-alias", "pebble", "--volume", "/test/certs", "--env", "PEBBLE_VA_NOSLEEP=1", "--env", "PEBBLE_WFE_NONCEREJECT=0"];
    let settings = ["-strict", "-config", "/test/config/pebble-config-external-account-bindings.json", "-dnsserver", &format!("{names}:8053")];
    let (authority, _) = start_container(&network, &[&options[..], &[image("pebble")?.as_str()], &settings].concat())?;
    let account = ExternalAccountKey { id: "kid-1".to_owned(), key: SecretString::from("zWNDZM6eQGHWpSRTPal5eIUYFTu7EajVIoguysqZ9wG44nMEtx3MUAsUDkMTQ12W") };
    let resolver = Resolver {
        email: "team@example.test",
        http: WEB,
        authority: Some(Authority { directory: "https://pebble:14000/dir", external_account: Some(&account) }),
        profile: Some(Profile { name: "default", lifetime: Duration::from_hours(90 * 24) }),
    };
    let tunnel = EntryPoint { name: "tunnel", port: 5002, .. };
    let entry_points = [tunnel, SECURE];
    let startup = Startup { directory: DIRECTORY, entry_points: &entry_points, resolver: Some(&resolver), .. };
    let mount = ["--volume", &format!("{volume}:{DIRECTORY}")];
    let trusted = ["--volumes-from", &authority, "--env", "LEGO_CA_CERTIFICATES=/test/certs/pebble.minica.pem"];
    let options = [&mount[..], &trusted].concat();
    let proxy = start_proxy(&engine, &network, &options, startup.arguments()).await?;
    let started = proxy.entry_points().await?;
    assert_eq!(started, BTreeSet::from(["tls", "traefik", "tunnel", "web"].map(str::to_owned)), "the entry point of the resolver starts with the others");

    let [host, next] = [HOST.parse::<Domain>()?, NEXT.parse::<Domain>()?];
    let backends = [Backend { endpoint: "192.0.2.12:8080".parse()?, .. }].into();
    let route = Route { entry_point: SECURE.into(), http: Some(Http { host: Some(HOST.to_owned()), .. }), revisions: BTreeMap::from([("v1".to_owned(), Revision { backends, .. })]) };
    proxy.install([("shop", &Routes::new([route])?)], WITHIN).await?;
    assert_matches!(proxy.account().await?, None, "nobody has ordered yet");
    let wildcard = proxy.certify(&"*.example.test".parse()?, Duration::from_hours(1)).await;
    assert_matches!(wildcard, Err(RouteError::Uncertified { .. }), "refused at once, as nobody can prove a wildcard over HTTP");

    let files = || Ok::<_, Box<dyn Error>>(proxy.host.exec(&format!("ls {DIRECTORY}"))?.lines().map(str::to_owned).collect::<BTreeSet<_>>());
    let without_orders = files()?;
    let written = Fault::CrashAfter.at(3);
    assert_matches!(written.run(interrupted(&proxy, &written).certify(&host, WITHIN)).await, None, "killed once the order is written");
    assert_ne!(files()?, without_orders, "an order waits in a file of its own");
    proxy.cancel_order(&host).await?;
    assert_eq!(files()?, without_orders, "a cancelled order leaves no file");
    let refused = proxy.certify(&host, Duration::from_secs(15)).await;
    assert_matches!(&refused, Err(RouteError::Uncertified { host, reasons }) if host == HOST && !reasons.is_empty(), "a name that leads nowhere");

    for host in [HOST, NEXT] {
        proxy.host.exec(&format!("wget -qO - --post-data='{{\"host\":\"{host}\",\"addresses\":[\"{}\"]}}' http://{names}:8055/add-a", proxy.host.address))?;
    }
    let issued = proxy.certify(&host, WITHIN).await?;
    assert_eq!(proxy.certify(&host, Duration::ZERO).await?, issued, "a covered host orders nothing again");
    let written = Fault::CrashAfter.at(3);
    assert_matches!(written.run(interrupted(&proxy, &written).certify(&next, WITHIN)).await, None, "killed once the order is written");
    let ordered = proxy.certify(&next, WITHIN).await?;
    assert_eq!(files()?, without_orders, "no order leaves a file, whether it ended or was killed");

    let [shop, wild] = ["shop", "wildcard"].map(CertificateName::Named);
    let [own, covering, wildcard] = [issue(HOST)?, issue("*.example.test")?, issue("*.internal.test")?];
    let held = [HOST, NEXT].map(str::parse::<SubjectName>).into_iter().collect::<Result<BTreeSet<SubjectName>, _>>()?;
    assert_eq!(proxy.certificates().await?.ordered().collect::<BTreeSet<_>>(), held);
    let overlapping = proxy.install_certificates([(wild, Some(&covering))], WITHIN).await;
    assert_matches!(overlapping, Err(RouteError::Overlapping { names }) if names == held, "a wildcard keeps Traefik from ordering what it covers");
    proxy.install_certificates([(wild, Some(&wildcard))], WITHIN).await?;
    let hosts = [HOST, NEXT, "news.internal.test"];
    let expected = |shop: &str| hosts.map(str::to_owned).into_iter().zip([shop.to_owned(), ordered.fingerprint.clone(), wildcard.fingerprint()]).collect::<BTreeMap<_, _>>();
    assert_eq!(served(&proxy, &hosts).await?, expected(&issued.fingerprint), "ordered and installed certificates serve beside each other");

    let account = proxy.account().await?.ok_or("the resolver keeps no account")?;
    let elsewhere = start_proxy(&engine, &network, &trusted, startup.arguments()).await?;
    let container = Proxy { host: elsewhere.host.container.clone(), administration: elsewhere.administration, directory: elsewhere.directory.clone() };
    container.import_account(&account).await?;
    elsewhere.answering(WITHIN).await?;
    assert_eq!(elsewhere.certify(&host, WITHIN).await?, issued, "the names lead to the former proxy, so an order of its own could not succeed");
    container.move_certificates(&[(wild, &covering)], &[], WITHIN).await?;
    let taken = BTreeMap::from([HOST, NEXT].map(|host| (host.to_owned(), covering.fingerprint())));
    assert_eq!((served(&elsewhere, &[HOST, NEXT]).await?, elsewhere.certificates().await?.ordered().next()), (taken, None), "one stop takes the names over from the resolver");

    let ending = issue_until(HOST, Some(Timestamp::now().to_zoned_datetime(TimeZone::UTC).date().checked_add(2.days())?))?;
    elsewhere.install_certificates([(shop, Some(&ending))], WITHIN).await?;
    container.move_certificates(&[], &[(shop, &ending)], WITHIN).await?;
    assert_eq!(served(&elsewhere, &[HOST]).await?, BTreeMap::from([(HOST.to_owned(), ending.fingerprint())]), "it serves on from the resolver, which cannot prove the name yet");
    assert_eq!(elsewhere.certificates().await?.ordered().collect::<Vec<_>>(), [HOST.parse::<SubjectName>()?]);
    let endpoint = Endpoint::Name { host: elsewhere.host.container.id.clone(), port: WEB.port.try_into()? };
    let revisions = BTreeMap::from([("v1".to_owned(), Revision { backends: [Backend { endpoint, .. }].into(), .. })]);
    let http = Http { host: Some(HOST.to_owned()), path: Some("/.well-known/acme-challenge".to_owned()), .. };
    proxy.install([("proving", &Routes::new([Route { entry_point: tunnel.into(), http: Some(http), revisions }])?)], WITHIN).await?;
    engine.restart(&elsewhere.host.container.id).await?;
    let renewing = async {
        loop {
            match served(&elsewhere, &[HOST]).await.ok().and_then(|mut served| served.remove(HOST)) {
                Some(fingerprint) if fingerprint != ending.fingerprint() && fingerprint != covering.fingerprint() => break,
                Some(_) | None => sleep(Duration::from_millis(250)).await,
            }
        }
    };
    timeout(WITHIN, renewing).await.map_err(|_| "Traefik renews a certificate that it did not order, before it ends")?;
    container.forget_certificates(&held, WITHIN).await?;
    assert_eq!(elsewhere.certificates().await?.ordered().next(), None, "names that leave take their certificates out of the resolver");

    docker(&["stop", &proxy.host.container.id], "")?;
    proxy.discard_ordered(&BTreeSet::from([HOST.parse::<SubjectName>()?])).await?;
    let replacing = Startup { certificates: &[(shop, &own)], ..startup };
    for (path, contents) in replacing.files() {
        let write = format!("umask 077 && cat > {path}");
        let command = ["--entrypoint", "sh", &image("traefik")?, "-c", &write];
        docker(&[&["run", "--rm", "--interactive"][..], &mount, &command].concat(), core::str::from_utf8(contents.expose_secret())?)?;
    }
    let successor = start_proxy(&engine, &network, &options, replacing.arguments()).await?;
    assert_matches!(successor.certify(&host, WITHIN).await, Err(RouteError::Overlapping { .. }));
    assert_eq!(served(&successor, &hosts).await?, expected(&own.fingerprint()), "the order of a name goes once a certificate is installed for it, and the others stay");
    Ok(())
}
