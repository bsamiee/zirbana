use core::{error::Error, net::Ipv4Addr, num::NonZero, time::Duration};
use std::{collections::BTreeSet, sync::LazyLock};

use ipnet::Ipv4Net;
use itertools::Itertools;
use jiff::{SignedDuration, Timestamp};
use reqwest::StatusCode;
use rstest::rstest;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Lookup, ObjectReference, ProviderError, Refusal, Supplier, neon};
use zirbana_accounts_tests::{Objects, Outcome, Shelf, bought, census, converges, keeps_the_contract, online};
use zirbana_managed_databases::copies::{Copied, CopyOrder};
use zirbana_managed_databases::pools::{Pooler, Pooling};
use zirbana_managed_databases::servers::{Access, Capacity, Change, CopyMethod, Engine, Network, Origin, Point, Principal, Request, Route, Server, Source, SourceChange, SuspendTimeout, Trust};

use crate::scenarios::{REMOVAL, capacity};

// --- [FIXTURES] ------------------------------------------------------------------------

const LIMIT: Duration = Duration::from_mins(1);

const EMPTY: Origin<'static> = Origin::Empty { engine: Engine::Postgres, version: Some("18"), administrator: None };

const STOCKED: &str = "old-sea-7/br-old-sea-7";
const PROTECTED: &str = "far-hill-8/br-far-hill-8";

static SIZE: LazyLock<Capacity> = LazyLock::new(|| capacity("0.25-2", None, None));
static STORAGE: LazyLock<Capacity> = LazyLock::new(|| capacity("0.25-2", None, Some(10)));
static NETWORK: LazyLock<Network> = LazyLock::new(|| Network { id: "vpc-1".to_owned(), dns_zone: None, public: true });
static NOBODY: BTreeSet<Source> = BTreeSet::new();
static OFFICE: LazyLock<BTreeSet<Source>> = LazyLock::new(|| [Source::Network(Ipv4Net::new_assert(Ipv4Addr::new(203, 0, 113, 0), 24).into())].into());
static SNAPSHOT: LazyLock<Point> = LazyLock::new(|| Point::Backup("snap-1".to_owned()));

fn account() -> Result<neon::Account, ProviderError> { Ok(neon::Account::new(neon::Client::connect("token")?, None, Some("aws-eu-central-1".to_owned()))) }

fn projects(objects: &mut Objects) {
    let allowed = json!({ "allowed_ips": { "ips": ["203.0.113.0/24", "198.51.100.7", "192.0.2.1-192.0.2.9"], "protected_branches_only": false } });
    let protected = json!({ "allowed_ips": { "ips": ["203.0.113.0/24"], "protected_branches_only": true } });
    for (project, region, settings) in [("old-sea-7", "aws-eu-central-1", allowed), ("far-hill-8", "aws-us-east-2", protected)] {
        let branch = format!("br-{project}");
        objects.stock("projects", &format!("projects/{project}"), &json!({ "id": project, "name": "reports", "region_id": region, "settings": settings, "store_passwords": false }));
        objects.stock("branches", &format!("projects/{project}/branches/{branch}"), &json!({ "id": branch, "project_id": project, "default": true, "protected": true }));
        objects.stock("databases", &format!("projects/{project}/branches/{branch}/databases/neondb"), &json!({ "branch_id": branch }));
        objects.stock("endpoints", &format!("projects/{project}/endpoints/ep-{project}"), &json!({ "id": format!("ep-{project}"), "project_id": project, "branch_id": branch }));
    }
}

const fn order<'input>(name: &'input str, origin: Origin<'input>, capacity: &'input Capacity) -> Request<'input> { Request { name, origin, capacity, network: None, sources: None, .. } }

async fn first(servers: &dyn Supplier<Server>) -> Outcome<ObjectReference> {
    let owner = Uuid::new_v4();
    let server = bought(servers, order("orders", EMPTY, &SIZE), owner).await?;
    Ok(servers.record(&server, Some(owner)).await?)
}

