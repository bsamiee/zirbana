use core::net::{IpAddr, Ipv4Addr};
use core::{assert_matches, iter, slice::from_ref, time::Duration};
use std::io::{self, ErrorKind};
use std::{collections::BTreeSet, sync::Arc};

use hickory_resolver::proto::rr::Name;
use itertools::Itertools;
use jiff::Timestamp;
use zirbana_accounts_tests::Outcome;
use zirbana_dns::capabilities::{Capabilities, Unsupported};
use zirbana_dns::moves::{Copies, DelegationSigner, Move, MoveClient, Stage};
use zirbana_dns::records::{RecordSet, Ttl};
use zirbana_dns::{DnsError, Progress, ZoneProvider, zones::Visibility};
use zirbana_dns_tests::{Hierarchy, Symptom};
use zirbana_docker_tests::Network;

use crate::moves::Moving;
use crate::publications::{InMemoryProvider, SETS, STRANGER, record, restored, values};

// --- [VALUES] --------------------------------------------------------------------------

const APEX: &str = "shop.test";
const FORMER: &str = "shop 900 NS ns.source.test.";
const NEXT: &str = "shop 900 NS ns.destination.test.";

// --- [TYPES] ---------------------------------------------------------------------------

struct Visited {
    hierarchy: Arc<Hierarchy<2>>,
    moving: Moving,
}

impl Visited {
    async fn start(servers: &[&str], capabilities: Capabilities, records: &[RecordSet]) -> Outcome<Self> {
        let hierarchy = Arc::new(Hierarchy::start(&Network::create()?, ["ns.source.test", "ns.destination.test"])?);
        let zone = |servers: &[&str], capabilities| InMemoryProvider::for_zone(APEX, Visibility::Public, servers, capabilities);
        let source = zone(servers, capabilities);
        source.replace(records)?;
        let moving = Moving::between(source, zone(&["ns.destination.test"], SETS)).await?;
        let client = moving.client.clone().with_resolver(hierarchy.resolver()?);
        let visited = Self { hierarchy, moving: Moving { client, ..moving } };
        visited.hierarchy.delegate(FORMER)?;
        visited.serve()?;
        Ok(visited)
    }

    fn serve(&self) -> io::Result<()> {
        let (Hierarchy { parent, servers, .. }, Copies { source, destination }) = (&*self.hierarchy, &self.moving.providers);
        [source, destination].into_iter().filter_map(|provider| Some((&provider.zone.observed.name_servers, provider.zone_file()?))).try_for_each(|(names, records)| {
            let zone = names.iter().map(|name| format!("@ NS {name}.")).chain([records]).join("\n");
            iter::chain(parent, servers).filter(|server| names.contains(&server.host)).try_for_each(|server| server.serve(APEX, &zone))
        })
    }

    async fn turn(&mut self) -> Outcome<Progress> {
        const LOOKS: usize = 12;
        for _ in 0..LOOKS {
            self.serve()?;
            let (next, progress) = self.moving.client.advance(restored(&self.moving.current)?).await?;
            self.moving.current = next;
            if !matches!(progress, Progress::Stage | Progress::Wait { reason: DnsError::Unconfirmed { .. }, .. }) {
                self.serve()?;
                return Ok(progress);
            }
        }
        Err(format!("the move goes on without an end: {:?}", self.moving.current).into())
    }

    async fn withdraw(&mut self) -> Result<(), DnsError> {
        self.moving.current = self.moving.client.withdraw(self.moving.current.clone()).await?;
        Ok(())
    }

    fn expire(&mut self) -> Outcome {
        let stage = &mut self.moving.current.stage;
        let Stage::Draining { until: Some(_) } = stage else { return Err(format!("nothing expires in {stage:?}").into()) };
        *stage = Stage::Draining { until: Some(Timestamp::now()) };
        Ok(())
    }

