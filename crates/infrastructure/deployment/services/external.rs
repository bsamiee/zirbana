use core::{net::IpAddr, num::NonZero, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use secrecy::{ExposeSecret, SecretString};
use url::{Host, form_urlencoded};
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::errors::{Refusal, Site};
use zirbana::names::Key;
use zirbana::overrides::{ExternalEndpoint, SchemaAuthority};
use zirbana::program::Destination;
use zirbana::reference::{Address, Segment};
use zirbana::resource::Request;
use zirbana::resource::connection::Property;
use zirbana::resource::postgres::Postgres;
use zirbana::values::{Supplier, View};
use zirbana_docker::ProjectClient;
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::postgres::installation;
use zirbana_postgres::connection::Tls;
use zirbana_postgres::docker::{self, EndpointPlan, EndpointSpec, Evaluation};
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::schema::catalog::Compatibility;
use zirbana_postgres::{Connection, Hosting, PostgresError};
use zirbana_provisioning::desired::{Desired, ObservedState};
use zirbana_provisioning::graph::Action;
use zirbana_registry::PinnedImage;
use zirbana_valkey::{Server, ValkeyError};

use super::postgres::schemas::{DeclaredSchema, SchemaInput, SchemaInputs, applied, former, needed};
use super::postgres::{RESERVED_SCHEMAS, attributed, requested_extensions, server, unfit_version, written};
use crate::DeploymentError;
use crate::changes::comparison::Field;
use crate::changes::observation::ResourceObservation;
use crate::containers::pinned;
use crate::definition::values::Suppliers;
use crate::errors::refused;
use crate::host::progress::{Account, Current, External, Progress};
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::work::databases::{DeclaredDatabase, Endpoint, EndpointConnection};
use crate::state::work::{Infrastructure, observed};

// --- [VALUES] --------------------------------------------------------------------------

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [REQUESTS]

#[derive(Debug, Clone)]
pub(crate) struct ExternalRequest<'run> {
    pub(crate) address: Address,
    view: View<'run>,
    app: &'run App,
    key: &'run Key,
    request: &'run Request,
    endpoint: &'run ExternalEndpoint,
    at: Site,
}

impl<'run> ExternalRequest<'run> {
    pub(crate) fn declared(view: View<'run>) -> impl Iterator<Item = Self> {
        view.apps().flat_map(move |app| {
            app.resources.iter().filter(|(_, request)| !matches!(request, Request::Process(_))).filter_map(move |(key, request)| {
                let (at, endpoint) = view.endpoint(app, key)?;
                Some(Self { address: app.address(key)?, view, app, key, request, endpoint, at })
            })
        })
    }

    fn authority(&self) -> Option<SchemaAuthority> { self.request.try_as_postgres_ref().map(|_| self.endpoint.schema) }

    pub(crate) fn reconciled(&self) -> Option<&'run Postgres> { self.request.try_as_postgres_ref().filter(|_| self.endpoint.schema == SchemaAuthority::Reconcile) }

