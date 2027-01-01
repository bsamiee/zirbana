use core::{future::pending, net::Ipv4Addr, num::NonZero};
use std::collections::BTreeSet;
use std::{net::TcpListener, sync::Arc};

use reqwest::{Method, StatusCode};
use rstest::rstest;
use serde_json::json;
use tokio::sync::Notify;
use tokio_util::task::TaskTracker;
use url::Host;
use uuid::Uuid;
use zirbana_accounts::{ObjectReference, Observation, Provider, ProviderError, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Request, Shelf, bought, online, reply};
use zirbana_managed_databases::ServerClient;
use zirbana_managed_databases::endpoints::ServerName;
use zirbana_managed_databases::servers::{self, Change, Endpoint, Engine, Origin, Route, Server, Source, SourceChange};

use crate::scenarios::{EMPTY, EVERYONE, LIMIT, OWNER, REMOVAL, capacity, clusters, opened, order, range, service, supplied};

// --- [VALUES] --------------------------------------------------------------------------

const OWN: &str = "203.0.113.25";
const OFFICE: &str = "198.51.100.0/24";

// --- [OPERATIONS] ----------------------------------------------------------------------

fn replaces_rules(request: &Request<Bytes>) -> bool { request.method() == Method::PUT && request.uri().path().ends_with("/firewall") }

async fn sources_of(servers: &dyn Supplier<Server>, server: &ObjectReference) -> Result<BTreeSet<Source>, ProviderError> { Ok(servers.require(server).await?.observed.sources.unwrap_or_default()) }

// --- [FIXTURES] ------------------------------------------------------------------------

async fn admitting(servers: &dyn Supplier<Server>, source: Source) -> Outcome<Observation<Server>> {
    let (size, sources) = (capacity("db-s-1vcpu-1gb", None, None), [source].into());
    bought(servers, servers::Request { sources: Some(&sources), ..order("orders", EMPTY, &size) }, OWNER).await
}

// --- [TESTS] ---------------------------------------------------------------------------

// --- [OPENINGS]

