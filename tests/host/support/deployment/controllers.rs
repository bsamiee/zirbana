use core::error::Error;
use core::future::ready;
use core::net::SocketAddr;
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, HashMap};
use std::env;

use bollard::query_parameters::EventsOptions;
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{Connection, PgConnection};
use tokio::time::{sleep, timeout};
use zirbana::reference::Address;
use zirbana_deployment::RunHandle;
use zirbana_deployment::accounts::credentials::ROOT_KEY;
use zirbana_deployment::controller::Status;
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::host::paths::RESOURCE_PREFIX;
use zirbana_deployment::state::ClaimStore;
use zirbana_docker_tests::{Endpoint, Outage};
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_postgres_tests::{PASSWORD, SharedServer};
use zirbana_state::{Postgres, StateKey};

use super::{Deployment, WITHIN, internet};
use crate::support::Variant;
use crate::support::machines::{Interrupted, Machine};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct SharedState {
    pub(super) claims: ClaimStore,
    url: String,
    login: PgConnectOptions,
    endpoint: Endpoint,
}

impl SharedState {
    fn declaration(&self) -> Value { json!({ "postgresStore": { "url": self.url } }) }
}

impl<const MACHINES: usize> Deployment<MACHINES> {
    // --- [SHARED_STATE]

    pub(crate) async fn with_shared_state(self) -> Result<Self, Box<dyn Error>> {
        let (server, key) = (SharedServer::of_this_run()?, StateKey::generate());
        let (database, endpoint) = (server.create_database("state").await?, self.network.join(&server.container())?);
        let (login, url) = (server.login(&database), format!("postgresql://{ADMINISTRATOR}@{}:{PORT}/{database}", endpoint.address));
        let claims = ClaimStore::new(Postgres::open(login.clone()).await?, &self.backend, Some(key.expose_secret().parse()?));
        let access = [("PGPASSWORD", PASSWORD), (ROOT_KEY, key.expose_secret())].map(|(name, value)| (name.to_owned(), value.to_owned()));
        Ok(Self { credentials: self.credentials.into_iter().chain(access).collect(), shared: Some(SharedState { claims, url, login, endpoint }), ..self })
    }

