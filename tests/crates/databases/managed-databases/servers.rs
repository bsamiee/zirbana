use core::error::Error;
use core::future::ready;
use core::num::NonZero;
use std::collections::BTreeSet;
use std::sync::nonpoison::Mutex;
use std::sync::Arc;

use axum::Router;
use axum::http::{Method, Uri};
use futures::TryStreamExt;
use reqwest::Url;
use rstest::rstest;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Declaration, Holder, Observation, Provider, Records, Refusal, Resource, Standing, Supplier, http};
use zirbana_managed_databases::servers::{Capacity, Change, Engine, Origin, Request, Role, Server, Source, State};

// --- [FIXTURES] ------------------------------------------------------------------------

fn size(size: &str, nodes: Option<u32>, storage: Option<u64>) -> Capacity { Capacity { size: size.to_owned(), nodes: nodes.and_then(NonZero::new), storage_bytes: storage.and_then(NonZero::new) } }

fn cluster(id: Uuid, engine: &str, tags: &[String]) -> Value {
    json!({ "id": id, "name": format!("{engine}-orders"), "engine": engine, "version": "18", "size": "db-s-1vcpu-1gb", "num_nodes": 1, "region": "fra1", "status": "online", "tags": tags, "rules": [] })
}

async fn team(answer: impl Fn(&str) -> Value + Clone + Send + Sync + 'static) -> Result<(Team, Arc<Mutex<Vec<Value>>>), Box<dyn Error>> {
    let (listener, orders) = (TcpListener::bind("127.0.0.1:0").await?, Arc::<Mutex<Vec<Value>>>::default());
    let address = Url::parse(&format!("http://{}/v2/", listener.local_addr()?))?;
    let taken = Arc::clone(&orders);
    let respond = move |method: Method, uri: Uri, body: String| {
        if let (Method::POST, Ok(order), Ok(mut taken)) = (method, http::parse(body.as_bytes()), taken.lock()) {
            taken.push(order);
        }
        ready(answer(uri.path()).to_string())
    };
    drop(tokio::spawn(axum::serve(listener, Router::new().fallback(respond)).into_future()));
    let client = Client::from(http::Client::new(Provider::Digitalocean, reqwest::Client::new(), address)?);
    Ok((Team::new(client, Some("fra1".to_owned())), orders))
}

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_survey_lists_servers_of_every_engine() -> Result<(), Box<dyn Error>> {
    let (orders, legacy, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let answer = move |path: &str| {
        let held = [cluster(orders, "pg", &[format!("owning-request:{owner}")]), cluster(legacy, "mysql", &[])];
        if path == "/v2/databases" { json!({ "databases": held }) } else { json!({ "database": held.first() }) }
    };
    let (account, _) = team(answer).await?;
    let (servers, id, larger): (&dyn Supplier<Server>, _, _) = (&account, orders.to_string(), size("db-s-2vcpu-4gb", None, None));
    let records = Records { requests: [owner].into(), ..Records::default() };
    let survey = servers.survey(&records, &[Declaration { id: &id, changes: vec![Change::Resize(&larger)] }]).await;
    let found = survey.resources.iter().map(|held| (held.found.observed.engine.clone(), held.holder.clone(), held.declared.clone())).collect::<Vec<_>>();
    let resized = vec![("owner", Standing::Settled), ("capacity", Standing::Differs)];
    assert_eq!(found, [(Engine::Postgres, Holder::Project, resized), (Engine::Other("mysql".to_owned()), Holder::Nobody, Vec::new())]);
    let observed = serde_json::to_value(&survey.resources.first().ok_or("nothing was surveyed")?.found.observed)?;
    assert!(Server::MANAGED.iter().all(|field| observed.get(field).is_some()), "{observed}");
    Ok(())
}

#[tokio::test]
async fn a_team_without_clusters_lists_none() -> Result<(), Box<dyn Error>> {
    let (account, _) = team(|_| json!({ "databases": null })).await?;
    let servers: &dyn Supplier<Server> = &account;
    assert_eq!(servers.discover().try_collect::<Vec<_>>().await?, []);
    Ok(())
}

#[tokio::test]
async fn a_restore_names_its_source_and_a_cluster_never_opens_by_an_empty_set() -> Result<(), Box<dyn Error>> {
    let source = Uuid::new_v4();
    let (account, orders) = team(move |_| json!({ "database": cluster(source, "pg", &[]) })).await?;
    let (servers, id, capacity, nobody): (&dyn Supplier<Server>, _, _, _) = (&account, source.to_string(), size("db-s-1vcpu-1gb", None, None), BTreeSet::new());
    let origin = Origin::Backup { server: &id, backup: "2026-12-24T00:00:00Z" };
    let request = Request { name: "copy", engine: Engine::Postgres, origin, capacity: &capacity, network: None, sources: None };
    servers.create(request.clone(), Uuid::new_v4()).await?;
    let sent = orders.lock().map_err(|_| "the orders are poisoned")?.clone();
    assert_eq!(sent.iter().map(|order| &order["backup_restore"]).collect::<Vec<_>>(), [&json!({ "database_name": "pg-orders", "backup_created_at": "2026-12-24T00:00:00Z" })]);

    let refused = servers.create(Request { sources: Some(&nobody), ..request }, Uuid::new_v4()).await.map_err(|error| error.refusal());
    assert!(matches!(refused, Err(Some(Refusal::Unsupported(_)))), "{refused:?}");
    assert_eq!(orders.lock().map_err(|_| "the orders are poisoned")?.len(), 1, "a refused order is not sent");
    Ok(())
}

#[rstest]
#[case::standby_not_stated(size("large", None, None), Standing::Settled)]
#[case::one_node_stated(size("large", Some(1), None), Standing::Differs)]
#[case::another_size(size("small", None, None), Standing::Differs)]
#[case::less_storage(size("large", None, Some(50)), Standing::Settled)]
#[case::more_storage(size("large", None, Some(200)), Standing::Differs)]
fn a_capacity_changes_what_it_states_and_never_shrinks_storage(#[case] wanted: Capacity, #[case] expected: Standing) {
    assert_eq!(Server::compare(&held(None, None, true), &Change::Resize(&wanted), Provider::Aws), expected);
}

#[rstest]
#[case::failed_server_is_repaired(Some("the storage is full"), None, Standing::Differs)]
#[case::busy_server_waits(None, None, Standing::Refused(Refusal::State("it is not ready for a change")))]
#[case::server_on_its_way_out(None, Some(State::Deleting), Standing::Refused(Refusal::State("it is being deleted")))]
fn a_change_reaches_a_failed_server_and_no_busy_one(#[case] failure: Option<&str>, #[case] state: Option<State>, #[case] expected: Standing) {
    assert_eq!(Server::compare(&held(failure, state, false), &Change::Resize(&size("large", None, Some(200))), Provider::Aws), expected);
}

#[test]
fn a_repeated_removal_sends_nothing() {
    assert_eq!([None, Some(State::Deleting)].map(|state| Server::removal(&held(None, state, false))), [Standing::Differs, Standing::Underway]);
}

fn held(failure: Option<&str>, state: Option<State>, ready: bool) -> Observation<Server> {
    let capacity = Some(size("large", Some(2), Some(100)));
    let sources = Some([Source::SecurityGroup("sg-1".to_owned())].into());
    let server =
        Server { engine: Engine::Postgres, edition: None, version: None, capacity, state, role: Role::Primary, zone: None, network: None, sources, endpoints: Vec::new(), connection_name: None };
    Observation { failure: failure.map(str::to_owned), ..Observation::new("orders", "orders", None, ready, server) }
}
