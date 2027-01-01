use core::{assert_matches, time::Duration};

use futures::future::join;
use hickory_resolver::{TokioResolver, proto::rr::Name};
use itertools::Itertools;
use zirbana_accounts::{ProviderError, Refusal};
use zirbana_accounts_tests::Outcome;
use zirbana_dns::capabilities::Capabilities;
use zirbana_dns::challenges::{Alias, ChallengeLocation};
use zirbana_dns::delegation::{Delegation, Share};
use zirbana_dns::propagation::{Expectation, Propagation};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::zones::{Visibility, ZoneClient};
use zirbana_dns::{DnsError, Publication};
use zirbana_dns_tests::{Hierarchy, Impairment, Symptom};
use zirbana_docker_tests::Network;

use crate::publications::{InMemoryProvider, Publisher, SETS, SHOP, WITHIN};

// --- [OPERATIONS] ----------------------------------------------------------------------

async fn proven(zone: &ZoneClient, expected: Vec<Expectation>) -> Result<Vec<bool>, DnsError> { Ok(zone.propagation(expected).await?.iter().map(Propagation::is_proven).collect()) }

// --- [FIXTURES] ------------------------------------------------------------------------

fn record(name: &str, kind: &str, text: &str) -> Result<RecordSet, DnsError> { RecordSet::parse(name, kind, Ttl::Seconds(300), [text]) }