#[test]
fn an_opening_ends_with_its_owner() -> Outcome {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = NonZero::new(listener.local_addr()?.port()).ok_or("the listener has no port")?;
    supplied(Provider::Digitalocean, async |_, service| {
        let servers: &dyn Supplier<Server> = &*service;
        let client = opened(&service, &admitting(servers, range(OFFICE)).await?, Some(OWNER)).await?;
        let public = client.server.observed.endpoint(Route::Public).ok_or("the cluster has no public endpoint")?;
        let endpoint = Endpoint { host: Host::Ipv4(Ipv4Addr::LOCALHOST), port, ..public.clone() };
        let sources = async || sources_of(servers, &client.reference).await;
        let (tasks, before) = (TaskTracker::new(), sources().await?);
        let admitted = &before | &[range(OWN)].into();
        let (seen, withdrawn) = client.reach(&tasks, &endpoint, None, LIMIT, async || sources().await).await;
        withdrawn?;
        assert_eq!((seen?, sources().await?), (admitted.clone(), before.clone()), "sources during the work, and after it");
        let others = &before | &[Source::Tag("web".to_owned())].into();
        let started = Notify::new();
        let working = client.reach(&tasks, &endpoint, None, LIMIT, async || {
            servers.change(&client.reference, &Change { sources: Some(SourceChange::Replace(&(&admitted | &others))), .. }, REMOVAL).await?;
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
    let visitor = Source::Tag("web".to_owned());
    let lost = |request: &Request<Bytes>| (replaces_rules(request) && str::from_utf8(request.body()).is_ok_and(|rules| rules.contains(OWN))).then(|| reply(StatusCode::BAD_GATEWAY, "{}"));
    let rival = |request: &Request<Bytes>| {
        let rules = json!({ "rules": [{ "type": "ip_addr", "value": OFFICE }, { "type": "tag", "value": "web" }] });
        replaces_rules(request).then(|| request.clone().map(|_| rules.to_string().into()))
    };
    online(Shelf::digitalocean(clusters).answering(1, lost).preceded(1, rival), async |internet| {
        let service = service(Provider::Digitalocean, internet).await?;
        let servers: &dyn Supplier<Server> = &*service;
        let (own, reference) = (range(OWN), servers.record(&admitting(servers, range(OFFICE)).await?, Some(OWNER)).await?);
        let (sources, none) = (&BTreeSet::from([own.clone()]), &BTreeSet::new());
        let [admission, withdrawal] = [SourceChange::Adjust { admit: sources, withdraw: none }, SourceChange::Adjust { admit: none, withdraw: sources }];
        for (change, want) in [(admission, [range(OFFICE), own, visitor.clone()].into()), (withdrawal, BTreeSet::from([range(OFFICE), visitor]))] {
            servers.settle(&reference, &Change { sources: Some(change), .. }, Uuid::new_v4(), servers.limits().step).await?;
            assert_eq!(sources_of(servers, &reference).await?, want, "sources after {change:?}");
        }
        Ok(())
    })
}

#[test]
fn an_opening_changes_no_firewall_that_lets_this_computer_in_or_is_not_ours() -> Outcome {
    supplied(Provider::Digitalocean, async |internet, service| {
        let (servers, tasks): (&dyn Supplier<Server>, _) = (&*service, TaskTracker::new());
        for (source, route, holder) in
            [(Source::EVERYONE, Route::Public, Some(OWNER)), (range("203.0.113.0/24"), Route::Public, Some(OWNER)), (range(OFFICE), Route::Private, Some(OWNER)), (range(OFFICE), Route::Public, None)]
        {
            internet.reset().await?;
            let client = opened(&service, &admitting(servers, source).await?, holder).await?;
            let endpoint = client.server.observed.endpoint(route).ok_or("the cluster has no such endpoint")?;
            internet.written();
            let (seen, withdrawn) = client.reach(&tasks, endpoint, None, LIMIT, async || sources_of(servers, &client.reference).await).await;
            withdrawn?;
            assert_eq!((Some(seen?), internet.written()), (client.server.observed.sources.clone(), 0), "{route:?} of a server held by {holder:?}");
        }
        Ok(())
    })
}

// --- [HOSTS]

#[rstest]
#[case::postgres(Engine::Postgres, "defaultdb", "defaultdb")]
#[case::valkey(Engine::Valkey, "", "0")]
fn a_host_leads_to_the_server_that_reports_it(#[case] engine: Engine, #[case] stated: &'static str, #[case] database: &str) -> Outcome {
    let shelf = Shelf::digitalocean(move |objects| objects.publish("databases", &json!({ "region": "fra1", "status": "online", "rules": [], "connection": { "database": stated } })));
    online(shelf, async |internet| {
        let service = service(Provider::Digitalocean, internet).await?;
        let find = async |host: &str| ServerClient::find(Arc::clone(&service), host).await;
        assert!(find("db.example.com").await?.is_none(), "a host in a team without clusters");
        let (origin, size) = (Origin::Empty { engine, version: None, administrator: None }, capacity("db-s-1vcpu-1gb", Some(2), Some(100)));
        let request = servers::Request { sources: Some(&EVERYONE), ..order("orders", origin, &size) };
        let server = bought::<Server>(&*service, request, Uuid::new_v4()).await?;
        let client = find("DB.example.com.").await?.ok_or("the cluster was not found by its host")?;
        let administrator = client.administrator(Route::Host("db.example.com"), None).await?;
        assert_eq!((client.reference.identity, administrator.login.user.as_str(), administrator.database.as_str()), (server.identity, "doadmin", database));
        assert!(find("other-do-user-7-0.k.db.ondigitalocean.com").await?.is_none(), "a host no cluster reports");
        Ok(())
    })
}

#[rstest]
#[case::of_the_account("shop:europe-west1:other", Some("other"))]
#[case::of_another_region("shop:us-east1:other", None)]
#[case::of_another_project("ledger:europe-west1:other", None)]
fn a_connection_name_leads_to_the_instance_of_its_project_and_region(#[case] name: &str, #[case] want: Option<&str>) -> Outcome {
    supplied(Provider::Google, async |_, service| {
        let found = ServerClient::find(service, name).await?.map(|client| client.reference.identity.id);
        assert_eq!(found.as_deref(), want);
        Ok(())
    })
}

#[rstest]
#[case::rds("orders.c9akciq32.eu-west-1.rds.amazonaws.com", Some((Provider::Aws, None, Some("eu-west-1"), Some("orders"))))]
#[case::rds_in_china("orders.c9akciq32.rds.cn-north-1.amazonaws.com.cn", Some((Provider::Aws, None, Some("cn-north-1"), Some("orders"))))]
#[case::rds_in_the_european_cloud("orders.c9akciq32.eusc-de-east-1.rds.amazonaws.eu", Some((Provider::Aws, None, Some("eusc-de-east-1"), Some("orders"))))]
#[case::flexible_server("Orders.postgres.database.azure.com", Some((Provider::Azure, None, None, Some("orders"))))]
#[case::flexible_server_in_china("orders.postgres.database.chinacloudapi.cn", Some((Provider::Azure, None, None, Some("orders"))))]
#[case::cluster("private-orders-do-user-7-0.k.db.ondigitalocean.com", Some((Provider::Digitalocean, None, None, None)))]
#[case::cloud_sql_name("a1b2c3.d4e5.europe-west1.sql-psc.goog.", Some((Provider::Google, None, Some("europe-west1"), None)))]
#[case::cloud_sql_name_of_every_region("a1b2c3.d4e5.global.sql.goog", Some((Provider::Google, None, None, None)))]
#[case::connection_name("example.com:shop:europe-west1:orders", Some((Provider::Google, Some("example.com:shop"), Some("europe-west1"), Some("orders"))))]
#[case::connection_name_without_a_project(":europe-west1:orders", None)]
#[case::neon("ep-cool-darkness-123456-pooler.c-2.eu-central-1.aws.neon.tech", Some((Provider::Neon, None, Some("aws-eu-central-1"), None)))]
#[case::own_domain("db.shop.example.com", None)]
#[case::local("localhost", None)]
#[case::address("2001:db8::7", None)]
#[case::address_of_a_url("[2001:db8:1:2:3:4:5:7]", None)]
fn a_host_names_its_supplier(#[case] name: &str, #[case] want: Option<(Provider, Option<&str>, Option<&str>, Option<&str>)>) {
    let parsed = ServerName::parse(name);
    let parts = parsed.as_ref().map(|ServerName { provider, account, region, id }| (*provider, account.as_deref(), region.as_deref(), id.as_deref()));
    assert_eq!(parts, want);
}
