use core::assert_matches;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::sync::Arc;

use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use uuid::Uuid;
use zirbana_accounts::{Lookup, ObjectReference, Provider, Refusal, Status, Supplier};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, bought, census, converges, keeps_the_contract, online};
use zirbana_managed_databases::copies::{Copied, CopyOrder};
use zirbana_managed_databases::pools::Pooler;
use zirbana_managed_databases::servers::{Capacity, Change, CopyMethod, Origin, Point, Request, Route, Server, Source, SourceChange, SuspendTimeout};
use zirbana_managed_databases::{ServerClient, Trust};

use crate::copies::completed;
use crate::scenarios::{EMPTY, EVERYONE, LIMIT, NOBODY, OWNER, REMOVAL, capacity, opened, order, projects, range, service, supplied};

// --- [FIXTURES] ------------------------------------------------------------------------

async fn first(servers: &dyn Supplier<Server>) -> Outcome<ObjectReference> {
    let owner = Uuid::new_v4();
    let server = bought(servers, order("orders", EMPTY, &capacity("0.25-2", None, None)), owner).await?;
    Ok(servers.record(&server, Some(owner)).await?)
}

async fn branch(servers: &dyn Supplier<Server>, parent: &ObjectReference, expires_at: Option<Timestamp>) -> Outcome<ObjectReference> {
    let (owner, size) = (Uuid::new_v4(), capacity("0.25-2", None, None));
    let request = Request { expires_at, ..order("branch", Origin::Restored { server: &parent.identity.id, point: &Point::Latest }, &size) };
    let server = bought(servers, request, owner).await?;
    assert_eq!(server.observed.parent.as_deref(), Some(parent.identity.id.as_str()), "server that a branch shares its storage with");
    Ok(servers.record(&server, Some(owner)).await?)
}

fn in_an_hour() -> Timestamp { Timestamp::now() + SignedDuration::from_hours(1) }

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn neon_keeps_the_contract() -> Outcome {
    supplied(Provider::Neon, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        keeps_the_contract::<Server, _>(internet, servers, async || Ok(capacity("0.25-2", None, None)), |size| order("orders", EMPTY, size)).await?;
        let parent = async || Ok((first(servers).await?.identity.id, Point::Time("2026-12-29T00:00:00Z".parse()?), capacity("0.25-2", None, None)));
        keeps_the_contract::<Server, _>(internet, servers, parent, |(server, point, size)| order("copy", Origin::Restored { server, point }, size)).await
    })
}

#[test]
fn a_server_stays_while_branches_share_its_data() -> Outcome {
    supplied(Provider::Neon, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let (before, root) = (census(servers).await?, first(servers).await?);
        let archive = branch(servers, &root, None).await?;
        let checkout = branch(servers, &archive, None).await?;
        internet.written();
        for shared in [&root, &archive] {
            let refused = servers.remove(shared, REMOVAL).await.err().and_then(|error| error.refusal());
            assert_matches!(refused, Some(Refusal::State(_)), "{} has a branch", shared.identity.id);
        }
        assert_eq!(internet.written(), 0, "removals sent while a branch shares the data");
        for server in [&checkout, &archive, &root] {
            servers.remove(server, REMOVAL).await?;
        }
        assert_eq!(census(servers).await?, before, "servers left once each branch went before its parent");
        Ok(())
    })
}

