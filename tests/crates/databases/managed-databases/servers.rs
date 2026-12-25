use core::assert_matches;
use core::error::Error;
use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use rstest::rstest;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Holder, Recorded, Records, Resource, Supplier};
use zirbana_managed_databases::servers::{Capacity, Change, Engine, Request, Restore, Server, Source};

use crate::cloud::{Cloud, Service};

// --- [MODULES] -------------------------------------------------------------------------

mod cloud;

// --- [FIXTURES] ------------------------------------------------------------------------

const NAME: &str = "orders";

fn capacity(size: &str, nodes: NonZero<u32>, gibibytes: Option<u64>) -> Capacity { Capacity { size: size.to_owned(), nodes, storage_bytes: gibibytes.and_then(|count| NonZero::new(count << 30)) } }

const fn order<'input>(capacity: &'input Capacity, sources: &'input BTreeSet<Source>) -> Request<'input> {
    Request { name: NAME, engine: Engine::Postgres, version: Some("18"), capacity, network: None, sources, administrator: None, restore: None }
}

fn sources(service: Service) -> Result<BTreeSet<Source>, serde_json::Error> {
    BTreeSet::deserialize(match service {
        Service::Digitalocean => json!([{ "network": "203.0.113.7/32" }]),
        Service::Rds => json!([{ "securityGroup": "sg-1" }]),
    })
}

async fn placed(servers: &dyn Supplier<Server>, request: &Request<'_>, owner: Uuid) -> Result<Recorded, Box<dyn Error>> {
    if servers.made(request, owner).await?.is_none() {
        servers.create(request.clone(), owner).await?;
    }
    let found = servers.made(request, owner).await?.ok_or("the provider lists no server of the request")?;
    Ok(Recorded { identity: found.identity, owner: Some(owner) })
}

async fn opened(service: Service) -> Result<(Cloud, Box<dyn Supplier<Server>>, Recorded), Box<dyn Error>> {
    let (cloud, servers) = service.open().await?;
    let held = placed(&*servers, &order(&capacity("small", NonZero::<u32>::MIN, Some(40)), &sources(service)?), Uuid::new_v4()).await?;
    cloud.with(|holdings| holdings.writes.clear());
    Ok((cloud, servers, held))
}

fn admitted(cloud: &Cloud) -> Vec<String> { cloud.with(|holdings| holdings.named(NAME).map_or_default(|server| server.sources.iter().cloned().collect())) }

// --- [TESTS] ---------------------------------------------------------------------------

// --- [CREATION]

#[rstest]
#[tokio::test]
async fn an_order_whose_reply_was_lost_is_found_again_and_sent_once(#[values(Service::Digitalocean, Service::Rds)] service: Service) -> Result<(), Box<dyn Error>> {
    let ((cloud, servers), owner) = (service.open().await?, Uuid::new_v4());
    let (small, admits) = (capacity("small", NonZero::<u32>::MIN, Some(40)), sources(service)?);
    cloud.with(|holdings| holdings.loses_reply = true);
    assert_matches!(servers.create(order(&small, &admits), owner).await, Err(lost) if !lost.rejected(), "a lost reply leaves the outcome open");
    placed(&*servers, &order(&small, &admits), owner).await?;
    assert_eq!(cloud.with(|holdings| (holdings.writes.len(), holdings.servers.len())), (1, 2), "orders sent, and servers beside the one of another engine");

    let survey = servers.survey(&Records { requests: [owner].into(), ..Records::default() }, &[]).await;
    let holders = survey.resources.iter().map(|held| (held.found.observed.engine.clone(), held.holder.clone())).collect::<BTreeMap<_, _>>();
    assert_eq!(holders, BTreeMap::from([(Engine::Postgres, Holder::Project), (Engine::Other("mysql".to_owned()), Holder::Nobody)]), "{:?}", survey.failures);
    let observed = serde_json::to_value(&survey.resources.first().ok_or("nothing was surveyed")?.found.observed)?;
    assert!(Server::MANAGED.iter().all(|field| observed.get(field).is_some()), "{:?} of {observed}", Server::MANAGED);
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_restore_finds_its_cluster_by_the_id_it_was_recorded_under(#[values(false, true)] is_point_in_time: bool) -> Result<(), Box<dyn Error>> {
    const TAKEN: &str = "2026-12-01T06:30:00Z";
    let (cloud, servers, held) = opened(Service::Digitalocean).await?;
    let (small, admits, server) = (capacity("small", NonZero::<u32>::MIN, None), sources(Service::Digitalocean)?, held.identity.id.as_str());
    let origin = if is_point_in_time { Restore::Time { server, at: TAKEN.parse()? } } else { Restore::Backup { server, backup: TAKEN } };
    placed(&*servers, &Request { name: "restored", restore: Some(origin), ..order(&small, &admits) }, Uuid::new_v4()).await?;
    let restored = cloud.with(|holdings| holdings.named("restored").and_then(|instance| instance.restored.clone()));
    assert_eq!(restored, Some((NAME.to_owned(), TAKEN.to_owned())), "the provider asks for the name of the cluster");
    Ok(())
}

// --- [CHANGES]

#[rstest]
#[case::unstated(None, 40)]
#[case::less(Some(20), 40)]
#[case::more(Some(80), 80)]
#[tokio::test]
async fn a_resize_never_shrinks_storage(#[case] asked: Option<u64>, #[case] left: u64, #[values(Service::Digitalocean, Service::Rds)] service: Service) -> Result<(), Box<dyn Error>> {
    let (cloud, servers, held) = opened(service).await?;
    let larger = capacity("large", const { NonZero::new(2).unwrap() }, asked);
    for _ in 0..2 {
        servers.change(&held, &Change::Resize(&larger), Uuid::new_v4()).await?;
    }
    let reached = cloud.with(|holdings| holdings.named(NAME).map(|server| (server.size.clone(), server.nodes, server.storage_gib)));
    assert_eq!((reached, cloud.with(|holdings| holdings.writes.len())), (Some(("large".to_owned(), 2, left)), 1), "the server, and changes sent for two requests");
    Ok(())
}

#[rstest]
#[case::digitalocean(
    Service::Digitalocean,
    json!([{ "network": "10.0.0.0/16" }, { "network": "203.0.113.9/32" }, { "network": "2001:db8::9/128" }, { "machine": "163973392" }, { "tag": "web" }]),
    &["droplet:163973392", "ip_addr:10.0.0.0/16", "ip_addr:2001:db8::9", "ip_addr:203.0.113.9", "tag:web"]
)]
#[case::rds(Service::Rds, json!([{ "securityGroup": "sg-2" }, { "securityGroup": "sg-3" }]), &["sg-2", "sg-3"])]
#[tokio::test]
async fn stated_sources_replace_every_other_one(#[case] service: Service, #[case] asked: Value, #[case] wire: &[&str]) -> Result<(), Box<dyn Error>> {
    let (cloud, servers, held) = opened(service).await?;
    let (asked, former) = (BTreeSet::<Source>::deserialize(asked)?, admitted(&cloud));
    for _ in 0..2 {
        servers.change(&held, &Change::Admit(&asked), Uuid::new_v4()).await?;
    }
    assert_eq!((admitted(&cloud), cloud.with(|holdings| holdings.writes.len())), (wire.iter().map(|&rule| rule.to_owned()).collect(), 1), "sources, and changes sent for two requests");
    servers.change(&held, &Change::Admit(&sources(service)?), Uuid::new_v4()).await?;
    assert_eq!(admitted(&cloud), former, "sources after the former set returned");
    Ok(())
}

