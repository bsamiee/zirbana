use core::error::Error;
use std::sync::Arc;

use async_trait::async_trait;
use http::{Method, StatusCode};
use itertools::Itertools;
use serde_json::{Value, json};
use zirbana::decoding::read;
use zirbana_accounts_tests::{Bytes, Cloud, Objects, Outcome, Reply, Request, Shelf, reply};
use zirbana_docker_tests::SystemContainer;

use super::{Servers, record, text};
use crate::support::deployment::Deployment;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct DigitalOcean {
    account: Arc<Shelf>,
    servers: Servers,
}

#[async_trait]
impl Cloud for DigitalOcean {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        self.respond(request).await.unwrap_or_else(|failure| reply(StatusCode::INTERNAL_SERVER_ERROR, json!({ "id": "server_error", "message": failure.to_string() }).to_string()))
    }

    async fn reset(&self) -> Outcome { self.account.reset().await }

    fn is_near(&self) -> bool { false }
}

impl DigitalOcean {
    pub(crate) fn new<const MACHINES: usize>(shop: &Deployment<MACHINES>, limit: usize, prepare: fn(&mut Objects)) -> Self {
        let account = Shelf::digitalocean(move |objects| {
            prepare(objects);
            objects.publish("resource_limits", &json!({ "resource_limits": [{ "resource": "droplet_count", "limit": limit }] }));
            objects.publish("droplets", &json!({ "networks": { "v4": [], "v6": [] } }));
        });
        Self { account: account.into(), servers: Servers::new(shop, []) }
    }

    pub(crate) fn droplets(&self) -> Vec<SystemContainer> { self.servers.all().into_values().collect() }

    async fn respond(&self, request: Request<Bytes>) -> Result<Reply, Box<dyn Error + Send + Sync>> {
        let (method, path, order) = (request.method().clone(), request.uri().path().to_owned(), read::<Value>(request.body()).unwrap_or_default());
        let answer = self.account.answer(request).await;
        match (method, path.trim_start_matches("/v2/").split('/').collect_vec().as_slice()) {
            (Method::POST, ["droplets"]) if answer.status().is_success() => {
                let id = read::<Value>(answer.body())?.pointer("/droplet/id").ok_or("the answer names no droplet")?.to_string();
                let place = format!("droplets/{id}");
                let booting = self.servers.order(id, text(&order, "name").replace('.', "-"), text(&order, "user_data")).await;
                let system = booting.inspect_err(|_| self.account.change(|objects| drop(objects.remove(&place))))?;
                record(&self.account, &place, &json!({ "networks": { "v4": [{ "ip_address": system.address, "type": "public" }] } }));
            }
            (Method::DELETE, ["droplets", id]) if answer.status().is_success() => self.servers.remove(id).await?,
            _ => (),
        }
        Ok(answer)
    }
}