async fn copy(domain: &str, server: &str, resolver: &TokioResolver) -> Result<ZoneClient, DnsError> {
    let capabilities = Capabilities { flattens_cnames: true, proxies: true, ..SETS };
    Ok(InMemoryProvider::for_zone(domain, Visibility::Public, &[server], capabilities).client().await?.with_resolver(resolver.clone()))
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [DELEGATED_SERVERS]

#[tokio::test]
async fn every_server_the_parent_names_has_to_answer_for_a_record() -> Outcome {
    let hierarchy = Hierarchy::start(&Network::create()?, ["ns.own.test", "ns.other.test", "ns.lame.test", "ns.pair.test", "ns.pair.test"])?;
    let ([_, silent_parent], [own, other, lame, pair, silent]) = (&hierarchy.parent, &hierarchy.servers);
    let records = "@ NS ns.own.test.\nwww A 203.0.113.9\nmail A 203.0.113.9";
    for (server, zone) in [(own, "whole.test"), (own, "split.test"), (lame, "lame.test"), (pair, "deaf.test"), (silent, "deaf.test")] {
        server.serve(zone, records)?;
    }
    other.serve("split.test", "@ NS ns.other.test.\nmail A 203.0.113.9")?;
    let delegated = ["whole NS ns.own", "split NS ns.own", "split NS ns.other", "lame NS ns.lame", "deaf NS ns.pair", "mute NS ns.mute", "lost NS nowhere"].join("\n");
    hierarchy.delegate(&format!("{delegated}\nns.mute A {}", silent.address))?;
    let (lameness, silence, resolver) = (lame.impair(Symptom::Lameness)?, silent.impair(Symptom::Silence)?, hierarchy.resolver()?);

    let expected = [
        ("whole.test", [true, false, true]),
        ("split.test", [false, false, true]),
        ("deaf.test", [true, false, true]),
        ("lame.test", [false, false, false]),
        ("mute.test", [false, false, false]),
        ("lost.test", [false, false, false]),
        ("gone.test", [false, true, true]),
    ];
    let mut verdicts = Vec::new();
    for (domain, _) in expected {
        let zone = copy(domain, "ns.own.test", &resolver).await?;
        let (www, absent) = (record(&format!("www.{domain}"), "A", "203.0.113.9")?, record(&format!("none.{domain}"), "A", "203.0.113.9")?);
        verdicts.push((domain, proven(&zone, vec![Expectation::Published(www.clone()), Expectation::Withdrawn(www), Expectation::Withdrawn(absent)]).await?));
    }
    assert_eq!(verdicts, expected.map(|(domain, verdicts)| (domain, verdicts.to_vec())), "published, withdrawn, and withdrawn where nothing was");

    let split = ZoneClient::external("split.test", resolver.clone()).await?;
    let [www, mail, none] = ["www", "mail", "none"].try_map(|host| record(&format!("{host}.split.test"), "A", "203.0.113.9"))?;
    let sets = split.record_sets(&[www.clone(), mail.clone(), none.clone()]).await?;
    assert_matches!(
        [&www, &mail, &none].map(|set| sets.get(set.key())),
        [Some(Err(DnsError::Protocol { .. })), Some(Ok(served)), Some(Ok(absent))] if *served == [mail.clone()] && absent.is_empty(),
        "servers that disagree hide one record alone"
    );

    let unheard = silent_parent.impair(Symptom::Silence)?;
    let gone = copy("gone.test", "ns.own.test", &resolver).await?;
    let unread = gone.propagation(vec![Expectation::Withdrawn(record("www.gone.test", "A", "203.0.113.9")?)]).await;
    assert_matches!(unread, Err(DnsError::Protocol { .. }), "a silent server of the parent can still delegate to servers that answer");
    [unheard, silence, lameness].into_iter().try_for_each(Impairment::end)?;
    Ok(())
}

#[tokio::test]
async fn answers_a_server_makes_up_prove_what_the_zone_holds() -> Outcome {
    let hierarchy = Hierarchy::start(&Network::create()?, ["ns.own.test"])?;
    let [own] = &hierarchy.servers;
    let addresses = (1..=40).map(|number| format!("198.51.100.{number}")).collect_vec();
    let records = [
        "@ NS ns.own.test.",
        "alias 3600 CNAME www.example.net.",
        "edge A 104.16.0.1",
        "*.any A 203.0.113.7",
        "own.any A 203.0.113.9",
        "sub 3600 NS ns.example.net.",
        "text TXT other",
        &addresses.iter().format_with("\n", |address, line| line(&format_args!("many A {address}"))).to_string(),
    ];
    own.serve("shop.test", &records.join("\n"))?;
    hierarchy.delegate("shop NS ns.own.test.\ncdn A 104.16.0.1\ncdn A 104.16.0.2")?;
    let zone = copy("shop.test", "ns.own.test", &hierarchy.resolver()?).await?;
    let proxied = |origin: &str| RecordSet::parse("edge.shop.test", "A", Ttl::Proxied, [origin]);
    let expected = [
        (Expectation::Withdrawn(record("old.any.shop.test", "A", "203.0.113.7")?), true),
        (Expectation::Withdrawn(record("own.any.shop.test", "A", "203.0.113.9")?), false),
        (Expectation::Withdrawn(record("text.shop.test", "TXT", "proof")?), true),
        (Expectation::Published(record("edge.shop.test", "CNAME", "cdn.test.")?), true),
        (Expectation::Published(record("edge.shop.test", "CNAME", "a.nic.test.")?), false),
        (Expectation::Published(record("edge.shop.test", "CNAME", "none.test.")?), false),
        (Expectation::Published(proxied("203.0.113.7")?), true),
        (Expectation::Published(proxied("104.16.0.1")?), false),
        (Expectation::Published(record("alias.shop.test", "CNAME", "www.example.net.")?), false),
        (Expectation::Published(record("sub.shop.test", "NS", "ns.example.net.")?), true),
        (Expectation::Published(RecordSet::parse("many.shop.test", "A", Ttl::Seconds(300), addresses.iter().map(String::as_str))?), true),
        (Expectation::Published(record("many.shop.test", "A", "198.51.100.1")?), false),
        (Expectation::Withdrawn(RecordSet::parse("many.shop.test", "A", Ttl::Seconds(300), ["198.51.100.1", "203.0.113.7"])?), false),
    ];
    let (expectations, verdicts): (Vec<_>, Vec<_>) = expected.into_iter().unzip();
    let proofs = zone.propagation(expectations).await?;
    assert_eq!(proofs.iter().map(Propagation::is_proven).collect_vec(), verdicts, "{}", proofs.iter().format("\n"));
    Ok(())
}

#[tokio::test]
async fn a_publication_ends_once_no_server_gives_a_former_answer() -> Outcome {
    let hierarchy = Hierarchy::start(&Network::create()?, ["ns.own.test"])?;
    let [own] = &hierarchy.servers;
    let serve = |records: &str| own.serve("shop.test", &format!("@ NS ns.own.test.\n{records}"));
    serve("")?;
    hierarchy.delegate("shop NS ns.own.test.")?;
    let [direct, moved] = ["203.0.113.7", "203.0.113.9"].try_map(|address| record("www.shop.test", "A", address))?;
    let proxied = RecordSet::parse("www.shop.test", "CNAME", Ttl::Proxied, ["origin.example.net."])?;
    let mut shop = Publisher::new(ZoneClient::external("shop.test", hierarchy.resolver()?).await?, [proxied.clone()]);
    for (desired, former, present) in [
        (vec![direct], "www A 203.0.113.7\nwww AAAA 2606:4700::1", "www A 203.0.113.7"),
        (vec![moved], "www A 203.0.113.7", "www A 203.0.113.9"),
        (vec![proxied], "www A 203.0.113.9", "www A 104.16.0.1"),
        (Vec::new(), "www A 104.16.0.1", ""),
    ] {
        serve(former)?;
        let convergence = shop.zone.convergence(&shop.stored.clone().revised(desired.clone())).await?;
        assert!(!convergence.propagation.iter().all(Propagation::is_proven) && !convergence.cached.is_empty(), "a former answer is still served:\n{convergence}");
        let (published, served) = join(shop.publish(desired), async { serve(present) }).await;
        served?;
        published?;
    }
    Ok(())
}

// --- [DELEGATIONS]

#[tokio::test]
async fn a_copy_answers_for_itself_while_the_parent_sends_visitors_to_another() -> Outcome {
    let hierarchy = Hierarchy::start(&Network::create()?, ["ns.source.test", "ns.destination.test"])?;
    let ([_, second_parent], [source, destination]) = (&hierarchy.parent, &hierarchy.servers);
    source.serve("shop.test", "@ 6 NS ns.source.test.\nwww A 203.0.113.7")?;
    destination.serve("shop.test", "@ 2 NS ns.destination.test.\nwww A 203.0.113.9")?;
    hierarchy.delegate(&format!("shop 4 NS ns.source.test.\nshop 9 DS 12345 13 2 {}", "AB".repeat(32)))?;
    let resolver = hierarchy.resolver()?;
    let (former, next) = (copy("shop.test", "ns.source.test", &resolver).await?, copy("shop.test", "ns.destination.test", &resolver).await?);
    let published = || Ok::<_, DnsError>(vec![Expectation::Published(record("www.shop.test", "A", "203.0.113.9")?)]);
    assert_eq!([proven(&next, published()?).await?, proven(&next.clone().listed(), published()?).await?, proven(&former.clone().listed(), published()?).await?], [[false], [true], [false]]);

    let shares = async |delegation: &Delegation| {
        let [former, next] = [&former, &next].map(|zone| &zone.zone().observed);
        (delegation.share(&resolver, former).await, delegation.share(&resolver, next).await)
    };
    let before = Delegation::read(&resolver, "shop.test").await?;
    assert_eq!((before.lifetime()?, &before.ds_ttl), (Duration::from_secs(10), &Ok(Some(9))), "a resolver can ask the zone for its NS records just before those of the parent expire:\n{before}");
    assert_matches!(shares(&before).await, (Ok(Share::Whole), Ok(Share::None)));

    let lag = second_parent.impair(Symptom::Lag)?;
    hierarchy.delegate("shop 4 NS ns.destination.test.")?;
    let split = Delegation::read(&resolver, "shop.test").await?;
    assert_matches!(shares(&split).await, (Ok(Share::Part), Ok(Share::Part)), "{split}");

    lag.end()?;
    let after = Delegation::read(&resolver, "shop.test").await?;
    assert_eq!((after.lifetime()?, &after.ds_ttl), (Duration::from_secs(6), &Ok(None)));
    assert_matches!(shares(&after).await, (Ok(Share::None), Ok(Share::Whole)), "{after}");

    let silence = second_parent.impair(Symptom::Silence)?;
    let unheard = Delegation::read(&resolver, "shop.test").await?;
    assert_matches!((shares(&unheard).await, unheard.lifetime()), ((Err(_), Ok(Share::Part)), Err(_)), "nobody can say what the silent server names:\n{unheard}");
    Ok(silence.end()?)
}

#[tokio::test]
async fn a_zone_stays_while_a_server_of_its_parent_names_one_of_its_servers() -> Outcome {
    let hierarchy = Hierarchy::start(&Network::create()?, ["ns.own.test", "ns.next.test"])?;
    let provider = InMemoryProvider::for_zone("shop.test", Visibility::Public, &["ns.own.test"], SETS);
    let zone = provider.client().await?.with_resolver(hierarchy.resolver()?);
    zone.check_removal().await?;
    for delegation in ["shop NS ns.own.test.", "shop NS ns.own.test.\nshop NS ns.next.test."] {
        hierarchy.delegate(delegation)?;
        let refused = zone.check_removal().await;
        assert_matches!(refused, Err(DnsError::Provider(ProviderError::Refused { refusal: Refusal::State(_), .. })), "visitors arrive through {delegation}");
    }
    hierarchy.delegate("shop NS ns.next.test.")?;
    zone.check_removal().await?;

    let beside = InMemoryProvider::for_zone("shop.test", Visibility::Public, &["a.nic.test", "b.nic.test"], SETS);
    hierarchy.parent.iter().try_for_each(|server| server.serve("shop.test", "@ NS a.nic.test.\n@ NS b.nic.test."))?;
    Ok(beside.client().await?.with_resolver(hierarchy.resolver()?).check_removal().await?)
}

// --- [CHALLENGES]

#[tokio::test]
async fn a_proof_belongs_where_the_aliases_of_its_name_lead() -> Outcome {
    let hierarchy = Hierarchy::start(&Network::create()?, ["ns.customer.test", "ns.team.test"])?;
    let [customer, team] = &hierarchy.servers;
    let aliases = [
        "_acme-challenge CNAME customer.proofs.team.test.",
        "_acme-challenge.loop CNAME _acme-challenge.back",
        "_acme-challenge.back CNAME _acme-challenge.loop",
        "_acme-challenge.lost CNAME proofs.broken.test.",
    ];
    customer.serve("customer.test", &format!("@ NS ns.customer.test.\n{}", aliases.join("\n")))?;
    team.serve("team.test", "@ NS ns.team.test.\ncustomer.proofs TXT apex\ncustomer.proofs TXT wildcard\ncustomer.proofs TXT another")?;
    hierarchy.delegate("customer NS ns.customer.test.\nteam NS ns.team.test.\nbroken NS nowhere.test.")?;
    let resolver = hierarchy.resolver()?;

    let location = ChallengeLocation::follow(&resolver, "_acme-challenge.customer.test").await?;
    let [first, last, zone] = ["_acme-challenge.customer.test.", "customer.proofs.team.test.", "team.test."].map(Name::from_ascii);
    let last = last?;
    assert_eq!(location, ChallengeLocation { name: last.clone(), zone: zone?, aliases: vec![Alias { name: first?, target: last, ttl: 300 }] });
    let direct = ChallengeLocation::follow(&resolver, "_acme-challenge.www.customer.test").await?;
    assert_eq!((direct.name.to_ascii(), direct.zone.to_ascii(), direct.aliases), ("_acme-challenge.www.customer.test.".to_owned(), "customer.test.".to_owned(), Vec::new()));
    let circular = ChallengeLocation::follow(&resolver, "_acme-challenge.loop.customer.test").await;
    assert_matches!(circular, Err(DnsError::Refused { subject, .. }) if subject == "_acme-challenge.back.customer.test.");
    let broken = ChallengeLocation::follow(&resolver, "_acme-challenge.lost.customer.test").await;
    assert_matches!(broken, Err(DnsError::Protocol { operation, .. }) if operation.ends_with("at proofs.broken.test."));

    let zone = ZoneClient::external("team.test", resolver).await?;
    let missing = zone.convergence(&zone.challenge(SHOP, &location, ["apex", "missing"])?).await?;
    assert!(!missing.propagation.iter().all(Propagation::is_proven), "one of the proofs is not served:\n{missing}");
    zone.publish(zone.challenge(SHOP, &location, ["apex", "wildcard"])?, WITHIN, async |_: &Publication| Ok::<_, DnsError>(())).await?;
    Ok(())
}
