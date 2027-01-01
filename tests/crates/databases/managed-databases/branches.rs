use core::assert_matches;
use std::collections::BTreeSet;
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana_accounts::{ObjectReference, Provider, Refusal, Status, Supplier};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, bought, census, converges};
use zirbana_managed_databases::copies::CopyOrder;
use zirbana_managed_databases::servers::{Change, CopyMethod, Origin, Point, Request, Route, Server, Source, SourceChange};
use zirbana_managed_databases::{ServerClient, Transport, Trust};

use crate::suppliers::{EMPTY, LIMIT, OWNER, REMOVAL, adopted, capacity, opened, order, projects, range, served, stocked, supplied};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn held(servers: &dyn Supplier<Server>, origin: Origin<'_>, expires_at: Option<Timestamp>) -> Outcome<ObjectReference> {
    let (owner, size) = (Uuid::new_v4(), capacity("0.25-2", None, None));
    let server = bought(servers, Request { expires_at, ..order("orders", origin, &size) }, owner).await?;
    Ok(ObjectReference::new::<Server>(server.identity, Some(owner)))
}

const fn beside(source: &ObjectReference) -> Origin<'_> { Origin::Restored { server: source.identity.id.as_str(), point: &Point::Latest } }
fn in_hours(count: i64) -> Timestamp { Timestamp::now() + SignedDuration::from_hours(count) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_server_stays_while_branches_share_its_data() -> Outcome {
    supplied(Provider::Neon, async |internet, _, servers| {
        let (before, root) = (census(servers).await?, held(servers, EMPTY, None).await?);
        let archive = held(servers, beside(&root), None).await?;
        let checkout = held(servers, beside(&archive), None).await?;
        assert_eq!(servers.require(&checkout).await?.observed.parent.as_deref(), Some(archive.identity.id.as_str()), "server that a branch shares its storage with");
        internet.written();
        for shared in [&root, &archive] {
            let refused = servers.remove(shared, REMOVAL, LIMIT).await.err().and_then(|error| error.refusal());
            assert_matches!((refused, internet.written()), (Some(Refusal::State(_)), 0), "the branch of {} would lose its data", shared.identity.id);
        }
        for server in [&checkout, &archive, &root] {
            servers.remove(server, REMOVAL, LIMIT).await?;
        }
        assert_eq!(census(servers).await?, before, "servers left once each branch went before its parent");
        Ok(())
    })
}

#[test]
fn a_branch_has_an_administrator_and_an_end_of_its_own() -> Outcome {
    supplied(Provider::Neon, async |_, service, servers| {
        let (source, before) = (stocked(service).await?, census(servers).await?);
        let ending = CopyOrder::prepare(&source, Point::Latest, Some(in_hours(31 * 24))).await?.expires_at;
        assert!(ending.is_some_and(|end| end <= in_hours(30 * 24)), "a branch ends within 30 days, {ending:?}");
        let lasting = CopyOrder::prepare(&source, Point::Latest, None).await?;
        assert_eq!((lasting.copying.method, &lasting.sources), (CopyMethod::Branch, &None), "a branch leaves the allowed addresses to its project");
        let branch = opened(service, &bought(servers, lasting.request("archive"), OWNER).await?, Some(OWNER)).await?;
        let administrator = branch.administrator(Route::Public).await?;
        assert_eq!((administrator.login.user.as_str(), administrator.database.as_str(), administrator.transport), ("neondb_owner", "neondb", Transport::Tls(Trust::Public)));
        let (host, pooler) = (administrator.endpoint.host.to_string(), branch.server.observed.pooler(Route::Public).ok_or("the branch pools no login")?);
        let (compute, domain) = host.split_once('.').ok_or("the host has no domain")?;
        assert_eq!(pooler.host.to_string(), format!("{compute}-pooler.{domain}"), "a session goes to the one host and a pooled login to the other");
        let found = ServerClient::find(Arc::clone(service), &pooler.host.to_string()).await?.map(|found| found.reference.identity);
        assert_eq!(found.as_ref(), Some(&branch.reference.identity), "the server behind its pooled host");
        lasting.discard(servers, &branch.reference, REMOVAL, LIMIT).await?;
        assert_eq!(census(servers).await?, before, "servers left once a branch without an end was discarded");
        Ok(())
    })
}

#[test]
fn a_copy_with_an_end_leaves_the_allowed_addresses_of_its_project_alone() -> Outcome {
    supplied(Provider::Neon, async |internet, _, servers| {
        let (source, office) = (held(servers, EMPTY, None).await?, BTreeSet::from([range("203.0.113.0/24")]));
        let [lasting, branch] = [held(servers, beside(&source), None).await?, held(servers, beside(&source), Some(in_hours(1))).await?];
        internet.written();
        let change = Change { sources: Some(SourceChange::Replace(&office)), ..Change::default() };
        let refused = servers.change(&branch, &change, REMOVAL, LIMIT).await.err().and_then(|error| error.refusal());
        assert_matches!((refused, internet.written()), (Some(Refusal::Unsupported(_)), 0));
        assert_eq!(servers.require(&source).await?.observed.sources, Some(BTreeSet::from([Source::EVERYONE])), "addresses that reach the source");
        let changed = servers.change(&lasting, &change, REMOVAL, LIMIT).await?.observed.sources;
        assert_eq!(changed, Some(office.clone()), "a server without an end, which can have taken the place of its source");
        Ok(())
    })
}

#[test]
fn read_replicas_come_go_and_change_their_size_with_the_server() -> Outcome {
    let shelf = Arc::new(Shelf::neon(projects));
    served(Provider::Neon, Arc::clone(&shelf), async |internet, service, servers| {
        let larger = capacity("1-4", Some(3), None);
        let resize = async |held: &ObjectReference| Ok(servers.change(held, &Change { capacity: Some(larger.clone()), ..Change::default() }, REMOVAL, LIMIT).await.map(drop)?);
        let most = |objects: &mut Objects| objects.rows("projects/old-sea-7/endpoints").map(|(_, compute)| compute["autoscaling_limit_max_cu"].as_f64()).collect::<Vec<_>>();
        let reached = async |_: &ObjectReference| {
            let sizes = shelf.change(most);
            assert_eq!(sizes, [Some(4.0); 3], "most compute units of the server, of the replica it had and of the one it gets");
            Ok(sizes)
        };
        converges(internet, async || adopted(service).await, resize, reached).await?;
        let (_, ordered) = servers.order(&order("orders", EMPTY, &larger), OWNER, None, LIMIT).await?;
        assert_eq!(ordered.observed.capacity.and_then(|capacity| capacity.nodes), larger.nodes, "a new server with two read replicas");
        Ok(())
    })
}

#[test]
fn a_password_neon_does_not_keep_is_drawn_again_for_a_server_of_ours_alone() -> Outcome {
    supplied(Provider::Neon, async |internet, service, _| {
        let foreign = stocked(service).await?;
        internet.written();
        let refused = foreign.administrator(Route::Public).await.err().map(|error| error.status());
        assert_eq!((refused, internet.written()), (Some(Status::Unsupported), 0), "a login must not end the sessions of others");
        let ours = ServerClient::open(Arc::clone(service), &adopted(service).await?).await?.ok_or("the adopted server is missing")?;
        internet.written();
        let administrator = ours.administrator(Route::Public).await?;
        assert_eq!((administrator.login.user.as_str(), internet.written()), ("neondb_owner", 1));
        Ok(())
    })
}