    pub(crate) fn schema(&self) -> Option<DeclaredSchema<'run>> {
        let structure = Cow::Owned(self.app.structure(self.reconciled()?)?);
        Some(DeclaredSchema { owner: self.address.clone(), instance: None, database: self.key.as_ref(), structure, image: self.image() })
    }

    fn image(&self) -> Result<PinnedImage, DeploymentError> {
        let requested = installation(self.reconciled().map(|database| (self.key.as_ref(), &database.extensions)));
        requested.map(|requested| pinned(postgres_image(&requested))).map_err(|source| refused(&self.address, source.to_string()))
    }

    pub(crate) fn refused_tasks(&self) -> impl Iterator<Item = (Address, Refusal)> {
        let is_read = self.authority() == Some(SchemaAuthority::Read);
        let tasks = self.app.processes().filter(move |(_, process)| match &process.run {
            Trigger::Release => is_read,
            Trigger::Seed(database) => database == self.key,
            Trigger::Continuous | Trigger::Schedule(_) | Trigger::Manual => false,
        });
        tasks.map(move |(name, _)| {
            let reason = if is_read { "could write to data" } else { "fills a new database, and this one is" };
            let reason = format!("`{}/process:{name}` {reason} of `{}`, so it does not run here", self.app.id, self.endpoint.owner);
            (Address::from(&self.app.id).child(Segment::Process(name.clone())), self.at.key("schema").refuse(reason))
        })
    }

    // --- [CHANGES]

    pub(crate) fn change(&self, shown: Option<&External>, schemas: &SchemaInputs) -> Desired<Infrastructure> {
        let ExternalEndpoint { owner, account, .. } = self.endpoint;
        let declared = self.reconciled().map(|database| DeclaredDatabase {
            extensions: database.extensions.clone(),
            settings: database.settings.clone(),
            structure: self.app.structure(database),
            schema: schemas.at_endpoint(&self.address).map(SchemaInput::digest),
        });
        let connection = shown.map(|External { endpoint, login, .. }| EndpointConnection { endpoint: endpoint.clone(), login: login.clone() });
        let work = Endpoint { connection, owner: owner.clone(), account: account.clone(), declared };
        Desired { work: work.into(), ..Desired::<Infrastructure>::step(self.address.clone(), Action::Check) }.needing(self.producers())
    }

    fn producers(&self) -> BTreeSet<Address> {
        let app = self.view.program(&Address::from(&self.app.id));
        let inputs = app.iter().flat_map(|program| &program.inputs).filter(|input| matches!(input.destination, Destination::Connection(_, key, _) if key == self.key));
        let producers = inputs.flat_map(|input| input.content.fields()).filter_map(|field| match field.supplier {
            Supplier::Connection { app, key, .. } => app.address(key),
            Supplier::Process(address) | Supplier::Container(address) => Some(address.clone()),
            Supplier::Machine(_) | Supplier::Route(_) | Supplier::Granted(_) => None,
        });
        producers.collect()
    }
}

// --- [ENDPOINTS]

pub(crate) struct ResolvedEndpoint<'run> {
    request: &'run ExternalRequest<'run>,
    context: &'run Context<'run>,
    values: BTreeMap<Property, SecretString>,
    certificates: BTreeMap<String, String>,
}

impl ExternalRequest<'_> {
    pub(crate) fn resolve<'run>(&'run self, context: &'run Context<'run>, suppliers: &impl Suppliers) -> Result<ResolvedEndpoint<'run>, DeploymentError> {
        let (values, certificates) = context.values().endpoint(self.app, self.key, suppliers)?;
        Ok(ResolvedEndpoint { request: self, context, values, certificates })
    }
}