#[rstest]
#[case::nothing_on_digitalocean(Service::Digitalocean, json!([]))]
#[case::nothing_on_rds(Service::Rds, json!([]))]
#[case::group_on_digitalocean(Service::Digitalocean, json!([{ "securityGroup": "sg-1" }]))]
#[case::network_on_rds(Service::Rds, json!([{ "network": "10.0.0.0/16" }]))]
#[tokio::test]
async fn sources_a_provider_cannot_apply_are_refused_unsent(#[case] service: Service, #[case] asked: Value) -> Result<(), Box<dyn Error>> {
    let (cloud, servers, held) = opened(service).await?;
    let asked = BTreeSet::<Source>::deserialize(asked)?;
    let refusal = servers.change(&held, &Change::Admit(&asked), Uuid::new_v4()).await.err().and_then(|refused| refused.refusal());
    assert_eq!((refusal.is_some(), cloud.with(|holdings| holdings.writes.clone())), (true, Vec::new()), "a refusal, and changes sent");
    Ok(())
}

// --- [REMOVAL]

#[rstest]
#[case::digitalocean(Service::Digitalocean, 0)]
#[case::rds(Service::Rds, 1)]
#[tokio::test]
async fn a_repeated_removal_is_sent_once_and_leaves_at_most_one_final_backup(#[case] service: Service, #[case] backups: usize) -> Result<(), Box<dyn Error>> {
    let ((cloud, servers, held), request) = (opened(service).await?, Uuid::new_v4());
    cloud.with(|holdings| holdings.loses_reply = true);
    assert_matches!(servers.remove(&held, request).await, Err(lost) if !lost.rejected(), "a lost reply leaves the outcome open");
    servers.remove(&held, request).await?;
    cloud.with(|holdings| holdings.servers.retain(|_, server| server.state != Some("deleting")));
    servers.remove(&held, request).await?;
    let left = cloud.with(|holdings| (holdings.writes.len(), holdings.final_backups.len(), holdings.servers.values().map(|server| server.name.clone()).collect::<Vec<_>>()));
    assert_eq!(left, (1, backups, vec!["beside".to_owned()]), "removals sent, final backups and servers left");
    Ok(())
}

#[rstest]
#[tokio::test]
async fn a_server_that_can_take_no_final_snapshot_leaves_its_automated_backups(
    #[values("creating", "failed", "incompatible-network", "incompatible-restore", "insufficient-capacity", "restore-error", "upgrade-failed")] state: &'static str,
) -> Result<(), Box<dyn Error>> {
    let (cloud, servers, held) = opened(Service::Rds).await?;
    cloud.with(|holdings| holdings.named(NAME).map(|server| server.state = Some(state))).ok_or("the server is gone")?;
    servers.remove(&held, Uuid::new_v4()).await?;
    let left = cloud.with(|holdings| (holdings.named(NAME).and_then(|server| server.state), holdings.final_backups.len(), holdings.automated_backups.contains(NAME)));
    assert_eq!(left, (Some("deleting"), 0, true), "a server that was {state}: its state, final snapshots and automated backups");
    Ok(())
}

#[tokio::test]
async fn a_replica_leaves_without_a_final_snapshot() -> Result<(), Box<dyn Error>> {
    let (cloud, servers, held) = opened(Service::Rds).await?;
    cloud.with(|holdings| holdings.named(NAME).map(|server| server.is_replica = true)).ok_or("the server is gone")?;
    servers.remove(&held, Uuid::new_v4()).await?;
    assert_eq!(cloud.with(|holdings| (holdings.named(NAME).and_then(|server| server.state), holdings.final_backups.len())), (Some("deleting"), 0));
    Ok(())
}
