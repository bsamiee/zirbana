use core::net::{IpAddr, Ipv4Addr};
use core::{assert_matches, slice::from_ref, time::Duration};
use std::collections::BTreeSet;
use std::io::{self, ErrorKind};
use std::sync::Arc;

use hickory_resolver::{TokioResolver, proto::rr::Name};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use zirbana_accounts_tests::Outcome;
use zirbana_dns::capabilities::{Capabilities, Unsupported};
use zirbana_dns::moves::{Copies, DelegationSigner, Move, MoveClient, Progress, Stage};
use zirbana_dns::records::{RecordKey, RecordSet};
use zirbana_dns::zones::{Visibility, ZoneClient};
use zirbana_dns::{DnsError, ZoneProvider};
use zirbana_dns_tests::{Hierarchy, Symptom};
use zirbana_docker_tests::Network;

use crate::publications::{InMemoryProvider, STRANGER, record, values};

// --- [FIXTURES] ------------------------------------------------------------------------

const APEX: &str = "shop.test";
const FORMER: &str = "shop 900 NS ns.source.test.";
const NEXT: &str = "shop 900 NS ns.destination.test.";
const LOOKS: usize = 12;

struct Fixture {
    hierarchy: Hierarchy<2>,
    providers: Copies<Arc<InMemoryProvider>>,
    resolver: TokioResolver,
}

impl Fixture {
    fn start(source: Capabilities, records: &[RecordSet]) -> Outcome<Self> {
        let hierarchy = Hierarchy::start(&Network::create()?, ["ns.source.test", "ns.destination.test"])?;
        let provider = |server, capabilities| InMemoryProvider::new(APEX, Visibility::Public, &[server], capabilities);
        let providers = Copies { source: provider("ns.source.test", source), destination: provider("ns.destination.test", Capabilities::default()) };
        providers.source.replace(records)?;
        let resolver = hierarchy.resolver()?;
        let fixture = Self { hierarchy, providers, resolver };
        fixture.hierarchy.delegate(FORMER)?;
        fixture.serve()?;
        Ok(fixture)
    }

    async fn begin(&self, parent: Option<&Arc<InMemoryProvider>>) -> Result<(MoveClient, Move), DnsError> { begin(&self.providers, parent, &self.resolver).await }

    fn serve(&self) -> io::Result<()> {
        let [source, destination] = &self.hierarchy.servers;
        source.serve(APEX, &format!("@ NS ns.source.test.\n{}", self.providers.source.zone_file()))?;
        destination.serve(APEX, &format!("@ NS ns.destination.test.\n{}", self.providers.destination.zone_file()))
    }

    async fn run(&self, client: &MoveClient, record: Move) -> Outcome<Progress> { run(client, record, || self.serve()).await }

    async fn assert_visited(&self, address: [u8; 4]) -> Outcome {
        let answer = self.resolver.lookup_ip(Name::from_ascii("www.shop.test.")?).await?;
        assert_eq!(answer.iter().collect_vec(), [IpAddr::from(Ipv4Addr::from(address))], "a visitor gets the present address");
        assert_eq!(self.providers.source.contents(), self.providers.destination.contents(), "both copies hold the same");
        Ok(())
    }
}

async fn begin(providers: &Copies<Arc<InMemoryProvider>>, parent: Option<&Arc<InMemoryProvider>>, resolver: &TokioResolver) -> Result<(MoveClient, Move), DnsError> {
    let parent = match parent {
        Some(provider) => Some(provider.client().await?.with_resolver(resolver.clone())),
        None => None,
    };
    let start = Move::new(&providers.source.client().await?, &providers.destination.client().await?).await?;
    let accounts = providers.clone().map(|provider| provider as Arc<dyn ZoneProvider>);
    Ok((MoveClient::new(accounts, parent)?.with_resolver(resolver.clone()), start))
}

async fn run(client: &MoveClient, record: Move, serve: impl Fn() -> io::Result<()>) -> Outcome<Progress> {
    let mut stored = json!(record);
    for _ in 0..LOOKS {
        serve()?;
        match client.advance(&Move::deserialize(&stored)?).await? {
            Progress::Stage(next) | Progress::Wait { record: next, reason: DnsError::Unconfirmed { .. }, .. } => stored = json!(next),
            end @ (Progress::Wait { .. } | Progress::Left(_)) => return serve().map(|()| end).map_err(Into::into),
        }
    }
    Err(format!("the move goes on without an end: {stored}").into())
}