#[test]
fn a_branch_has_an_administrator_and_an_end_of_its_own() -> Outcome {
    supplied(Provider::Neon, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let source = opened(&service, &servers.require(&first(servers).await?).await?, None).await?;
        let (present, expires_at) = (CopyOrder::prepare(&source, Point::Latest).await?, in_an_hour());
        assert_eq!((present.copying.method, &present.sources), (CopyMethod::Branch, &None), "a branch leaves the allowed addresses to its project");
        let too_long = present.clone().temporary(&*service, expires_at + SignedDuration::from_hours(30 * 24)).err().and_then(|error| error.refusal());
        assert_matches!(too_long, Some(Refusal::Unsupported(_)), "a branch ends within 30 days");
        let (ending, before) = (present.clone().temporary(&*service, expires_at)?, census(servers).await?);
        let copy = opened(&service, &bought(servers, ending.request("checkout"), OWNER).await?, Some(OWNER)).await?;
        let Copied { client, administrator, .. } = completed(internet, &ending, &copy, None).await?;
        assert_eq!(client.server.observed.expires_at.map(Timestamp::as_second), Some(expires_at.as_second()));
        assert_eq!((administrator.login.user.as_str(), administrator.database.as_str(), administrator.trust), ("neondb_owner", "neondb", Trust::PublicRoots));
        let (host, pooler) = (administrator.endpoint.host.to_string(), client.pooler(Route::Public));
        let Pooler::Endpoint(pooled) = pooler else { return Err(format!("{pooler:?} pools no login of a branch").into()) };
        let (compute, domain) = host.split_once('.').ok_or("the host has no domain")?;
        assert_eq!(pooled.host.to_string(), format!("{compute}-pooler.{domain}"), "a session goes to the one host and a pooled login to the other");
        let found = ServerClient::find(Arc::clone(&service), &pooled.host.to_string()).await?.map(|found| found.reference.identity);
        assert_eq!(found.as_ref(), Some(&client.reference.identity), "the server behind its pooled host");
        bought(servers, present.request("archive"), REMOVAL).await?;
        for (order, name, holder) in [(&ending, "checkout", OWNER), (&present, "archive", REMOVAL)] {
            order.discard(servers, name, holder, REMOVAL, LIMIT).await?;
        }
        assert_eq!(census(servers).await?, before, "servers left once the branch with an end and the one without were discarded");
        Ok(())
    })
}

#[test]
fn neon_reaches_the_size_idle_time_and_addresses_of_a_change() -> Outcome {
    supplied(Provider::Neon, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let wanted = Capacity { suspend_timeout: Some(SuspendTimeout::After(SignedDuration::from_mins(10))), ..capacity("1-4", None, None) };
        let sources = BTreeSet::from([range("203.0.113.9"), range("198.51.100.0/24"), range("192.0.2.1-192.0.2.9")]);
        let change = Change { capacity: Some(&wanted), sources: Some(SourceChange::Replace(&sources)), .. };
        let settle = async |server: &ObjectReference| Ok(servers.settle(server, &change, REMOVAL, LIMIT).await.map(drop)?);
        let reached = async |reference: &ObjectReference| {
            let server = servers.require(reference).await?.observed;
            assert_eq!((server.capacity, server.sources.as_ref()), (Some(Capacity { nodes: NonZero::new(1), ..wanted.clone() }), Some(&sources)));
            Ok(server.sources)
        };
        converges(internet, async || first(servers).await, settle, reached).await?;
        let reference = first(servers).await?;
        for wanted in [&sources, &NOBODY, &*EVERYONE, &NOBODY, &sources] {
            let admitted = servers.settle(&reference, &Change { sources: Some(SourceChange::Replace(wanted)), .. }, REMOVAL, LIMIT).await?.observed;
            assert_eq!(admitted.sources.as_ref(), Some(wanted));
            assert!(admitted.endpoint(Route::Public).is_some(), "a server that admits {wanted:?} can admit this computer again");
        }
        Ok(())
    })
}

