use core::error::Error;
use core::future::ready;
use core::mem;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, PoisonError};

use axum::Router;
use axum::body::Bytes;
use axum::http::{Method, StatusCode, Uri};
use reqwest::Url;
use tokio::net::TcpListener;
use uuid::Uuid;
use zirbana_accounts::aws::{Account, Credential, connect};
use zirbana_accounts::digitalocean::{Client, Team};
use zirbana_accounts::{Location, Provider, Supplier, http};
use zirbana_managed_databases::servers::Server;

// --- [MODULES] -------------------------------------------------------------------------

mod digitalocean;
mod rds;

// --- [TYPES] ---------------------------------------------------------------------------

type Reply = (StatusCode, String);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Service {
    Digitalocean,
    Rds,
}

impl Service {
    pub(crate) async fn open(self) -> Result<(Cloud, Box<dyn Supplier<Server>>), Box<dyn Error>> {
        const REGION: &str = "us-east-1";
        let cloud = Cloud::default();
        let beside = Instance { name: "beside".to_owned(), engine: "mysql".to_owned(), size: "small".to_owned(), nodes: 1, storage_gib: 20, ..Instance::default() };
        cloud.with(|held| held.create(Uuid::new_v4().to_string(), beside)).map_err(|refused| format!("{refused:?}"))?;
        let supplier: Box<dyn Supplier<Server>> = match self {
            Self::Digitalocean => {
                let address = cloud.serve(digitalocean::answer).await?.join("v2/")?;
                Box::new(Team::new(Client::from(http::Client::new(Provider::Digitalocean, reqwest::Client::new(), address)?), Some(REGION.to_owned())))
            }
            Self::Rds => {
                let config = connect(Credential::Key { id: "testing", secret: "testing", session_token: None }, Some(REGION)).await;
                let config = config.into_builder().endpoint_url(cloud.serve(rds::answer).await?).build();
                Box::new(Account::new(&config, Location { region: Some(REGION.to_owned()), zone: None }))
            }
        };
        Ok((cloud, supplier))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refused {
    Absent,
    Invalid,
    State,
    Taken,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Instance {
    pub(crate) name: String,
    pub(crate) engine: String,
    pub(crate) size: String,
    pub(crate) nodes: u32,
    pub(crate) storage_gib: u64,
    pub(crate) sources: BTreeSet<String>,
    pub(crate) tags: Vec<String>,
    pub(crate) state: Option<&'static str>,
    pub(crate) is_replica: bool,
    pub(crate) restored: Option<(String, String)>,
}

#[derive(Debug, Default)]
pub(crate) struct Holdings {
    pub(crate) servers: BTreeMap<String, Instance>,
    pub(crate) final_backups: Vec<String>,
    pub(crate) automated_backups: BTreeSet<String>,
    pub(crate) writes: Vec<String>,
    pub(crate) loses_reply: bool,
}

impl Holdings {
    pub(crate) fn named(&mut self, name: &str) -> Option<&mut Instance> { self.servers.values_mut().find(|server| server.name == name) }

    fn create(&mut self, id: String, server: Instance) -> Result<(), Refused> {
        self.named(&server.name).is_none().ok_or(Refused::Taken)?;
        self.automated_backups.insert(server.name.clone());
        self.servers.insert(id, server);
        Ok(())
    }

    fn resize(&mut self, id: &str, size: Option<String>, nodes: Option<u32>, storage_gib: Option<u64>) -> Result<(), Refused> {
        let held = self.servers.get_mut(id).ok_or(Refused::Absent)?;
        storage_gib.is_none_or(|asked| asked >= held.storage_gib).ok_or(Refused::Invalid)?;
        (held.size, held.nodes, held.storage_gib) = (size.unwrap_or_else(|| held.size.clone()), nodes.unwrap_or(held.nodes), storage_gib.unwrap_or(held.storage_gib));
        Ok(())
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Cloud(Arc<Mutex<Holdings>>);

impl Cloud {
    pub(crate) fn with<T>(&self, work: impl FnOnce(&mut Holdings) -> T) -> T { work(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner)) }

    async fn serve(&self, answer: fn(&mut Holdings, &Method, &str, &[u8]) -> Reply) -> Result<Url, Box<dyn Error>> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = Url::parse(&format!("http://{}/", listener.local_addr()?))?;
        let cloud = self.clone();
        let respond = move |method: Method, uri: Uri, body: Bytes| {
            ready(cloud.with(|held| {
                let sent = held.writes.len();
                let reply = answer(held, &method, uri.path(), &body);
                if held.writes.len() > sent && mem::take(&mut held.loses_reply) { (StatusCode::BAD_GATEWAY, String::new()) } else { reply }
            }))
        };
        drop(tokio::spawn(axum::serve(listener, Router::new().fallback(respond)).into_future()));
        Ok(address)
    }
}