    pub(crate) async fn expire_claims(&self) -> Result<(), Box<dyn Error>> {
        const EXPIRE: &str = "
            UPDATE public.state_records SET modified = modified - make_interval(secs => (convert_from(contents, 'UTF8')::jsonb #>> '{0,secs}')::float8)
            WHERE key LIKE '%/claims/%/lease'";
        let shared = self.shared.as_ref().ok_or("claims on files end with their process")?;
        let mut connection = PgConnection::connect_with(&shared.login).await?;
        let expired = sqlx::query(EXPIRE).execute(&mut connection).await?.rows_affected();
        connection.close().await?;
        (expired > 0).ok_or("the store holds no lease of a claim")?;
        Ok(())
    }

    pub(crate) async fn leadership(&self) -> Result<Vec<String>, Box<dyn Error>> {
        const LEASES: &str = "SELECT key FROM public.state_records WHERE key LIKE '%/leadership/claims/%/lease' ORDER BY key";
        let shared = self.shared.as_ref().ok_or("no controller leads an environment whose state is on files")?;
        let mut connection = PgConnection::connect_with(&shared.login).await?;
        let leases: Vec<String> = sqlx::query_scalar(LEASES).fetch_all(&mut connection).await?;
        connection.close().await?;
        Ok(leases)
    }

    pub(crate) async fn cut_off(&self, machine: &Machine) -> Result<Interrupted, Box<dyn Error>> {
        let shared = self.shared.as_ref().ok_or("the state is on files beside its commands")?;
        Ok(machine.interrupt(Outage::Partition(vec![shared.endpoint.address.into()])).await?)
    }

    pub(crate) fn state_store(&self) -> Option<Value> { self.shared.as_ref().map(SharedState::declaration) }

    // --- [CONTROLLERS]

    pub(crate) async fn place_credentials(&self, on: &Machine) -> Result<&'static str, Box<dyn Error>> {
        const CREDENTIALS: &str = "/root/controller.env";
        let supplied = self.supply(on).await?;
        let credentials = self.credentials.iter().chain(&supplied).map(|(name, value)| format!("{name}='{value}'\n")).join("");
        on.place(CREDENTIALS, credentials).await?;
        Ok(CREDENTIALS)
    }

    pub(crate) async fn install_controller(&self, on: &Machine) -> Result<Status, Box<dyn Error>> {
        let credentials = self.place_credentials(on).await?;
        self.answer::<Status>(&["controller", "install", "production", &format!("machine:{}", on.name()), "--credentials", credentials]).await?;
        self.controllers_until(|status| status.leader.is_some()).await
    }

    async fn supply(&self, on: &Machine) -> Result<BTreeMap<String, String>, Box<dyn Error>> {
        const AUTHORITIES: &str = "/root/authorities.pem";
        let proxy = env::var("https_proxy").ok().and_then(|proxy| proxy.strip_prefix("http://")?.parse::<SocketAddr>().ok());
        let Some((proxy, authorities)) = proxy.zip(env::var_os("SSL_CERT_FILE")) else { return Ok(BTreeMap::new()) };
        on.place(AUTHORITIES, fs_err::read_to_string(authorities)?).await?;
        let published = on.publish(proxy).await?;
        let stated = internet().map(|(name, value)| {
            let value = match name {
                "https_proxy" => format!("http://{}", published.address()),
                "SSL_CERT_FILE" => AUTHORITIES.to_owned(),
                _ => value.into_string().map_err(|_| format!("{name} is no text"))?,
            };
            Ok::<_, Box<dyn Error>>((name.to_owned(), value))
        });
        let stated = stated.collect::<Result<_, _>>()?;
        self.suppliers.lock().push(published);
        Ok(stated)
    }

    pub(crate) async fn hand_off(&self) -> Result<RunHandle, Box<dyn Error>> { Ok(self.answer::<Variant<RunHandle>>(&["apply", "production", "--handoff"]).await?.value) }

    pub(crate) async fn controllers(&self) -> Result<Status, Box<dyn Error>> { self.answer(&["controller", "status", "production"]).await }

    pub(crate) async fn controllers_until(&self, is_reached: impl Fn(&Status) -> bool) -> Result<Status, Box<dyn Error>> {
        let mut last = None;
        let reaching = async {
            loop {
                let status = self.controllers().await?;
                if is_reached(&status) {
                    break Ok::<_, Box<dyn Error>>(status);
                }
                last = Some(status);
                sleep(Duration::from_millis(250)).await;
            }
        };
        let reached = timeout(WITHIN, reaching).await;
        reached.unwrap_or_else(|elapsed| Err(format!("controllers of {}: {elapsed}, {last:?}\n{}", self.project, self.controller_journals()).into()))
    }

    pub(crate) async fn until_led_by(&self, machine: &Machine) -> Result<Status, Box<dyn Error>> {
        self.controllers_until(|status| status.leader.iter().any(|leader| leader.as_ref() == machine.name())).await
    }

    pub(crate) async fn started(&self, on: &Machine, component: &str, since: Timestamp) -> Result<String, Box<dyn Error>> {
        let address = component.parse::<Address>()?;
        let filters = HashMap::from([("type", "container"), ("event", "start")].map(|(name, value)| (name.to_owned(), vec![value.to_owned()])));
        let since = format!("{}.{:09}", since.as_second(), since.subsec_nanosecond());
        let starts = on.docker.api().events(Some(EventsOptions { since: Some(since), until: None, filters: Some(filters) }));
        let containers = starts.try_filter_map(|event| {
            let started = event.actor.filter(|actor| Component::read(actor.attributes.as_ref()).is_some_and(|component| Address::from(&component) == address));
            ready(Ok(started.and_then(|actor| actor.id)))
        });
        let container = timeout(WITHIN, pin!(containers).try_next()).await;
        let container = container.map_err(|elapsed| format!("{component} did not start on {}: {elapsed}\n{}", on.name(), self.controller_journals()))??;
        Ok(container.ok_or_else(|| format!("Docker of {} ended its events", on.name()))?)
    }

    pub(crate) fn controller_unit(&self) -> String { format!("{RESOURCE_PREFIX}controller-{}.service", self.project) }

    pub(crate) fn controller_journals(&self) -> String { self.journals("controller-") }

    pub(crate) fn journals(&self, units: &str) -> String {
        let pattern = format!("{RESOURCE_PREFIX}{units}{}*", self.project);
        let journals = self.machines.iter().map(|machine| (machine.name(), machine.exec(&["journalctl", "--no-pager", "--lines=30", "--unit", &pattern]).unwrap_or_else(|error| error.to_string())));
        journals.map(|(machine, journal)| format!("{machine}:\n{journal}")).join("\n")
    }
}
