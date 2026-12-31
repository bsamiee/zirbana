use core::error::Error;
use core::future::ready;
use core::net::SocketAddr;
use core::pin::pin;
use std::collections::{BTreeMap, HashMap};
use std::env;

use bollard::query_parameters::EventsOptions;
use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use serde_json::{Value, json};
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::postgres_store;
use zirbana_deployment::RunHandle;
use zirbana_deployment::accounts::credentials::ROOT_KEY;
use zirbana_deployment::controller::Status;
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::host::paths::RESOURCE_PREFIX;
use zirbana_deployment::state::ClaimStore;
use zirbana_docker_tests::{Endpoint, Outage};
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_postgres_tests::{Database, PASSWORD, SharedServer};
use zirbana_state::{Postgres, StateKey};

use super::{Deployment, WITHIN, internet};
use crate::support::Variant;
use crate::support::checkout::Workspace;
use crate::support::fixtures::until;
use crate::support::machines::{Interrupted, Machine};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct SharedState {
    url: String,
    database: Database,
    endpoint: Endpoint,
}

impl SharedState {
    fn declaration(&self) -> Value { json!({ "postgresStore": { "url": self.url } }) }
}

impl<const MACHINES: usize> Deployment<MACHINES> {
    // --- [SHARED_STATE]

    pub(crate) async fn with_shared_state(self) -> Outcome<Self> {
        let (server, key) = (SharedServer::of_this_run()?, StateKey::generate());
        let (database, endpoint) = (server.database("state").await?, self.network.join(&server.container())?);
        let (login, url) = (server.login(&database.name), format!("postgresql://{ADMINISTRATOR}@{}:{PORT}/{}", endpoint.address, database.name));
        let access = [("PGPASSWORD", PASSWORD), (ROOT_KEY, key.expose_secret())].map(|(name, value)| (name.to_owned(), value.to_owned()));
        let author = Workspace {
            store: ClaimStore::new(Postgres::open(login).await?, &self.backend, Some(key.expose_secret().parse()?)),
            credentials: self.credentials.clone().into_iter().chain(access).collect(),
            base: self.backend().state(postgres_store(&url)),
            ..self.author
        };
        Ok(Self { author, shared: Some(SharedState { url, database, endpoint }), ..self })
    }

