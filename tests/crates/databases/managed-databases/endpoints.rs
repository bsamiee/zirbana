use core::sync::atomic::{AtomicBool, Ordering};
use core::{future::pending, net::Ipv4Addr, num::NonZero, time::Duration};
use std::{net::TcpListener, sync::Arc};

use async_trait::async_trait;
use reqwest::{Method, StatusCode, header::HOST};
use rstest::rstest;
use serde_json::json;
use tokio::sync::Notify;
use tokio_util::task::TaskTracker;
use url::Host;
use uuid::Uuid;
use zirbana_accounts::{Holder, Provider, ProviderError, Records, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, bought, online, reply};
use zirbana_managed_databases::admission::Opening;
use zirbana_managed_databases::endpoints::{Located, ServerName};
use zirbana_managed_databases::servers::{Change, Endpoint, Engine, Principal, Role, Route, Server, Source, SourceChange};

use crate::scenarios::Order;
use crate::servers::team;

// --- [FIXTURES] ------------------------------------------------------------------------

const ADDRESS: &str = "198.51.100.7";
const VISITOR: &str = "web";

#[derive(Debug)]
struct Office(Shelf);

#[async_trait]
impl Cloud for Office {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let host = request.uri().host().or_else(|| request.headers().get(HOST)?.to_str().ok());
        if host == Some("checkip.amazonaws.com") { reply(StatusCode::OK, format!("{ADDRESS}\n")) } else { self.0.answer(request).await }
    }

    async fn reset(&self) -> Outcome { self.0.reset().await }
}

#[derive(Debug)]
struct Contested {
    shelf: Shelf,
    is_lost: AtomicBool,
}

#[async_trait]
impl Cloud for Contested {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        let is_first = request.method() == Method::PUT && request.uri().path().ends_with("/firewall") && !self.is_lost.swap(true, Ordering::Relaxed);
        if is_first {
            let rules = json!({ "rules": [{ "type": "ip_addr", "value": "203.0.113.0/24" }, { "type": "tag", "value": VISITOR }] });
            drop(self.shelf.answer(request.map(|_| rules.to_string().into())).await);
            return reply(StatusCode::BAD_GATEWAY, "{}");
        }
        self.shelf.answer(request).await
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_opening_ends_with_its_owner() -> Outcome {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let shelf = Shelf::digitalocean(|objects| objects.publish("databases", &json!({ "region": "fra1", "status": "online" })));
    online(Office(shelf), async |_| {
        let (team, owner) = (Arc::new(team()?), Uuid::new_v4());
        let servers: &dyn Supplier<Server> = &*team;
        let order = Order::new("db-s-1vcpu-1gb", None).admitting([Source::Network("203.0.113.0/24".parse()?)]);
        let server = bought(servers, order.request(), owner).await?;
        let reference = servers.record(&server, Some(owner)).await?;
        let public = server.observed.endpoint(Route::Public).ok_or("the cluster has no public endpoint")?;
        let endpoint = Endpoint { host: Host::Ipv4(Ipv4Addr::LOCALHOST), port: NonZero::new(port).ok_or("the listener has no port")?, ..public.clone() };
        let sources = async || Ok::<_, ProviderError>(servers.require(&reference).await?.observed.sources.unwrap_or_default());
        let before = sources().await?;
        let tasks = TaskTracker::new();
        let open = || Opening::start(&tasks, team.clone(), &reference, &server, &endpoint, None);
        let admitted = &before | &[Source::Network(format!("{ADDRESS}/32").parse()?)].into();
        let (seen, withdrawn) = open().during(Duration::from_secs(5), async || sources().await).await;
        withdrawn?;
        assert_eq!((seen?, sources().await?), (admitted.clone(), before.clone()), "sources during the work, and after it");
        let others = &before | &[Source::Tag("web".to_owned())].into();
        let started = Notify::new();
        let working = open().during(Duration::from_secs(5), async || {
            servers.change(&reference, &Change { sources: Some(SourceChange::Replace(&(&admitted | &others))), .. }, Uuid::new_v4()).await?;
            started.notify_one();
            pending::<Result<(), ProviderError>>().await
        });
        tokio::select! {
            _ = working => return Err("work that never ends has ended".into()),
            () = started.notified() => (),
        }
        tasks.close();
        tasks.wait().await;
        assert_eq!(sources().await?, others, "sources once the tasks of a dropped opening have ended");
        Ok(())
    })
}

#[test]
fn a_source_is_admitted_beside_what_somebody_adds_while_the_request_is_lost() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| objects.publish("databases", &json!({ "region": "fra1", "status": "online" })));
    online(Contested { shelf, is_lost: AtomicBool::new(false) }, async |_| {
        let (team, owner) = (&team()?, Uuid::new_v4());
        let servers: &dyn Supplier<Server> = team;
        let server = bought(servers, Order::new("db-s-1vcpu-1gb", None).admitting([Source::Network("203.0.113.0/24".parse()?)]).request(), owner).await?;
        let reference = servers.record(&server, Some(owner)).await?;
        let own = Source::Network(format!("{ADDRESS}/32").parse()?);
        let sources = async || Ok::<_, ProviderError>(servers.require(&reference).await?.observed.sources.unwrap_or_default());
        servers.settle(&reference, &Change { sources: Some(SourceChange::Admit(&own)), .. }, Uuid::new_v4(), servers.limits().step).await?;
        let visitor = Source::Tag(VISITOR.to_owned());
        assert_eq!(sources().await?, [Source::Network("203.0.113.0/24".parse()?), own.clone(), visitor.clone()].into(), "sources of a server that admits this computer");
        servers.settle(&reference, &Change { sources: Some(SourceChange::Withdraw(&own)), .. }, Uuid::new_v4(), servers.limits().step).await?;
        assert_eq!(sources().await?, [Source::Network("203.0.113.0/24".parse()?), visitor].into(), "sources of a server that shuts this computer out again");
        Ok(())
    })
}

