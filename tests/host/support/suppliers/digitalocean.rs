use core::error::Error;
use std::sync::Arc;

use async_trait::async_trait;
use http::{Method, StatusCode, header::AUTHORIZATION};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use zirbana::decoding::read;
use zirbana_accounts_tests::{Bytes, Cloud, Objects, Outcome, Reply, Request, Shelf, reply};
use zirbana_docker_tests::SystemContainer;

use super::{Change, Servers};
use crate::support::checkout::with;
use crate::support::deployment::Deployment;
use crate::support::machines::beside;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct DigitalOcean {
    account: Arc<Shelf>,
    servers: Servers<u64>,
    limit: usize,
    ordering: Arc<Semaphore>,
}

#[derive(Deserialize)]
struct Order {
    name: String,
    user_data: String,
}

#[derive(Deserialize)]
struct Ordered {
    droplet: Numbered,
}

#[derive(Deserialize)]
struct Requested {
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Deserialize)]
struct Started {
    action: Numbered,
}

#[derive(Deserialize)]
struct Numbered {
    id: u64,
}

#[async_trait]
impl Cloud for DigitalOcean {
    async fn answer(&self, request: Request<Bytes>) -> Reply { self.respond(request).await.unwrap_or_else(|failure| failed(StatusCode::INTERNAL_SERVER_ERROR, &failure.to_string())) }

    async fn reset(&self) -> Outcome { self.account.reset().await }

    fn is_near(&self) -> bool { false }
}

impl DigitalOcean {
    pub(crate) fn new<const MACHINES: usize>(shop: &Deployment<MACHINES>, limit: usize, prepare: fn(&mut Objects)) -> Self {
        Self { account: Arc::new(Shelf::digitalocean(prepare)), servers: Servers::new(shop, []), limit, ordering: Semaphore::new(1).into() }
    }

    pub(crate) fn droplets(&self) -> Vec<SystemContainer> { self.servers.all().into_values().collect() }

    async fn respond(&self, request: Request<Bytes>) -> Result<Reply, Box<dyn Error + Send + Sync>> {
        let path = request.uri().path().trim_start_matches("/v2/").to_owned();
        match (request.method().clone(), path.split('/').collect::<Vec<_>>().as_slice()) {
            (Method::GET, ["account", "resource_limits"]) => Ok(reply(StatusCode::OK, json!({ "resource_limits": [{ "resource": "droplet_count", "limit": self.limit }] }).to_string())),
            (Method::GET, ["droplets", ..]) => {
                self.report_power().await?;
                Ok(self.account.answer(request).await)
            }
            (Method::POST, ["droplets"]) => self.order(request).await,
            (Method::POST, ["droplets", id, "actions"]) => {
                let change = match read::<Requested>(request.body())?.kind.as_str() {
                    "power_on" => Some(Change::Start),
                    "shutdown" => Some(Change::Stop),
                    "power_off" => Some(Change::Cut),
                    _ => None,
                };
                let answer = self.account.answer(request).await;
                match change.filter(|_| answer.status().is_success()) {
                    Some(change) => self.begin(id.parse()?, change, &answer).await,
                    None => Ok(answer),
                }
            }
            (Method::DELETE, ["droplets", id])
                if let Ok(id) = id.parse()
                    && self.servers.get(&id).is_some() =>
            {
                self.change(&path, &json!({ "locked": true })).await?;
                let (cloud, droplet) = (self.clone(), path.clone());
                let removing = async move {
                    match cloud.servers.remove(&id).await {
                        Ok(()) => drop(cloud.account.answer(request).await),
                        Err(_) => drop(cloud.change(&droplet, &json!({ "locked": false })).await),
                    }
                };
                drop(beside(|| Ok(tokio::spawn(removing)))?);
                Ok(reply(StatusCode::NO_CONTENT, ""))
            }
            _ => Ok(self.account.answer(request).await),
        }
    }

    async fn order(&self, request: Request<Bytes>) -> Result<Reply, Box<dyn Error + Send + Sync>> {
        let _turn = self.ordering.acquire().await?;
        if self.servers.all().len() >= self.limit {
            return Ok(failed(StatusCode::UNPROCESSABLE_ENTITY, "creating this/these droplet(s) will exceed your droplet limit"));
        }
        let Order { name, user_data } = read(request.body())?;
        let (head, body) = request.into_parts();
        let order = with(read(&body)?, &json!({ "networks": { "v4": [], "v6": [] } }));
        let answer = self.account.answer(Request::from_parts(head, order.to_string().into())).await;
        let Ok(Ordered { droplet: Numbered { id } }) = read(answer.body()) else { return Ok(answer) };
        match self.servers.order(id, name.replace('.', "-"), &user_data).await {
            Ok(system) => {
                self.change(&format!("droplets/{id}"), &json!({ "networks": { "v4": [{ "ip_address": system.address, "type": "public" }], "v6": [] } })).await?;
                Ok(answer)
            }
            Err(failure) => {
                self.account.answer(Request::delete(format!("/v2/droplets/{id}")).header(AUTHORIZATION, "Bearer token").body(Bytes::new())?).await;
                Err(failure)
            }
        }
    }

    async fn begin(&self, droplet: u64, change: Change, answer: &Reply) -> Result<Reply, Box<dyn Error + Send + Sync>> {
        let Started { action: Numbered { id } } = read(answer.body())?;
        let (cloud, action) = (self.clone(), format!("actions/{id}"));
        self.change(&action, &json!({ "status": "in-progress" })).await?;
        let changing = async move {
            let status = cloud.servers.change(&droplet, change).await.map_or("errored", |()| "completed");
            cloud.change(&action, &json!({ "status": status })).await
        };
        drop(beside(|| Ok(tokio::spawn(changing)))?);
        Ok(reply(answer.status(), json!({ "action": { "id": id, "status": "in-progress" } }).to_string()))
    }

    async fn report_power(&self) -> Result<(), Box<dyn Error + Send + Sync>> {
        for (id, _, is_running) in self.servers.observe().await? {
            self.change(&format!("droplets/{id}"), &json!({ "status": if is_running { "active" } else { "off" } })).await?;
        }
        Ok(())
    }

    async fn change(&self, place: &str, fields: &Value) -> Result<(), http::Error> {
        let change = Request::put(format!("/v2/{place}")).header(AUTHORIZATION, "Bearer token").body(fields.to_string().into())?;
        self.account.answer(change).await;
        Ok(())
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn failed(status: StatusCode, message: &str) -> Reply { reply(status, json!({ "id": status.canonical_reason(), "message": message }).to_string()) }