#[test]
fn a_copy_with_an_end_leaves_the_allowed_addresses_of_its_project_alone() -> Outcome {
    supplied(Provider::Neon, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let (source, office) = (first(servers).await?, BTreeSet::from([range("203.0.113.0/24")]));
        let change = Change { sources: Some(SourceChange::Replace(&office)), .. };
        let copy = branch(servers, &source, Some(in_an_hour())).await?;
        internet.written();
        let refused = servers.settle(&copy, &change, REMOVAL, LIMIT).await.err().and_then(|error| error.refusal());
        assert_matches!(refused, Some(Refusal::Unsupported(_)));
        assert_eq!((internet.written(), servers.require(&source).await?.observed.sources), (0, Some([Source::EVERYONE].into())));
        let replacement = branch(servers, &source, None).await?;
        assert_eq!(servers.settle(&replacement, &change, REMOVAL, LIMIT).await?.observed.sources, Some(office.clone()), "a server without an end, which can have taken the place of its source");
        Ok(())
    })
}

#[test]
fn read_replicas_come_go_and_change_their_size_with_the_server() -> Outcome {
    let shelf = Arc::new(Shelf::neon(projects));
    online(Arc::clone(&shelf), async |internet| {
        let service = service(Provider::Neon, internet).await?;
        let servers: &dyn Supplier<Server> = &*service;
        let [grown, larger, alone] = [capacity("0.25-2", Some(3), None), capacity("1-4", None, None), capacity("1-4", Some(1), None)];
        let computes = |server: &ObjectReference| {
            let endpoints = format!("projects/{}/endpoints", server.identity.id.split('/').next().unwrap_or_default());
            let sizes = |objects: &mut Objects| {
                let computes = objects.rows(&endpoints);
                computes.map(|(_, compute)| ["type", "autoscaling_limit_max_cu"].map(|field| compute[field].to_string())).sorted().collect::<Vec<_>>()
            };
            shelf.change(sizes)
        };
        let settle = async |server: &ObjectReference, wanted: &Capacity| servers.settle(server, &Change { capacity: Some(wanted), .. }, REMOVAL, LIMIT).await.map(drop);
        let replicated = async || {
            let server = first(servers).await?;
            settle(&server, &grown).await?;
            Ok(server)
        };
        let reached = async |server: &ObjectReference| {
            let sizes = [r#""read_only""#, r#""read_only""#, r#""read_write""#].map(|kind| [kind.to_owned(), "4.0".to_owned()]);
            assert_eq!((computes(server).as_slice(), servers.require(server).await?.observed.capacity.and_then(|capacity| capacity.nodes)), (sizes.as_slice(), NonZero::new(3)));
            Ok(())
        };
        converges(internet, replicated, async |server| Ok(settle(server, &larger).await?), reached).await?;
        let request = order("orders", EMPTY, &grown);
        let (server, ordered) = servers.order(&request, OWNER, None, &[], LIMIT).await?;
        assert_eq!(ordered.observed.capacity.and_then(|capacity| capacity.nodes), NonZero::new(3), "a new server with two read replicas");
        settle(&server, &alone).await?;
        assert_eq!(computes(&server).len(), 1, "computes of a server without replicas");
        Ok(())
    })
}

#[test]
fn a_password_neon_does_not_keep_is_drawn_again_for_a_server_of_ours_alone() -> Outcome {
    const REPORTS: &str = "old-sea-7/br-old-sea-7";
    supplied(Provider::Neon, async |internet, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let foreign = servers.read(Lookup::Id(REPORTS)).await?.ok_or("the stocked server is missing")?;
        internet.written();
        let stocked = opened(&service, &foreign, None).await?;
        internet.written();
        let refused = stocked.administrator(Route::Public, None).await.err().map(|error| error.status());
        assert_eq!((refused, internet.written()), (Some(Status::Unsupported), 0), "a login must not end the sessions of others");
        let reference = ObjectReference::new::<Server>(foreign.identity, Some(OWNER));
        servers.adopt(&reference, None).await?;
        let adopted = ServerClient::open(service, &reference).await?.ok_or("the adopted server is missing")?;
        internet.written();
        let administrator = adopted.administrator(Route::Public, None).await?;
        assert_eq!((administrator.login.user.as_str(), internet.written()), ("neondb_owner", 1));
        Ok(())
    })
}