    pub(crate) async fn expire_claims(&self) -> Outcome {
        const EXPIRE: &str = "
            UPDATE public.state_records SET modified = modified - make_interval(secs => (convert_from(contents, 'UTF8')::jsonb #>> '{value,secs}')::float8)
            WHERE key LIKE '%/claims/%/lease'";
        let shared = self.shared.as_ref().ok_or("claims on files end with their process")?;
        let expired = sqlx::query(EXPIRE).execute(&shared.database.pool).await?.rows_affected();
        (expired > 0).ok_or("the store holds no lease of a claim")?;
        Ok(())
    }

    pub(crate) async fn leadership(&self) -> Outcome<Vec<String>> {
        const LEASES: &str = "SELECT key FROM public.state_records WHERE key LIKE '%/leadership/claims/%/lease' ORDER BY key";
        let shared = self.shared.as_ref().ok_or("no controller leads an environment whose state is on files")?;
        Ok(sqlx::query_scalar(LEASES).fetch_all(&shared.database.pool).await?)
    }

    pub(crate) async fn cut_off(&self, machine: &Machine) -> Outcome<Interrupted> {
        let shared = self.shared.as_ref().ok_or("the state is on files beside its commands")?;
        Ok(machine.interrupt(Outage::Partition(vec![shared.endpoint.address.into()])).await?)
    }

    pub(crate) fn state_store(&self) -> Option<Value> { self.shared.as_ref().map(SharedState::declaration) }

    // --- [CONTROLLERS]

    pub(crate) async fn place_credentials(&self, on: &Machine) -> Outcome<&'static str> {
        const CREDENTIALS: &str = "/root/controller.env";
        let supplied = self.supply(on).await?;
        let credentials = self.credentials.iter().chain(&supplied).map(|(name, value)| format!("{name}='{value}'\n")).join("");
        on.place(CREDENTIALS, credentials).await?;
        Ok(CREDENTIALS)
    }

    pub(crate) async fn install_controller(&self, on: &Machine) -> Outcome<Status> {
        let credentials = self.place_credentials(on).await?;
        self.answer::<Status>(&["controller", "install", "production", &format!("machine:{}", on.name()), "--credentials", credentials]).await?;
        self.controllers_until(|status| status.leader.is_some()).await
    }

    async fn supply(&self, on: &Machine) -> Outcome<BTreeMap<String, String>> {
        const AUTHORITIES: &str = "/root/authorities.pem";
        let proxy = env::var("https_proxy").ok().and_then(|proxy| proxy.strip_prefix("http://")?.parse::<SocketAddr>().ok());
        let Some((proxy, authorities)) = proxy.zip(env::var_os("SSL_CERT_FILE")) else { return Ok(BTreeMap::new()) };
        on.place(AUTHORITIES, fs_err::read_to_string(authorities)?).await?;
        let published = on.publish(proxy).await?;
        let stated = internet().map(|(name, value)| {
            let value = match name {
                "https_proxy" => format!("http://{}", published.address),
                "SSL_CERT_FILE" => AUTHORITIES.to_owned(),
                _ => value.into_string().map_err(|_| format!("{name} is no text"))?,
            };
            Ok::<_, Box<dyn Error>>((name.to_owned(), value))
        });
        let stated = stated.collect::<Result<_, _>>()?;
        self.suppliers.lock().push(published);
        Ok(stated)
    }

    pub(crate) async fn hand_off(&self) -> Outcome<RunHandle> { Ok(self.answer::<Variant<RunHandle>>(&["apply", "production", "--handoff"]).await?.value) }

    pub(crate) async fn controllers(&self) -> Outcome<Status> { self.answer(&["controller", "status", "production"]).await }

    pub(crate) async fn controllers_until(&self, is_reached: impl Fn(&Status) -> bool) -> Outcome<Status> {
        let status = until(async || self.controllers().await, &is_reached).await?;
        is_reached(&status).ok_or_else(|| format!("controllers of {}: {status:?}\n{}", self.project, self.controller_journals()))?;
        Ok(status)
    }

    pub(crate) async fn until_led_by(&self, machine: &Machine) -> Outcome<Status> { self.controllers_until(|status| status.leader.iter().any(|leader| leader.as_ref() == machine.name())).await }

    pub(crate) async fn started(&self, on: &Machine, component: &str, since: Timestamp) -> Outcome<String> {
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

    pub(crate) async fn stop_controller(&self, on: &Machine, awaited: impl FnOnce()) -> Outcome {
        let unit = self.controller_unit();
        let state = async || Ok(on.exec(&["systemctl", "show", "--property=ActiveState", "--value", &unit])?.trim().to_owned());
        on.exec(&["systemctl", "stop", "--no-block", &unit])?;
        until(&state, |state| state != "active").await?;
        awaited();
        let ended = until(&state, |state| ["inactive", "failed"].contains(&state.as_str())).await?;
        Ok(["inactive", "failed"].contains(&ended.as_str()).ok_or_else(|| format!("the controller is still {ended}\n{}", self.controller_journals()))?)
    }

    pub(crate) fn controller_unit(&self) -> String { format!("{RESOURCE_PREFIX}controller-{}.service", self.project) }

    pub(crate) fn controller_journals(&self) -> String { self.journals("controller-") }

    pub(crate) fn journals(&self, units: &str) -> String {
        let pattern = format!("{RESOURCE_PREFIX}{units}{}*", self.project);
        let journals = self.machines.iter().map(|machine| (machine.name(), machine.exec(&["journalctl", "--no-pager", "--lines=30", "--unit", &pattern]).unwrap_or_else(|error| error.to_string())));
        journals.map(|(machine, journal)| format!("{machine}:\n{journal}")).join("\n")
    }
}