impl ResolvedEndpoint<'_> {
    pub(crate) fn describe(&self) -> Result<External, DeploymentError> {
        let Self { request: ExternalRequest { address, endpoint: ExternalEndpoint { owner, account, .. }, .. }, .. } = self;
        let server = self.text(Property::Endpoint).or_else(|| self.text(Property::Issuer)).map(str::to_owned);
        let server = server.or_else(|| self.server().ok().map(|(host, port)| format!("{host}:{port}"))).ok_or_else(|| refused(address, "is bound to an endpoint without an address"))?;
        let object = self.text(Property::Database).or_else(|| self.text(Property::Bucket));
        Ok(External {
            endpoint: object.map_or_else(|| server.clone(), |object| format!("{}/{object}", server.trim_end_matches('/'))),
            login: [Property::User, Property::AccessKeyId, Property::ClientId].into_iter().find_map(|property| self.text(property)).map(str::to_owned),
            owner: owner.clone(),
            account: account.as_ref().map(|name| Account { name: name.to_string(), is_confirmed: false }),
            schema: self.request.authority(),
            changes: Vec::new(),
            denied_prefix: None,
            refused: self.request.refused_tasks().map(|(task, refusal)| (task, refusal.to_string())).collect(),
        })
    }

    // --- [VALUES]

    fn text(&self, property: Property) -> Option<&str> { self.values.get(&property).map(ExposeSecret::expose_secret) }

    fn required(&self, property: Property) -> Result<&SecretString, DeploymentError> {
        self.values.get(&property).ok_or_else(|| refused(&self.request.address, format!("is bound to an endpoint without `{}`", property.member())))
    }

    fn server(&self) -> Result<(Host<String>, NonZero<u16>), DeploymentError> {
        let [host, port] = [Property::Host, Property::Port].try_map(|property| self.required(property).map(ExposeSecret::expose_secret))?;
        let refuse = |reason: String| refused(&self.request.address, format!("is bound to the unusable {reason}"));
        let parsed = match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(address)) => Host::Ipv4(address),
            Ok(IpAddr::V6(address)) => Host::Ipv6(address),
            Err(_) => Host::parse(host).map_err(|source| refuse(format!("host `{host}`: {source}")))?,
        };
        Ok((parsed, port.parse().map_err(|_| refuse(format!("port `{port}`")))?))
    }

    async fn authority(&self) -> Result<Option<String>, DeploymentError> {
        match self.text(Property::Authority).map(|file| (file, self.certificates.get(file))) {
            None => Ok(None),
            Some((_, Some(certificate))) => Ok(Some(certificate.clone())),
            Some((file, None)) => fs_err::tokio::read_to_string(file).await.map(Some).map_err(|source| DeploymentError::from(source).during(format!("read `{file}`"))),
        }
    }

    fn is_encrypted(&self) -> bool { self.text(Property::Tls) == Some("true") }

    fn parameters(&self) -> BTreeMap<Cow<'_, str>, Cow<'_, str>> {
        let query = self.text(Property::Url).and_then(|address| address.split_once('?')).map_or("", |(_, query)| query);
        form_urlencoded::parse(query.as_bytes()).collect()
    }

    // --- [SESSIONS]

    async fn with_login<T>(&self, work: impl AsyncFnOnce(Connection<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let ((host, port), parameters) = (self.server()?, self.parameters());
        let tls = match (self.is_encrypted(), self.authority().await?, parameters.get("sslmode").map(Cow::as_ref)) {
            (false, ..) => Tls::Disabled,
            (true, Some(authority), Some("verify-ca")) => Tls::Server(authority),
            (true, Some(authority), _) => Tls::Authority(authority),
            (true, None, Some("require")) if !parameters.contains_key("sslrootcert") => Tls::Require,
            (true, None, _) => Tls::PublicRoots,
        };
        let [user, database] = [Property::User, Property::Database].try_map(|property| self.required(property).map(ExposeSecret::expose_secret))?;
        work(Connection { host: &host, port, tls: &tls, user, password: self.required(Property::Password)?, database, .. }).await
    }

    async fn with_database<T>(&self, docker: &ProjectClient, work: impl AsyncFnOnce(docker::Endpoint<'_>) -> Result<T, PostgresError>) -> Result<T, DeploymentError> {
        let image = self.request.image()?;
        let evaluation = Evaluation { docker, image: &image };
        let working =
            async |login: Connection<'_>| work(docker::Endpoint { login, evaluation, reserved_schemas: RESERVED_SCHEMAS }).await.map_err(|failure| attributed(failure, &self.request.address));
        self.with_login(working).await
    }

    async fn connect(&self) -> Result<Option<String>, DeploymentError> {
        match self.request.request {
            Request::Postgres(_) => self.with_login(async |login| Ok(login.with_session(async |_| Ok(None)).await?)).await,
            Request::Cache(_) | Request::Kv(_) => {
                let (host, port) = self.server()?;
                let tls = match (self.is_encrypted(), self.authority().await?) {
                    (false, _) => zirbana_valkey::Tls::Disabled,
                    (true, None) => zirbana_valkey::Tls::Platform,
                    (true, Some(authority)) => zirbana_valkey::Tls::Authority(authority),
                };
                let login = (self.required(Property::User)?.expose_secret(), self.required(Property::Password)?);
                let server = Server::connect(&zirbana_valkey::Endpoint { host, port, tls }, login.into(), CONNECT_TIMEOUT).await?;
                match server.check_prefix(self.text(Property::Prefix).unwrap_or_default()).await {
                    Err(ValkeyError::Prefix { prefix, .. }) => Ok(Some(prefix)),
                    checked => Ok(checked.map(|()| None)?),
                }
            }
            Request::Bucket(_) | Request::Identity(_) | Request::Process(_) | Request::Queue(_) | Request::Receive(_) | Request::Stream(_) => Ok(None),
        }
    }

    // --- [SCHEMA]

    pub(crate) async fn compare(&self, docker: &ProjectClient, schemas: &SchemaInputs, state: &Snapshot) -> Result<(EndpointPlan, ResourceObservation), DeploymentError> {
        let address = &self.request.address;
        let Some(Postgres { extensions, settings, structure, .. }) = self.request.reconciled() else { return Ok((EndpointPlan::default(), ObservedState::Current.into())) };
        let input = schemas.at_endpoint(address);
        let needed_versions = needed(state, address).into_iter().chain(input.and_then(SchemaInput::returning).cloned()).collect::<BTreeSet<_>>();
        let (former_versions, extensions, settings) = (former(state, address), requested_extensions(extensions), written(settings));
        let captured = input.and_then(SchemaInput::captured);
        let schema = captured.map(|captured| Declaration { needed_versions: &needed_versions, former_versions: &former_versions, ..captured.declared() });
        let spec = EndpointSpec { extensions: &extensions, settings: &settings, schema };
        let plan = self.with_database(docker, async |database| database.plan(&spec).await).await?;
        let compatibility = match &plan.schema {
            Some(approved) => approved.compatibility.clone(),
            None if needed_versions.is_empty() => BTreeMap::new(),
            None => self.compatibility(&needed_versions).await?,
        };
        let proposal = plan.schema.as_ref().filter(|proposal| proposal.has_changes());
        let differs = [("extensions", !plan.extensions.is_empty()), ("settings", plan.settings.is_some()), ("schema", proposal.is_some())];
        let differs = differs.into_iter().filter(|(_, is_changed)| *is_changed).map(|(part, _)| part.to_owned()).collect::<BTreeSet<_>>();
        let schema = (!differs.is_empty()).then(|| observed::Schema::Changes {
            first: None,
            readers: None,
            preparation: plan.preparation(),
            limitations: plan.schema.iter().flat_map(|approved| &approved.limitations).map(ToString::to_string).collect(),
            change: plan.schema.as_deref().cloned().map(Box::new),
        });
        let catalog = proposal.and_then(|proposal| {
            let recorded = (applied(state, address) == Some(proposal.version.as_str())).then_some(&proposal.target);
            Field::of("schema.catalog", &proposal.target, recorded, &proposal.live)
        });
        let is_upgraded = plan.extensions.iter().any(|change| change.installed.is_some());
        let observation = ResourceObservation::of_database(differs.into(), observed::Database { schema, compatibility, ..observed::Database::default() });
        Ok((plan, observation.with_effects(structure.as_ref(), is_upgraded).with_fields(catalog)))
    }

    pub(crate) async fn compatibility(&self, versions: &BTreeSet<String>) -> Result<BTreeMap<String, Compatibility>, DeploymentError> {
        self.with_login(async |login| Ok(administered(login).schema_compatibility(login.database, versions).await?)).await
    }

    pub(crate) async fn require_version(&self, version: &str) -> Result<(), DeploymentError> {
        self.with_login(async |login| unfit_version(&administered(login), &self.request.address, login.database, version).await.map_or(Ok(()), Err)).await
    }

    pub(crate) async fn apply(&self, docker: &ProjectClient, plan: &EndpointPlan) -> Result<(), DeploymentError> {
        let observer = self.context.run.schema_observer(&self.request.address);
        self.with_database(docker, async |database| database.apply(plan, &observer).await).await
    }

    // --- [CONNECTION]

    pub(crate) async fn settle(&self, docker: Option<&ProjectClient>, schemas: &SchemaInputs, state: &Snapshot) -> Result<(), DeploymentError> {
        let current = self.describe()?;
        let account = OptionFuture::from(current.account.map(|account| self.confirmed(account))).await.transpose()?;
        let current = External { account, denied_prefix: self.connect().await?, ..current };
        let report = |current| self.context.run.progressed(Progress::Current { address: self.request.address.clone(), current: Current::External(current) });
        if self.request.reconciled().is_some() {
            let docker = docker.ok_or(DeploymentError::Unresolved("a local Docker engine, which compares the declared schema"))?;
            let (plan, _) = self.compare(docker, schemas, state).await?;
            if !plan.is_empty() {
                report(External { changes: plan.statements().collect(), ..current.clone() });
                self.apply(docker, &plan).await?;
            }
        }
        report(current);
        Ok(())
    }

    async fn confirmed(&self, account: Account) -> Result<Account, DeploymentError> {
        let Ok((host, _)) = self.server() else { return Ok(account) };
        let holder = self.context.accounts.holder(&host, &account.name).await.unwrap_or_else(|failure| {
            tracing::warn!(error = %Report::new(failure), %host, "cannot look up the account behind this endpoint");
            None
        });
        match holder {
            None => Ok(account),
            Some(holder) if holder.eq_ignore_ascii_case(&account.name) => Ok(Account { is_confirmed: true, ..account }),
            Some(holder) => Err(self.request.at.key("account").refuse(format!("names `{}`, while `{host}` stands in `{holder}`", account.name)).into()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn administered(login: Connection<'_>) -> zirbana_postgres::Server<'_> { zirbana_postgres::Server { owner: login.user, ..server(login, Hosting::Managed, NonZero::<usize>::MIN) } }