async fn branch(servers: &dyn Supplier<Server>, parent: &ObjectReference, name: &str) -> Outcome<ObjectReference> {
    let owner = Uuid::new_v4();
    let server = bought(servers, order(name, Origin::Restored { server: &parent.identity.id, point: &Point::Latest }, &SIZE), owner).await?;
    assert_eq!(server.observed.parent.as_deref(), Some(parent.identity.id.as_str()), "server that {name} shares its storage with");
    Ok(servers.record(&server, Some(owner)).await?)
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn neon_keeps_the_contract() -> Outcome {
    online(Shelf::neon(projects), async |internet| {
        let account = &account()?;
        keeps_the_contract::<Server, _>(internet, account, async || Ok(()), |()| order("orders", EMPTY, &SIZE)).await?;
        let parent = async || Ok((first(account).await?.identity.id, Point::Time("2026-12-29T00:00:00Z".parse()?)));
        keeps_the_contract::<Server, _>(internet, account, parent, |(server, point)| order("copy", Origin::Restored { server, point }, &SIZE)).await
    })
}

#[test]
fn a_server_stays_while_branches_share_its_data() -> Outcome {
    online(Shelf::neon(projects), async |internet| {
        let servers: &dyn Supplier<Server> = &account()?;
        let (before, root) = (census(servers).await?, first(servers).await?);
        let archive = branch(servers, &root, "archive").await?;
        let checkout = branch(servers, &archive, "checkout").await?;
        internet.written();
        for shared in [&root, &archive] {
            let refused = servers.remove(shared, REMOVAL).await.err().and_then(|error| error.refusal());
            assert!(matches!(refused, Some(Refusal::State(_))), "{} has a branch: {refused:?}", shared.identity.id);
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
    online(Shelf::neon(projects), async |_| {
        let account = &account()?;
        let servers: &dyn Supplier<Server> = account;
        let (source, owner) = (first(servers).await?, Uuid::new_v4());
        let present = CopyOrder::prepare(account, &source, Point::Latest).await?;
        assert_eq!((present.copying.method, &present.sources), (CopyMethod::Branch, &None), "a branch leaves the allowed addresses to its project");
        let too_long = present.clone().temporary(account, Timestamp::now() + SignedDuration::from_hours(31 * 24));
        assert!(matches!(too_long.err().and_then(|error| error.refusal()), Some(Refusal::Unsupported(_))), "a branch ends within 30 days");
        let expires_at = Timestamp::now() + SignedDuration::from_hours(1);
        let (ending, before) = (present.clone().temporary(account, expires_at)?, census(servers).await?);
        let copy = servers.record(&bought(servers, ending.request("checkout"), owner).await?, Some(owner)).await?;
        let Copied { server, administrator, .. } = ending.complete(account, &copy, None, REMOVAL, LIMIT).await?;
        assert_eq!(server.observed.expires_at.map(Timestamp::as_second), Some(expires_at.as_second()));
        assert_eq!((administrator.login.user.as_str(), administrator.database.as_str(), administrator.connection.trust), ("neondb_owner", "neondb", Trust::PublicRoots));
        let pooler = (account as &dyn Pooling).pooler(&copy, &server, Route::Public);
        let Pooler::Endpoint(pooled) = pooler else { return Err(format!("{pooler:?} pools no login of a branch").into()) };
        let (host, pooled) = (administrator.connection.endpoint.host.to_string(), pooled.host.to_string());
        let (compute, domain) = host.split_once('.').ok_or("the host has no domain")?;
        assert_eq!(pooled, format!("{compute}-pooler.{domain}"));
        assert_eq!(account.find_host(&pooled).await?.map(|server| server.identity), Some(copy.identity.clone()), "the server behind its pooled host");
        bought(servers, present.request("archive"), REMOVAL).await?;
        for (order, name, holder) in [(&ending, "checkout", owner), (&present, "archive", REMOVAL)] {
            order.discard(account, name, holder, REMOVAL, LIMIT).await?;
        }
        assert_eq!(census(servers).await?, before, "servers left once the branch with an end and the one without were discarded");
        Ok(())
    })
}

#[test]
fn neon_reaches_the_size_idle_time_and_addresses_of_a_change() -> Outcome {
    online(Shelf::neon(projects), async |internet| {
        let servers: &dyn Supplier<Server> = &account()?;
        let wanted = Capacity { suspend_timeout: Some(SuspendTimeout::After(SignedDuration::from_mins(10))), ..capacity("1-4", None, None) };
        let sources = BTreeSet::from([Source::Network("203.0.113.9/32".parse()?), Source::Network("198.51.100.0/24".parse()?), Source::Other("192.0.2.1-192.0.2.9".to_owned())]);
        let change = Change { capacity: Some(&wanted), sources: Some(SourceChange::Replace(&sources)), .. };
        let settle = async |server: &ObjectReference| Ok(servers.settle(server, &change, REMOVAL, LIMIT).await.map(drop)?);
        let reached = async |reference: &ObjectReference| {
            let server = servers.require(reference).await?.observed;
            let nodes = Some(NonZero::<u32>::MIN);
            assert_eq!((server.capacity, server.sources.as_ref()), (Some(Capacity { nodes, ..wanted.clone() }), Some(&sources)));
            Ok(server.sources)
        };
        converges(internet, async || first(servers).await, settle, reached).await?;
        let (reference, open) = (first(servers).await?, BTreeSet::from([Source::EVERYONE]));
        for wanted in [&sources, &NOBODY, &open, &NOBODY, &sources] {
            let admitted = servers.settle(&reference, &Change { sources: Some(SourceChange::Replace(wanted)), .. }, REMOVAL, LIMIT).await?.observed;
            assert_eq!(admitted.sources.as_ref(), Some(wanted));
            assert!(admitted.endpoint(Route::Public).is_some(), "a server that admits {wanted:?} can admit this computer again");
        }
        Ok(())
    })
}

#[test]
fn a_copy_with_an_end_leaves_the_allowed_addresses_of_its_project_alone() -> Outcome {
    online(Shelf::neon(projects), async |internet| {
        let servers: &dyn Supplier<Server> = &account()?;
        let (source, change) = (first(servers).await?, Change { sources: Some(SourceChange::Replace(&OFFICE)), .. });
        let request =
            Request { expires_at: Some(Timestamp::now() + SignedDuration::from_hours(1)), ..order("checkout", Origin::Restored { server: &source.identity.id, point: &Point::Latest }, &SIZE) };
        let owner = Uuid::new_v4();
        let copy = servers.record(&bought(servers, request, owner).await?, Some(owner)).await?;
        internet.written();
        let refused = servers.settle(&copy, &change, REMOVAL, LIMIT).await.err().and_then(|error| error.refusal());
        assert!(matches!(refused, Some(Refusal::Unsupported(_))), "{refused:?}");
        assert_eq!((internet.written(), servers.require(&source).await?.observed.sources), (0, Some([Source::EVERYONE].into())));
        let replacement = branch(servers, &source, "replacement").await?;
        assert_eq!(servers.settle(&replacement, &change, REMOVAL, LIMIT).await?.observed.sources.as_ref(), Some(&*OFFICE), "a server without an end, which can have taken the place of its source");
        Ok(())
    })
}

#[test]
fn read_replicas_come_go_and_change_their_size_with_the_server() -> Outcome {
    online(Shelf::neon(projects), async |internet| {
        let account = &account()?;
        let servers: &dyn Supplier<Server> = account;
        let [grown, larger, alone] = [capacity("0.25-2", Some(3), None), capacity("1-4", None, None), capacity("1-4", Some(1), None)];
        let computes = async |server: &ObjectReference| {
            let project = server.identity.id.split_once('/').ok_or("the ID names no project")?.0;
            let listed = account.client.get::<Value>(["projects", project, "endpoints"], &[]).await?;
            let computes = listed.pointer("/endpoints").and_then(Value::as_array).into_iter().flatten();
            let sizes = computes.filter_map(|compute| Some((compute.get("type")?.to_string(), compute.get("autoscaling_limit_max_cu")?.to_string())));
            Ok::<_, Box<dyn Error>>(sizes.sorted().collect::<Vec<_>>())
        };
        let settle = async |server: &ObjectReference, wanted: &Capacity| servers.settle(server, &Change { capacity: Some(wanted), .. }, REMOVAL, LIMIT).await.map(drop);
        let replicated = async || {
            let server = first(servers).await?;
            settle(&server, &grown).await?;
            Ok(server)
        };
        let reached = async |server: &ObjectReference| {
            let (sizes, observed) = (computes(server).await?, servers.require(server).await?.observed);
            assert_eq!(sizes.iter().map(|(kind, most)| (kind.as_str(), most.as_str())).collect::<Vec<_>>(), [("\"read_only\"", "4.0"), ("\"read_only\"", "4.0"), ("\"read_write\"", "4.0")]);
            assert_eq!(observed.capacity.and_then(|capacity| capacity.nodes), NonZero::new(3));
            Ok(sizes)
        };
        converges(internet, replicated, async |server| Ok(settle(server, &larger).await?), reached).await?;
        let owner = Uuid::new_v4();
        let request = order("orders", EMPTY, &grown);
        let (server, ordered) = servers.order(&request, owner, None, &[request.change(servers.capabilities())], LIMIT).await?;
        assert_eq!(ordered.observed.capacity.and_then(|capacity| capacity.nodes), NonZero::new(3), "a new server with two read replicas");
        settle(&server, &alone).await?;
        assert_eq!(computes(&server).await?.len(), 1, "computes of a server without replicas");
        Ok(())
    })
}

#[test]
fn a_password_neon_does_not_keep_is_drawn_again_for_a_server_of_ours_alone() -> Outcome {
    online(Shelf::neon(projects), async |internet| {
        let account = &account()?;
        let servers: &dyn Supplier<Server> = account;
        let foreign = servers.read(Lookup::Id(STOCKED)).await?.ok_or("the stocked server is missing")?;
        internet.written();
        let refused = account.connection(&foreign, Route::Public, Some(Principal::Administrator)).await.err().and_then(|error| error.status());
        assert_eq!((refused, internet.written()), (Some(StatusCode::PRECONDITION_FAILED), 0), "a login must not end the sessions of others");
        let reference = ObjectReference::new::<Server>(foreign.identity, Some(Uuid::new_v4()));
        servers.adopt(&reference, None).await?;
        let adopted = servers.require(&reference).await?;
        internet.written();
        let connection = account.connection(&adopted, Route::Public, Some(Principal::Administrator)).await?;
        assert_eq!((connection.login.map(|login| login.user), internet.written()), (Some("neondb_owner".to_owned()), 1));
        Ok(())
    })
}

#[rstest]
#[case::storage(|order| Request { capacity: &STORAGE, ..order })]
#[case::end_of_a_new_server(|order| Request { expires_at: Some(Timestamp::MAX), ..order })]
#[case::private_network(|order| Request { network: Some(&NETWORK), ..order })]
#[case::addresses_of_a_branch(|order| Request { origin: Origin::Restored { server: STOCKED, point: &Point::Latest }, sources: Some(&NOBODY), ..order }, false)]
#[case::addresses_a_copy_loses(|order| Request { origin: Origin::Restored { server: PROTECTED, point: &Point::Latest }, sources: Some(&OFFICE), ..order }, false)]
#[case::snapshot(|order| Request { origin: Origin::Restored { server: STOCKED, point: &SNAPSHOT }, ..order })]
fn neon_refuses_what_it_cannot_order_before_it_is_asked(#[case] edit: fn(Request<'static>) -> Request<'static>, #[case(default(true))] is_known_offline: bool) -> Outcome {
    online(Shelf::neon(projects), async |internet| {
        let (account, request) = (&account()?, edit(order("orders", EMPTY, &SIZE)));
        assert_eq!((account as &dyn Access).supports(&request).is_err(), is_known_offline, "what a plan can say without a request");
        let refusal = Supplier::<Server>::create(account, request, REMOVAL).await.err().and_then(|error| error.refusal());
        assert!(matches!(refusal, Some(Refusal::Unsupported(_))), "{refusal:?}");
        assert_eq!(internet.written(), 0);
        Ok(())
    })
}
