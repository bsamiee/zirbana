use core::error::Error;
use core::fmt::Debug;
use core::future::ready;
use core::net::SocketAddr;
use core::pin::pin;
use core::time::Duration;
use std::collections::BTreeMap;
use std::{env, io};

use futures::TryStreamExt;
use itertools::Itertools;
use jiff::Timestamp;
use secrecy::ExposeSecret;
use tokio::time::timeout;
use zirbana::reference::Address;
use zirbana_accounts_tests::Outcome;
use zirbana_declarations::{Backend, postgres_store};
use zirbana_deployment::RunHandle;
use zirbana_deployment::accounts::credentials::ROOT_KEY;
use zirbana_deployment::controller::{ControllerReport, ControllerStatus, Status};
use zirbana_deployment::host::ownership::Component;
use zirbana_deployment::host::paths::{EngineHome, Location, RESOURCE_PREFIX};
use zirbana_deployment::inspection::{ClaimRemoval, Inspection};
use zirbana_deployment::state::ClaimStore;
use zirbana_docker::containers::events::{Action, ContainerEvent};
use zirbana_docker_tests::{Endpoint, Outage};
use zirbana_postgres::installation::{ADMINISTRATOR, PORT};
use zirbana_postgres_tests::{Database, PASSWORD, SharedServer};
use zirbana_state::{Postgres, StateKey};

use super::{Deployment, WITHIN, internet};
use crate::support::Invocation;
use crate::support::checkout::Workspace;
use crate::support::fixtures::{eventually, eventually_within};
use crate::support::machines::{Interrupted, Machine};

// --- [TYPES] ---------------------------------------------------------------------------

pub(super) struct SharedState {
    url: String,
    database: Database,
    endpoint: Endpoint,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [SHARED_STATE]

impl<const MACHINES: usize> Deployment<MACHINES> {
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

    pub(crate) async fn leadership(&self) -> Outcome<String> {
        const LEASES: &str = "SELECT key FROM public.state_records WHERE key LIKE '%/leadership/claims/%/lease'";
        let shared = self.shared.as_ref().ok_or("no controller leads an environment whose state is on files")?;
        let leases = sqlx::query_scalar::<_, String>(LEASES).fetch_all(&shared.database.pool).await?;
        Ok(leases.into_iter().exactly_one().map_err(|leases| format!("one controller leads, and not {:?}", leases.collect_vec()))?)
    }

    pub(crate) async fn cut_off(&self, machine: &Machine) -> Outcome<Interrupted> {
        let shared = self.shared.as_ref().ok_or("the state is on files beside its commands")?;
        Ok(machine.interrupt(Outage::Partition(vec![shared.endpoint.address.into()])).await?)
    }

    pub(crate) fn lose_state(&self) -> io::Result<()> { fs_err::remove_dir_all(EngineHome::User(self.home.path()).path(Location::Store)) }
    pub(crate) async fn inspect(&self) -> Outcome<Inspection> { self.answer(&["state", "inspect", "production"]).await }

    pub(crate) async fn unlock(&self) -> Outcome<Vec<String>> {
        let ClaimRemoval { removed, .. } = self.answer(&["state", "unlock", "production"]).await?;
        Ok(removed.into_iter().map(|holder| holder.command).collect())
    }

    pub(super) fn stored(&self, backend: Backend) -> Backend { self.shared.iter().fold(backend, |backend, shared| backend.state(postgres_store(&shared.url))) }
}

// --- [CONTROLLERS]

impl<const MACHINES: usize> Deployment<MACHINES> {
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

    pub(crate) async fn hand_off(&self) -> Outcome<RunHandle> { self.engine(&["apply", "production", "--handoff"]).recorded().await }
    pub(crate) async fn controllers(&self) -> Outcome<Status> { self.answer(&["controller", "status", "production"]).await }
    pub(crate) async fn controllers_until(&self, is_reached: impl Fn(&Status) -> bool) -> Outcome<Status> { self.until(WITHIN, async || self.controllers().await, is_reached).await }

    pub(crate) async fn until<T: Debug>(&self, limit: Duration, mut observe: impl AsyncFnMut() -> Outcome<T>, is_reached: impl Fn(&T) -> bool) -> Outcome<T> {
        let visit = async || -> Outcome<T> {
            let observed = observe().await?;
            is_reached(&observed).ok_or_else(|| format!("{} is this after {limit:?}: {observed:?}", self.project))?;
            Ok(observed)
        };
        eventually_within(limit, visit).await.map_err(|error| format!("{error}\n{}", self.controller_journals()).into())
    }

    pub(crate) async fn reported(&self, machine: &str, since: Timestamp) -> Outcome<Status> {
        let is_newer = |status: &ControllerStatus| matches!(&status.report, ControllerReport::Reported { last_seen, .. } if *last_seen > since);
        self.controllers_until(|status| status.machines.get(machine).is_some_and(is_newer)).await
    }

    pub(crate) async fn started(&self, on: &Machine, component: &str, since: Timestamp) -> Outcome<String> {
        let address = component.parse::<Address>()?;
        let is_start = |event: &ContainerEvent| event.action == Action::Started && Component::read(Some(&event.labels)).is_some_and(|component| Address::from(&component) == address);
        let mut starts = pin!(on.docker.events(since).try_filter(|event| ready(is_start(event))));
        let started = timeout(WITHIN, starts.try_next()).await;
        let started = started.map_err(|elapsed| format!("{component} did not start on {}: {elapsed}\n{}", on.name(), self.controller_journals()))??;
        Ok(started.ok_or_else(|| format!("Docker of {} ended its events", on.name()))?.id)
    }

    pub(crate) async fn stop_controller(&self, on: &Machine, awaited: impl FnOnce()) -> Outcome {
        let unit = self.controller_unit();
        let state = async || Ok(on.state_of(&unit, "ActiveState")?);
        on.exec(&["systemctl", "stop", "--no-block", &unit])?;
        eventually(async || Ok((state().await? != "active").ok_or("the controller goes on")?)).await?;
        awaited();
        self.until(WITHIN, &state, |state| ["inactive", "failed"].contains(&state.as_str())).await.map(drop)
    }

    pub(crate) fn controller_unit(&self) -> String { format!("{RESOURCE_PREFIX}controller-{}.service", self.project) }
    pub(crate) fn controller_journals(&self) -> String { self.journals("controller-") }

    pub(crate) fn journals(&self, units: &str) -> String {
        let pattern = format!("{RESOURCE_PREFIX}{units}{}*", self.project);
        let journals = self.machines.iter().map(|machine| (machine.name(), machine.exec(&["journalctl", "--no-pager", "--lines=30", "--unit", &pattern]).unwrap_or_else(|error| error.to_string())));
        journals.map(|(machine, journal)| format!("{machine}:\n{journal}")).join("\n")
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
}