    async fn assert_visited(&self, address: [u8; 4]) -> Outcome {
        let answer = self.hierarchy.resolver()?.lookup_ip(Name::from_ascii("www.shop.test.")?).await?;
        assert_eq!(answer.iter().collect_vec(), [IpAddr::from(Ipv4Addr::from(address))], "a visitor gets the present address");
        let Copies { source, destination } = &self.moving.providers;
        assert_eq!(source.contents(), destination.contents(), "both copies hold the same");
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn obstacles(progress: Progress) -> Outcome<(bool, BTreeSet<String>)> {
    let Progress::Wait { is_blocked, reason: DnsError::Unmovable { reasons, .. }, .. } = progress else { return Err(format!("the move names no obstacle: {progress:?}").into()) };
    Ok((is_blocked, subjects(reasons)?))
}

fn subjects(reasons: Vec<DnsError>) -> Result<BTreeSet<String>, DnsError> {
    let subject = |reason: DnsError| match reason {
        DnsError::Diverged { key, .. } | DnsError::Unsupported { key, reason: Unsupported::ApexCname | Unsupported::Proxy, .. } => Ok(key.to_string()),
        DnsError::Refused { subject, .. } => Ok(subject),
        DnsError::Held { kind, .. } => Ok(kind.to_string()),
        other => Err(other),
    };
    reasons.into_iter().map(subject).collect()
}

// --- [FIXTURES] ------------------------------------------------------------------------

fn address(text: &str) -> Result<RecordSet, DnsError> { record("www.shop.test", "A", 300, &[text]) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [STAGES]

#[tokio::test]
async fn a_zone_moves_while_it_serves_and_loses_no_edit_of_others() -> Outcome {
    let records = [
        record("team.shop.test", "NS", 300, &["ns.team.shop.test."])?,
        record("ns.team.shop.test", "A", 300, &["203.0.113.50"])?,
        record("mail.shop.test", "TXT", 300, &["first"])?,
        record("*.any.shop.test", "A", 600, &["203.0.113.7"])?,
        address("203.0.113.7")?,
    ];
    let mut visited = Visited::start(&["ns.source.test"], SETS, &records).await?;
    let (Copies { source, destination }, hierarchy) = (visited.moving.providers.clone(), Arc::clone(&visited.hierarchy));
    let [_, second_parent] = &hierarchy.parent;

    let entered = BTreeSet::from(["ns.destination.test".to_owned()]);
    assert_matches!(visited.turn().await?, Progress::Wait { is_blocked: true, reason: DnsError::Undelegated { servers, .. }, .. } if servers == entered, "a person enters the servers");
    let staged = (visited.moving.current.stage, visited.moving.current.lifetime);
    assert_eq!(staged, (Stage::Delegating, Duration::from_mins(20)), "900 seconds of the parent, and 300 of the zone for whoever asked it last");
    visited.assert_visited([203, 0, 113, 7]).await?;

    source.put(STRANGER, &address("203.0.113.8")?)?;
    visited.turn().await?;
    visited.assert_visited([203, 0, 113, 8]).await?;

    let unseen = record("mail.shop.test", "TXT", 300, &["unseen"])?;
    destination.put(STRANGER, &unseen)?;
    assert_eq!(obstacles(visited.turn().await?)?, (true, BTreeSet::from(["mail.shop.test. TXT".to_owned()])), "an edit where nobody goes yet waits for a person");
    source.put(STRANGER, &unseen)?;

    source.put(STRANGER, &address("203.0.113.10")?)?;
    let lag = second_parent.impair(Symptom::Lag)?;
    hierarchy.delegate(NEXT)?;
    assert_matches!(visited.turn().await?, Progress::Wait { is_blocked: false, reason: DnsError::Undelegated { .. }, .. }, "one server of the parent still names the source");
    assert_eq!(visited.moving.current.stage, Stage::Draining { until: None });
    visited.assert_visited([203, 0, 113, 10]).await?;
    destination.put(STRANGER, &address("203.0.113.9")?)?;
    visited.turn().await?;
    visited.assert_visited([203, 0, 113, 9]).await?;

    lag.end()?;
    let earliest = Timestamp::now() + Duration::from_mins(20);
    let progress = visited.turn().await?;
    assert_matches!(
        (visited.moving.current.stage, progress),
        (Stage::Draining { until: Some(until) }, Progress::Wait { is_blocked: false, reason: DnsError::Held { until: stated, .. }, .. }) if until == stated && until >= earliest
    );

    let silence = second_parent.impair(Symptom::Silence)?;
    visited.expire()?;
    assert_matches!(visited.turn().await?, Progress::Wait { reason: DnsError::Undelegated { .. }, .. }, "a silent server ends no move");
    assert_matches!(visited.moving.current.stage, Stage::Draining { until: Some(_) }, "its time starts anew only once a server names the source");
    silence.end()?;

    let held = destination.contents();
    source.replace(from_ref(&record("late.shop.test", "TXT", 300, &["kept"])?))?;
    visited.expire()?;
    assert_eq!(obstacles(visited.turn().await?)?, (true, BTreeSet::from(["late.shop.test. TXT".to_owned()])), "leaving would lose a record that stands at the source alone");
    source.replace(&[])?;
    visited.expire()?;
    assert_matches!(visited.turn().await?, Progress::Done);
    assert_eq!(destination.contents(), held, "nothing of the emptied source reaches visitors");
    Ok(())
}

#[tokio::test]
async fn a_source_emptied_once_the_parent_names_the_destination_takes_nothing_from_visitors() -> Outcome {
    let mut visited = Visited::start(&["ns.source.test"], SETS, &[address("203.0.113.7")?, record("mail.shop.test", "TXT", 300, &["first"])?]).await?;
    let Copies { source, destination } = visited.moving.providers.clone();
    visited.turn().await?;
    let held = destination.contents();
    visited.hierarchy.delegate(NEXT)?;
    source.replace(&[address("203.0.113.7")?])?;
    visited.turn().await?;
    source.replace(&[])?;
    let (is_blocked, named) = obstacles(visited.turn().await?)?;
    assert_eq!((is_blocked, named.len()), (true, 2), "both records are named");
    assert_eq!(destination.contents(), held, "both records stand");
    visited.expire()?;
    assert_matches!(visited.turn().await?, Progress::Done);
    assert_eq!(destination.contents(), held);
    Ok(())
}

#[tokio::test]
async fn a_zone_of_the_team_delegates_by_itself_and_a_move_turns_back() -> Outcome {
    let mut visited = Visited::start(&["ns.source.test"], SETS, &[address("203.0.113.7")?, record("old.shop.test", "TXT", 300, &["former"])?]).await?;
    let (Copies { source, destination }, hierarchy) = (visited.moving.providers.clone(), Arc::clone(&visited.hierarchy));
    let parent = InMemoryProvider::for_zone("test", Visibility::Public, &["a.nic.test", "b.nic.test"], SETS);
    let [former, next] = ["ns.source.test.", "ns.destination.test."].try_map(|server| record(APEX, "NS", 60, &[server]))?;
    parent.replace(from_ref(&former))?;
    let delegate = || hierarchy.delegate(&parent.zone_file().unwrap_or_default());
    delegate()?;
    let (accounts, resolver) = (visited.moving.providers.clone().map(|provider| provider as Arc<dyn ZoneProvider>), hierarchy.resolver()?);
    let client = MoveClient::new(accounts, Some(parent.client().await?.with_resolver(resolver.clone())))?.with_resolver(resolver);
    let start = visited.moving.current.clone();
    assert_eq!(client.withdraw(start.clone()).await?.stage, Stage::Left, "a move nobody was sent along is over");

    visited.moving.client = client.clone();
    assert_matches!(visited.turn().await?, Progress::Wait { is_blocked: false, .. }, "no person has to act");
    assert_eq!(parent.contents(), values([&next]));
    visited.withdraw().await?;
    assert_ne!(visited.moving.current.stage, Stage::Left, "the parent zone holds the new delegation, also while its servers lag");
    visited.turn().await?;
    assert_eq!(parent.contents(), values([&former]));
    visited.turn().await?;
    assert_matches!(visited.moving.current.stage, Stage::Draining { until: Some(_) }, "the servers of the parent never named another copy");

    visited.moving = Moving { client, current: start, ..visited.moving };
    visited.turn().await?;
    delegate()?;
    visited.turn().await?;
    assert_matches!(visited.moving.current.stage, Stage::Draining { until: Some(_) });
    let kept = address("203.0.113.9")?;
    destination.replace(from_ref(&kept))?;
    visited.withdraw().await?;
    assert_ne!(visited.moving.current.stage, Stage::Left, "visitors reach the destination");
    visited.turn().await?;
    assert_eq!(source.contents(), values([&kept]), "what visitors lost at the destination does not come back with the source");
    visited.assert_visited([203, 0, 113, 9]).await?;
    assert_eq!(parent.contents(), values([&former]));
    delegate()?;
    visited.turn().await?;
    visited.expire()?;
    assert_matches!(visited.turn().await?, Progress::Done);
    visited.assert_visited([203, 0, 113, 9]).await
}

// --- [OBSTACLES]

#[tokio::test]
async fn everything_that_stands_against_a_move_is_named_before_its_first_write() -> Outcome {
    let plain = [address("203.0.113.7")?];
    let mut visited = Visited::start(&["ns.source.test"], Capabilities { flattens_cnames: true, proxies: true, ..SETS }, &plain).await?;
    let (Copies { source, destination }, hierarchy) = (visited.moving.providers.clone(), Arc::clone(&visited.hierarchy));
    source.put(STRANGER, &record(APEX, "CNAME", 300, &["shop.example.net."])?)?;
    source.put(STRANGER, &RecordSet::parse("app.shop.test", "A", Ttl::Proxied, ["203.0.113.8"])?)?;
    source.put_alias("api.shop.test. A")?;
    let unknown = record("old.shop.test", "TXT", 300, &["former"])?;
    destination.put(STRANGER, &unknown)?;
    hierarchy.delegate(&format!("{FORMER}\nshop 9 DS 12345 13 2 {}", "AB".repeat(32)))?;

    let refused = ["shop.test. with a DS record in test. (TTL 9)", "api.shop.test. A, an alias of balancer.example.net.,", "app.shop.test. A", "shop.test. CNAME"].map(str::to_owned);
    let planned = source.client().await?.with_resolver(hierarchy.resolver()?).move_refusals(&*destination).await?;
    assert_eq!(subjects(planned)?, BTreeSet::from(refused.clone()), "known before the destination exists");
    let (signed, progress) = visited.moving.client.advance(visited.moving.current.clone()).await?;
    assert_eq!(obstacles(progress)?, (true, refused.into_iter().chain(["old.shop.test. TXT".to_owned()]).collect()));
    assert_eq!(destination.contents(), values([&unknown]));

    visited.moving.current = signed;
    source.replace(&plain)?;
    destination.replace(&[])?;
    hierarchy.delegate(FORMER)?;
    assert_eq!(obstacles(visited.turn().await?)?, (false, BTreeSet::from(["DS".to_owned()])), "resolvers can hold the DS record for 9 more seconds");
    visited.moving.current.signer = DelegationSigner::Expiring { until: Timestamp::now() };
    assert_matches!(visited.turn().await?, Progress::Wait { reason: DnsError::Undelegated { .. }, .. });
    visited.assert_visited([203, 0, 113, 7]).await
}

#[tokio::test]
async fn a_destination_that_visitors_reach_early_gets_every_record_it_can_hold() -> Outcome {
    let plain = [address("203.0.113.7")?];
    let mut visited = Visited::start(&["ns.source.test"], SETS, &plain).await?;
    let Copies { source, destination } = visited.moving.providers.clone();
    source.put_alias("api.shop.test. A")?;
    visited.hierarchy.delegate(NEXT)?;
    assert_eq!(obstacles(visited.turn().await?)?, (true, BTreeSet::from(["api.shop.test. A, an alias of balancer.example.net.,".to_owned()])));
    assert_eq!(destination.contents(), values(&plain));
    Ok(())
}

#[tokio::test]
async fn a_move_goes_on_without_a_zone_that_somebody_deleted() -> Outcome {
    let mut visited = Visited::start(&["ns.source.test"], SETS, &[address("203.0.113.7")?]).await?;
    let (Copies { source, destination }, hierarchy) = (visited.moving.providers.clone(), Arc::clone(&visited.hierarchy));
    visited.turn().await?;
    source.set_deleted(true);
    let progress = visited.turn().await?;
    assert_matches!(
        progress,
        Progress::Wait { is_blocked: true, reason: DnsError::Missing { source, .. }, .. } if matches!(*source, DnsError::Undelegated { .. }),
        "the destination is complete, so a person can send visitors there"
    );
    hierarchy.delegate(NEXT)?;
    let progress = visited.turn().await?;
    assert_matches!(progress, Progress::Wait { is_blocked: false, reason: DnsError::Missing { source, .. }, .. } if matches!(*source, DnsError::Held { .. }));
    let draining = visited.moving.current.clone();
    visited.expire()?;
    let left = visited.moving.client.lead(visited.moving.current.clone(), Duration::ZERO, async |_: &Move, _: &Progress| Ok::<_, DnsError>(())).await?;
    assert_eq!(left.stage, Stage::Left);

    source.set_deleted(false);
    destination.set_deleted(true);
    assert_eq!(visited.moving.client.advance(draining.clone()).await.err().map(|error| error.kind()), Some(ErrorKind::NotFound));
    let silence = hierarchy.parent[1].impair(Symptom::Silence)?;
    visited.moving.current = draining;
    visited.withdraw().await?;
    assert_ne!(visited.moving.current.stage, Stage::Left, "the parent sends visitors to a zone that is gone, also while one of its servers is silent");
    silence.end()?;
    let progress = visited.turn().await?;
    assert_matches!(progress, Progress::Wait { is_blocked: true, reason: DnsError::Missing { source, .. }, .. } if matches!(*source, DnsError::Undelegated { .. }), "the source has every record");
    Ok(())
}

#[tokio::test]
async fn a_source_on_the_name_servers_of_its_parent_answers_until_it_is_deleted() -> Outcome {
    let mut visited = Visited::start(&["a.nic.test", "b.nic.test"], SETS, &[address("203.0.113.7")?]).await?;
    visited.hierarchy.delegate(NEXT)?;
    let progress = visited.turn().await?;
    assert_matches!(
        progress,
        Progress::Wait { is_blocked: true, reason: DnsError::Refused { subject, .. }, .. } if subject == APEX,
        "the parent zone names the destination, and its servers never say so"
    );
    assert_eq!(visited.moving.current.stage, Stage::Delegating, "the destination is complete");
    visited.hierarchy.parent.iter().try_for_each(|server| server.forget(APEX))?;
    visited.moving.providers.source.set_deleted(true);
    visited.turn().await?;
    assert_matches!(visited.moving.current.stage, Stage::Draining { until: Some(_) });
    Ok(())
}
