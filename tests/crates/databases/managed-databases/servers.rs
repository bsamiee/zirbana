use core::error::Error;
use core::future::ready;
use core::num::NonZero;

use axum::Router;
use axum::http::Uri;
use reqwest::Url;
use serde_json::json;
use tokio::net::TcpListener;
use uuid::Uuid;
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Declaration, Holder, Provider, Records, Resource, Standing, Supplier, http};
use zirbana_managed_databases::servers::{Capacity, Change, Engine, Server};

// --- [TESTS] ---------------------------------------------------------------------------

#[tokio::test]
async fn a_survey_lists_servers_of_every_engine() -> Result<(), Box<dyn Error>> {
    let (orders, legacy, owner) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    let cluster = move |id: Uuid, engine: &str, tags: &[String]| json!({ "id": id, "name": engine, "engine": engine, "version": "18", "size": "db-s-1vcpu-1gb", "num_nodes": 1, "region": "fra1", "status": "online", "tags": tags });
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = Url::parse(&format!("http://{}/v2/", listener.local_addr()?))?;
    let respond = move |uri: Uri| {
        let clusters = [cluster(orders, "pg", &[format!("owning-request:{owner}")]), cluster(legacy, "mysql", &[])];
        ready(if uri.path() == "/v2/databases" { json!({ "databases": clusters }) } else { json!({ "database": clusters.first() }) }.to_string())
    };
    drop(tokio::spawn(axum::serve(listener, Router::new().fallback(respond)).into_future()));
    let account = Team::new(Client::from(http::Client::new(Provider::Digitalocean, reqwest::Client::new(), address)?), Some("fra1".to_owned()));
    let servers: &dyn Supplier<Server> = &account;

    let (id, larger) = (orders.to_string(), Capacity { size: "db-s-2vcpu-4gb".to_owned(), nodes: NonZero::<u32>::MIN, storage_bytes: None });
    let records = Records { requests: [owner].into(), ..Records::default() };
    let survey = servers.survey(&records, &[Declaration { id: &id, changes: vec![Change::Resize(&larger)] }]).await;
    let found = survey.resources.iter().map(|held| (held.found.observed.engine.clone(), held.holder.clone(), held.declared.clone())).collect::<Vec<_>>();
    let resized = vec![("owner", Standing::Settled), ("capacity", Standing::Differs)];
    assert_eq!(found, [(Engine::Postgres, Holder::Project, resized), (Engine::Other("mysql".to_owned()), Holder::Nobody, Vec::new())]);
    let observed = serde_json::to_value(&survey.resources.first().ok_or("nothing was surveyed")?.found.observed)?;
    assert!(Server::MANAGED.iter().all(|field| observed.get(field).is_some()), "{observed}");
    Ok(())
}