fn waiting(progress: Progress) -> Outcome<(Move, bool, DnsError)> {
    match progress {
        Progress::Wait { record, reason, is_blocked, .. } => Ok((record, is_blocked, reason)),
        other => Err(format!("the move ends early: {other:?}").into()),
    }
}

fn expired(record: &Move) -> Outcome<Move> {
    let Stage::Draining { lifetime, until: Some(_) } = record.stage else { return Err(format!("nothing expires in {:?}", record.stage).into()) };
    Ok(Move { stage: Stage::Draining { lifetime, until: Some(Timestamp::now()) }, ..record.clone() })
}

fn unmovable(reason: DnsError) -> Outcome<BTreeSet<String>> {
    let DnsError::Unmovable { reasons, .. } = reason else { return Err(reason.into()) };
    let subject = |reason: DnsError| match reason {
        DnsError::Diverged { key, .. } | DnsError::Unsupported { key, reason: Unsupported::ApexCname | Unsupported::Proxy, .. } => Ok(key.to_string()),
        DnsError::Refused { subject, .. } => Ok(subject),
        DnsError::Held { kind, .. } => Ok(kind.to_string()),
        other => Err(other),
    };
    Ok(reasons.into_iter().map(subject).collect::<Result<_, _>>()?)
}

fn address(text: &str) -> Result<RecordSet, DnsError> { record("www.shop.test", "A", 300, &[text]) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [STAGES]

#[tokio::test]
async fn a_zone_moves_while_it_serves_and_loses_no_edit_of_others() -> Outcome {
    let team = [record("team.shop.test", "NS", 300, &["ns.team.shop.test."])?, record("ns.team.shop.test", "A", 300, &["203.0.113.50"])?];
    let others = [record("mail.shop.test", "TXT", 300, &["first"])?, record("*.any.shop.test", "A", 600, &["203.0.113.7"])?];
    let fixture = Fixture::start(Capabilities::default(), &[&team[..], &others, &[address("203.0.113.7")?]].concat())?;
    let (Copies { source, destination }, [_, second_parent]) = (&fixture.providers, &fixture.hierarchy.parent);
    let (client, start) = fixture.begin(None).await?;

    let (staged, is_blocked, reason) = waiting(fixture.run(&client, start).await?)?;
    assert_matches!((is_blocked, reason), (true, DnsError::Undelegated { servers, .. }) if servers == BTreeSet::from(["ns.destination.test".to_owned()]), "a person enters the servers");
    assert_eq!(staged.stage, Stage::Delegating { lifetime: Duration::from_mins(20) }, "900 seconds of the parent, and 300 of the zone for whoever asked it last");
    fixture.assert_visited([203, 0, 113, 7]).await?;

    source.put(STRANGER, &address("203.0.113.8")?)?;
    let (followed, ..) = waiting(fixture.run(&client, staged).await?)?;
    fixture.assert_visited([203, 0, 113, 8]).await?;

    destination.put(STRANGER, &record("mail.shop.test", "TXT", 300, &["unseen"])?)?;
    let (diverged, is_blocked, reason) = waiting(fixture.run(&client, followed).await?)?;
    assert_eq!((is_blocked, unmovable(reason)?), (true, BTreeSet::from(["mail.shop.test. TXT".to_owned()])), "an edit where nobody goes yet waits for a person");
    source.put(STRANGER, &record("mail.shop.test", "TXT", 300, &["unseen"])?)?;

    source.put(STRANGER, &address("203.0.113.10")?)?;
    let lag = second_parent.impair(Symptom::Lag)?;
    fixture.hierarchy.delegate(NEXT)?;
    let (split, is_blocked, reason) = waiting(fixture.run(&client, diverged).await?)?;
    assert_matches!((&split.stage, is_blocked, reason), (Stage::Draining { until: None, .. }, false, DnsError::Undelegated { .. }), "one server of the parent still names the source");
    fixture.assert_visited([203, 0, 113, 10]).await?;
    destination.put(STRANGER, &address("203.0.113.9")?)?;
    let (split, ..) = waiting(fixture.run(&client, split).await?)?;
    fixture.assert_visited([203, 0, 113, 9]).await?;

    lag.end()?;
    let earliest = Timestamp::now() + Duration::from_mins(20);
    let (draining, is_blocked, reason) = waiting(fixture.run(&client, split).await?)?;
    assert_matches!((draining.stage, reason), (Stage::Draining { until: Some(until), .. }, DnsError::Held { until: stated, .. }) if until == stated && until >= earliest && !is_blocked);

    let silence = second_parent.impair(Symptom::Silence)?;
    let (unheard, _, reason) = waiting(fixture.run(&client, expired(&draining)?).await?)?;
    assert_matches!(
        (unheard.stage, reason),
        (Stage::Draining { until: Some(_), .. }, DnsError::Undelegated { .. }),
        "a silent server ends no move, and starts its time anew only once it names the source"
    );
    silence.end()?;

    let held = destination.contents();
    source.replace(from_ref(&record("late.shop.test", "TXT", 300, &["kept"])?))?;
    let (_, is_blocked, reason) = waiting(fixture.run(&client, expired(&draining)?).await?)?;
    assert_eq!((is_blocked, unmovable(reason)?), (true, BTreeSet::from(["late.shop.test. TXT".to_owned()])), "leaving would lose a record that stands at the source alone");
    source.replace(&[])?;
    assert_matches!(fixture.run(&client, expired(&draining)?).await?, Progress::Left(Move { stage: Stage::Left, .. }));
    assert_eq!(destination.contents(), held, "nothing of the emptied source reaches visitors");
    Ok(())
}

#[tokio::test]
async fn a_source_emptied_once_the_parent_names_the_destination_takes_nothing_from_visitors() -> Outcome {
    let fixture = Fixture::start(Capabilities::default(), &[address("203.0.113.7")?, record("mail.shop.test", "TXT", 300, &["first"])?])?;
    let Copies { source, destination } = &fixture.providers;
    let (client, start) = fixture.begin(None).await?;
    let (staged, ..) = waiting(fixture.run(&client, start).await?)?;
    let held = destination.contents();
    fixture.hierarchy.delegate(NEXT)?;
    source.replace(&[address("203.0.113.7")?])?;
    let (draining, ..) = waiting(fixture.run(&client, staged).await?)?;
    source.replace(&[])?;
    let (draining, is_blocked, reason) = waiting(fixture.run(&client, draining).await?)?;
    assert_eq!((is_blocked, unmovable(reason)?.len(), destination.contents()), (true, 2, held.clone()), "both records are named and stand");
    assert_matches!(fixture.run(&client, expired(&draining)?).await?, Progress::Left(_));
    assert_eq!(destination.contents(), held);
    Ok(())
}

#[tokio::test]
async fn a_zone_of_the_team_delegates_by_itself_and_a_move_turns_back() -> Outcome {
    let fixture = Fixture::start(Capabilities::default(), &[address("203.0.113.7")?, record("old.shop.test", "TXT", 300, &["former"])?])?;
    let parent = InMemoryProvider::new("test", Visibility::Public, &["a.nic.test", "b.nic.test"], Capabilities::default());
    let name_server = |server: &str| record(APEX, "NS", 60, &[server]);
    parent.replace(&[name_server("ns.source.test.")?])?;
    let delegate = || fixture.hierarchy.delegate(&parent.zone_file());
    delegate()?;
    let (client, start) = fixture.begin(Some(&parent)).await?;
    assert_eq!(client.withdraw(start.clone()).await?, None, "a move nobody was sent along is dropped");

    let (sent, is_blocked, _) = waiting(fixture.run(&client, start.clone()).await?)?;
    assert!(!is_blocked, "no person has to act");
    assert_eq!(parent.contents(), values(&[name_server("ns.destination.test.")?]));
    let returning = client.withdraw(sent).await?.ok_or("the parent zone holds the new delegation, also while its servers lag")?;
    let back = client.clone().reversed();
    let (returned, ..) = waiting(fixture.run(&back, returning).await?)?;
    assert_eq!(parent.contents(), values(&[name_server("ns.source.test.")?]));
    let (returned, ..) = waiting(fixture.run(&back, returned).await?)?;
    assert_matches!(returned.stage, Stage::Draining { until: Some(_), .. }, "the servers of the parent never named another copy");

    let (sent, ..) = waiting(fixture.run(&client, start).await?)?;
    delegate()?;
    let (draining, ..) = waiting(fixture.run(&client, sent).await?)?;
    assert_matches!(draining.stage, Stage::Draining { until: Some(_), .. });
    fixture.providers.destination.replace(&[address("203.0.113.9")?])?;
    let returning = client.withdraw(draining).await?.ok_or("visitors reach the destination")?;
    let (sent, ..) = waiting(fixture.run(&back, returning).await?)?;
    assert_eq!(fixture.providers.source.contents(), values(&[address("203.0.113.9")?]), "what visitors lost at the destination does not come back with the source");
    fixture.assert_visited([203, 0, 113, 9]).await?;
    assert_eq!(parent.contents(), values(&[name_server("ns.source.test.")?]));
    delegate()?;
    let (draining, ..) = waiting(fixture.run(&back, sent).await?)?;
    assert_matches!(fixture.run(&back, expired(&draining)?).await?, Progress::Left(_));
    fixture.assert_visited([203, 0, 113, 9]).await
}

// --- [OBSTACLES]

#[tokio::test]
async fn everything_that_stands_against_a_move_is_named_before_its_first_write() -> Outcome {
    let plain = [record("www.shop.test", "A", 300, &["203.0.113.7"])?];
    let fixture = Fixture::start(Capabilities { flattens_cnames: true, proxies: true, ..Capabilities::default() }, &plain)?;
    let Copies { source, destination } = &fixture.providers;
    source.put(STRANGER, &record(APEX, "CNAME", 300, &["shop.example.net."])?)?;
    source.put(STRANGER, &record("app.shop.test", "A", 300, &["203.0.113.8"])?.proxied()?)?;
    source.set_aliases(["api.shop.test. A".parse::<RecordKey>()?]);
    let unknown = record("old.shop.test", "TXT", 300, &["former"])?;
    destination.put(STRANGER, &unknown)?;
    fixture.hierarchy.delegate(&format!("{FORMER}\nshop 9 DS 12345 13 2 {}", "AB".repeat(32)))?;

    let (client, start) = fixture.begin(None).await?;
    let [zone, provider] = [source, destination].map(|provider| Arc::clone(provider) as Arc<dyn ZoneProvider>);
    let refused = ["shop.test. with a DS record in test. (TTL 9)", "api.shop.test. A, an alias of balancer.example.net.,", "app.shop.test. A", "shop.test. CNAME"].map(str::to_owned);
    let planned = ZoneClient::open(zone, APEX, Some("zone")).await?.with_resolver(fixture.resolver.clone()).move_refusals(&*provider).await?;
    assert_eq!(unmovable(DnsError::Unmovable { zone: APEX.to_owned(), reasons: planned })?, BTreeSet::from(refused.clone()), "known before the destination exists");
    let (signed, is_blocked, reason) = waiting(client.advance(&start).await?)?;
    assert_eq!((is_blocked, unmovable(reason)?), (true, refused.into_iter().chain(["old.shop.test. TXT".to_owned()]).collect()));
    assert_eq!(destination.contents(), values(from_ref(&unknown)));

    source.replace(&plain)?;
    source.set_aliases([]);
    destination.replace(&[])?;
    fixture.hierarchy.delegate(FORMER)?;
    let (unsigned, is_blocked, reason) = waiting(fixture.run(&client, signed).await?)?;
    assert_eq!((is_blocked, unmovable(reason)?), (false, BTreeSet::from(["DS".to_owned()])), "resolvers can hold the DS record for 9 more seconds");
    let forgotten = Move { signer: DelegationSigner::Expiring { until: Timestamp::now() }, ..unsigned };
    let (_, _, reason) = waiting(fixture.run(&client, forgotten).await?)?;
    assert_matches!(reason, DnsError::Undelegated { .. });
    fixture.assert_visited([203, 0, 113, 7]).await
}

#[tokio::test]
async fn a_destination_that_visitors_reach_early_gets_every_record_it_can_hold() -> Outcome {
    let plain = [address("203.0.113.7")?];
    let fixture = Fixture::start(Capabilities::default(), &plain)?;
    fixture.providers.source.set_aliases(["api.shop.test. A".parse::<RecordKey>()?]);
    fixture.hierarchy.delegate(NEXT)?;
    let (client, start) = fixture.begin(None).await?;
    let (_, is_blocked, reason) = waiting(fixture.run(&client, start).await?)?;
    assert_eq!((is_blocked, unmovable(reason)?), (true, BTreeSet::from(["api.shop.test. A, an alias of balancer.example.net.,".to_owned()])));
    assert_eq!(fixture.providers.destination.contents(), values(&plain));
    Ok(())
}

#[tokio::test]
async fn a_move_goes_on_without_a_zone_that_somebody_deleted() -> Outcome {
    let fixture = Fixture::start(Capabilities::default(), &[address("203.0.113.7")?])?;
    let Copies { source, destination } = &fixture.providers;
    let (client, start) = fixture.begin(None).await?;
    let (staged, ..) = waiting(fixture.run(&client, start).await?)?;
    source.set_deleted(true);
    let (staged, is_blocked, reason) = waiting(fixture.run(&client, staged).await?)?;
    assert_matches!(reason, DnsError::Missing { source, .. } if is_blocked && matches!(*source, DnsError::Undelegated { .. }), "the destination is complete, so a person can send visitors there");
    fixture.hierarchy.delegate(NEXT)?;
    let (draining, is_blocked, reason) = waiting(fixture.run(&client, staged).await?)?;
    assert_matches!(reason, DnsError::Missing { source, .. } if !is_blocked && matches!(*source, DnsError::Held { .. }));
    assert_matches!(fixture.run(&client, expired(&draining)?).await?, Progress::Left(_));

    source.set_deleted(false);
    destination.set_deleted(true);
    assert_eq!(client.advance(&draining).await.err().map(|error| error.kind()), Some(ErrorKind::NotFound));
    let silence = fixture.hierarchy.parent[1].impair(Symptom::Silence)?;
    let returning = client.withdraw(draining).await?.ok_or("the parent sends visitors to a zone that is gone, also while one of its servers is silent")?;
    silence.end()?;
    let (_, is_blocked, reason) = waiting(fixture.run(&client.reversed(), returning).await?)?;
    assert_matches!(reason, DnsError::Missing { source, .. } if is_blocked && matches!(*source, DnsError::Undelegated { .. }), "the source has every record");
    Ok(())
}

#[tokio::test]
async fn a_source_on_the_name_servers_of_its_parent_answers_until_it_is_deleted() -> Outcome {
    let hierarchy = Hierarchy::start(&Network::create()?, ["ns.destination.test"])?;
    let ([destination_server], parents) = (&hierarchy.servers, &hierarchy.parent);
    let provider = |servers: &[&str]| InMemoryProvider::new(APEX, Visibility::Public, servers, Capabilities::default());
    let providers = Copies { source: provider(&["a.nic.test", "b.nic.test"]), destination: provider(&["ns.destination.test"]) };
    providers.source.replace(&[address("203.0.113.7")?])?;
    parents.iter().try_for_each(|server| server.serve(APEX, &format!("@ NS a.nic.test.\n@ NS b.nic.test.\n{}", providers.source.zone_file())))?;
    hierarchy.delegate(NEXT)?;
    let serve = || destination_server.serve(APEX, &format!("@ NS ns.destination.test.\n{}", providers.destination.zone_file()));
    let (client, start) = begin(&providers, None, &hierarchy.resolver()?).await?;
    let (shadowed, is_blocked, reason) = waiting(run(&client, start, serve).await?)?;
    assert_matches!(reason, DnsError::Refused { subject, .. } if is_blocked && subject == APEX, "the parent zone names the destination, and its servers never say so");
    parents.iter().try_for_each(|server| server.forget(APEX))?;
    providers.source.set_deleted(true);
    let (draining, ..) = waiting(run(&client, shadowed, serve).await?)?;
    assert_matches!(draining.stage, Stage::Draining { until: Some(_), .. });
    Ok(())
}