#[test]
fn an_opening_changes_no_firewall_that_lets_this_computer_in_or_is_not_ours() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| objects.publish("databases", &json!({ "region": "fra1", "status": "online" })));
    online(Office(shelf), async |internet| {
        let (team, owner, tasks) = (Arc::new(team()?), Uuid::new_v4(), TaskTracker::new());
        let servers: &dyn Supplier<Server> = &*team;
        let mine = Source::Network(format!("{ADDRESS}/32").parse()?);
        let other = Source::Network("203.0.113.0/24".parse()?);
        for (sources, route, holder) in [
            (Source::EVERYONE, Route::Public, Some(owner)),
            (Source::Network("198.51.100.0/24".parse()?), Route::Public, Some(owner)),
            (other.clone(), Route::Private, Some(owner)),
            (other, Route::Public, None),
        ] {
            internet.reset().await?;
            let server = bought(servers, Order::new("db-s-1vcpu-1gb", None).admitting([sources]).request(), owner).await?;
            let (reference, endpoint) = (servers.record(&server, holder).await?, server.observed.endpoint(route).ok_or("the cluster has no such endpoint")?);
            internet.written();
            let (admits, withdrawn) = Opening::start(&tasks, team.clone(), &reference, &server, endpoint, None)
                .during(Duration::from_secs(5), async || Ok::<_, ProviderError>(servers.require(&reference).await?.observed.sources.is_some_and(|sources| sources.contains(&mine))))
                .await;
            withdrawn?;
            assert_eq!((admits?, internet.written()), (false, 0), "{route:?} of a server held by {holder:?} that admits {:?}", server.observed.sources);
        }
        Ok(())
    })
}

