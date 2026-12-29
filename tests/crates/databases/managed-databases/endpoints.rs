use core::{net::Ipv4Addr, time::Duration};
use std::{collections::BTreeSet, net::TcpListener, sync::Arc};

use async_trait::async_trait;
use reqwest::{StatusCode, header::HOST};
use rstest::rstest;
use secrecy::SecretString;
use serde_json::json;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use zirbana_accounts::{Holder, Lookup, Provider, ProviderError, Records, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, bought, online, reply};
use zirbana_managed_databases::admission::Opening;
use zirbana_managed_databases::copies::{Copied, CopyOrder};
use zirbana_managed_databases::endpoints::{Located, ServerName};
use zirbana_managed_databases::servers::{Change, Endpoint, Point, Principal, Route, Server, Source, Trust};

use crate::scenarios::Order;
use crate::servers::team;

// --- [FIXTURES] ------------------------------------------------------------------------

const ADDRESS: &str = "198.51.100.7";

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

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_opening_ends_with_its_owner() -> Outcome {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = listener.local_addr()?.port();
    let shelf = Shelf::digitalocean(|objects| {
        let rules = json!([{ "type": "ip_addr", "value": "203.0.113.0/24" }]);
        objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": rules }));
    });
    online(Office(shelf), async |_| {
        let (team, owner) = (Arc::new(team()?), Uuid::new_v4());
        let servers: &dyn Supplier<Server> = &*team;
        let server = bought(servers, Order::new("db-s-1vcpu-1gb", None).request(), owner).await?;
        let reference = servers.record(&server, Some(owner)).await?;
        let public = server.observed.endpoint(Route::Public).ok_or("the cluster has no public endpoint")?;
        let endpoint = Endpoint { host: Ipv4Addr::LOCALHOST.to_string(), port, ..public.clone() };
        let sources = async || Ok::<_, ProviderError>(servers.require(&reference).await?.observed.sources.unwrap_or_default());
        let before = sources().await?;
        let open = async || {
            let mut opening = Opening::start(team.clone(), &reference, &server, &endpoint, None);
            opening.ready(Duration::from_secs(5)).await?;
            assert_eq!(sources().await?, &before | &[Source::Network(format!("{ADDRESS}/32").parse()?)].into(), "sources while the opening is held");
            Outcome::Ok(opening)
        };
        open().await?.close().await?;
        assert_eq!(sources().await?, before, "sources once the opening is closed");
        let (opening, others) = (open().await?, &before | &[Source::Tag("web".to_owned())].into());
        let current = &sources().await? | &others;
        servers.change(&reference, &Change { sources: Some(&current), .. }, Uuid::new_v4()).await?;
        drop(opening);
        let withdrawn = async {
            while sources().await? != others {
                sleep(Duration::from_millis(10)).await;
            }
            Outcome::Ok(())
        };
        timeout(Duration::from_secs(5), withdrawn).await?
    })
}

#[test]
fn a_copy_ends_with_an_administrator_of_its_own() -> Outcome {
    const SOURCE: &str = "ffffffff-ffff-ffff-ffff-ffffffffffff";
    let shelf = Shelf::digitalocean(|objects| {
        objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [] }));
        objects.stock("databases", &format!("databases/{SOURCE}"), &json!({ "id": SOURCE, "name": "orders", "engine": "advanced_pg" }));
    });
    online(shelf, async |internet| {
        let (team, owner) = (&team()?, Uuid::new_v4());
        let servers: &dyn Supplier<Server> = team;
        let source = servers.read(Lookup::Id(SOURCE)).await?.ok_or("the source is missing")?;
        let source = servers.record(&source, None).await?;
        let (expires_at, sources) = ("2027-01-01T00:00:00Z".parse()?, BTreeSet::from([Source::Network("203.0.113.9/32".parse()?)]));
        let order = CopyOrder::prepare(team, &source, Point::Latest, Some(sources.clone()), expires_at).await?;
        let copy = servers.record(&bought(servers, order.request("copy"), owner).await?, Some(owner)).await?;
        let complete = async || order.complete(team, &copy, &SecretString::from("unused"), owner, Duration::from_mins(1)).await;
        let Copied { server, connection, .. } = complete().await?;
        assert_eq!((server.observed.expires_at, server.observed.sources), (Some(expires_at), Some(sources)));
        assert_eq!((connection.login.map(|login| login.user), connection.trust), (Some("doadmin".to_owned()), Trust::PublicRoots));
        internet.written();
        complete().await?;
        assert_eq!(internet.written(), 1, "writes of a copy that is completed again, which only renews its administrator");
        Ok(())
    })
}

#[test]
fn a_host_leads_to_the_server_that_reports_it() -> Outcome {
    let shelf = Shelf::digitalocean(|objects| objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [] })));
    online(shelf, async |_| {
        let (team, owner) = (&team()?, Uuid::new_v4());
        let server = bought::<Server>(team, Order::new("db-s-1vcpu-1gb", None).request(), owner).await?;
        let records = Records { requests: [owner].into(), ..Records::default() };
        let located = Located::find(team, "DB.example.com.", &records, Some(Principal::Administrator)).await?.ok_or("the cluster was not found by its host")?;
        assert_eq!((located.server.identity, located.holder, located.connection.login.map(|login| login.user)), (server.identity, Holder::Project, Some("doadmin".to_owned())));
        assert!(Located::find(team, "db.example.org", &records, None).await?.is_none(), "a host no cluster reports");
        Ok(())
    })
}

#[rstest]
#[case::rds("orders.c9akciq32.eu-west-1.rds.amazonaws.com", Provider::Aws, None, Some("eu-west-1"), Some("orders"))]
#[case::rds_in_china("orders.c9akciq32.rds.cn-north-1.amazonaws.com.cn", Provider::Aws, None, Some("cn-north-1"), Some("orders"))]
#[case::flexible_server("Orders.postgres.database.azure.com", Provider::Azure, None, None, Some("orders"))]
#[case::cluster("private-orders-do-user-7-0.k.db.ondigitalocean.com", Provider::Digitalocean, None, None, None)]
#[case::cloud_sql_name("a1b2c3.d4e5.europe-west1.sql-psc.goog.", Provider::Google, None, Some("europe-west1"), None)]
#[case::connection_name("example.com:shop:europe-west1:orders", Provider::Google, Some("example.com:shop"), Some("europe-west1"), Some("orders"))]
fn a_host_names_its_supplier(#[case] name: &str, #[case] provider: Provider, #[case] account: Option<&str>, #[case] region: Option<&str>, #[case] id: Option<&str>) {
    let [account, region, id] = [account, region, id].map(|part| part.map(str::to_owned));
    assert_eq!(ServerName::parse(name), Some(ServerName { provider, account, region, id }));
}

#[rstest]
#[case::own_domain("db.shop.example.com")]
#[case::local("localhost")]
#[case::address("2001:db8::7")]
#[case::address_of_a_url("[2001:db8:1:2:3:4:5:7]")]
fn a_host_of_no_supplier_stays_unknown(#[case] name: &str) {
    assert_eq!(ServerName::parse(name), None);
}