#[test]
fn a_host_leads_to_the_server_that_reports_it() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [] })));
    online(shelf, async |_| {
        let (team, owner) = (&team()?, Uuid::new_v4());
        assert!(Located::find(team, "db.example.com", &Records::default(), None).await?.is_none(), "a host in a team without clusters");
        let server = bought::<Server>(team, Order::new("db-s-1vcpu-1gb", None).admitting([Source::EVERYONE]).request(), owner).await?;
        let records = Records { requests: [owner].into(), ..Records::default() };
        let located = Located::find(team, "DB.example.com.", &records, Some(Principal::Administrator)).await?.ok_or("the cluster was not found by its host")?;
        assert_eq!((located.server.identity, located.holder, located.connection.login.map(|login| login.user)), (server.identity, Holder::Project, Some("doadmin".to_owned())));
        assert!(Located::find(team, "db.example.org", &records, None).await?.is_none(), "a host no cluster reports");
        Ok(())
    })
}

#[test]
fn a_session_never_reaches_the_pooled_host_of_a_server() {
    const PORT: NonZero<u16> = NonZero::new(5432).unwrap();
    let endpoint = |host: &str, pooled| Endpoint { host: Host::Domain(host.to_owned()), port: PORT, role: Role::Primary, private: Some(false), pooled, .. };
    let endpoints = vec![endpoint("ep-1-pooler.example.com", true), endpoint("ep-1.example.com", false)];
    let server = Server { engine: Engine::Postgres.into(), version: None, capacity: None, state: None, role: Role::Primary, network: None, sources: None, endpoints, .. };
    let hosts = [server.endpoint(Route::Public), server.pooler(Route::Public), server.pooler(Route::Private)].map(|endpoint| endpoint.map(|endpoint| endpoint.host.to_string()));
    assert_eq!(hosts, [Some("ep-1.example.com".to_owned()), Some("ep-1-pooler.example.com".to_owned()), None]);
}

#[rstest]
#[case::rds("orders.c9akciq32.eu-west-1.rds.amazonaws.com", Provider::Aws, None, Some("eu-west-1"), Some("orders"))]
#[case::rds_in_china("orders.c9akciq32.rds.cn-north-1.amazonaws.com.cn", Provider::Aws, None, Some("cn-north-1"), Some("orders"))]
#[case::rds_in_the_european_cloud("orders.c9akciq32.eusc-de-east-1.rds.amazonaws.eu", Provider::Aws, None, Some("eusc-de-east-1"), Some("orders"))]
#[case::flexible_server_in_china("orders.postgres.database.chinacloudapi.cn", Provider::Azure, None, None, Some("orders"))]
#[case::flexible_server("Orders.postgres.database.azure.com", Provider::Azure, None, None, Some("orders"))]
#[case::cluster("private-orders-do-user-7-0.k.db.ondigitalocean.com", Provider::Digitalocean, None, None, None)]
#[case::cloud_sql_name("a1b2c3.d4e5.europe-west1.sql-psc.goog.", Provider::Google, None, Some("europe-west1"), None)]
#[case::cloud_sql_name_of_every_region("a1b2c3.d4e5.global.sql.goog", Provider::Google, None, None, None)]
#[case::neon("ep-cool-darkness-123456-pooler.c-2.eu-central-1.aws.neon.tech", Provider::Neon, None, Some("aws-eu-central-1"), None)]
#[case::connection_name("example.com:shop:europe-west1:orders", Provider::Google, Some("example.com:shop"), Some("europe-west1"), Some("orders"))]
fn a_host_names_its_supplier(#[case] name: &str, #[case] provider: Provider, #[case] account: Option<&str>, #[case] region: Option<&str>, #[case] id: Option<&str>) {
    let [account, region, id] = [account, region, id].map(|part| part.map(str::to_owned));
    assert_eq!(ServerName::parse(name), Some(ServerName { provider, account, region, id }));
}

#[rstest]
#[case::own_domain("db.shop.example.com")]
#[case::connection_name_without_a_project(":europe-west1:orders")]
#[case::local("localhost")]
#[case::address("2001:db8::7")]
#[case::address_of_a_url("[2001:db8:1:2:3:4:5:7]")]
fn a_host_of_no_supplier_stays_unknown(#[case] name: &str) {
    assert_eq!(ServerName::parse(name), None);
}
