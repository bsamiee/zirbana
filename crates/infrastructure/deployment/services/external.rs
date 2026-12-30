use core::{net::IpAddr, num::NonZero, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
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
use zirbana_docker::{Docker, Namespace};
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::postgres::installation;
use zirbana_postgres::connection::Tls;
use zirbana_postgres::docker::{self, EndpointPlan, EndpointSpec, Evaluation};
use zirbana_postgres::schema::Declaration;
use zirbana_postgres::schema::catalog::Compatibility;
use zirbana_postgres::{Connection, Hosting};
use zirbana_provisioning::graph::{Action, DataEffect, Interruption};
use zirbana_registry::PinnedImage;
use zirbana_valkey::{Server, ValkeyError};

use super::postgres::schemas::{DeclaredSchema, SchemaInput, SchemaInputs, applied, former, needed};
use super::postgres::{RESERVED_SCHEMAS, attributed, requested_extensions, server, unfit_version, written};
use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::changes::comparison::{Field, Reading};
use crate::changes::observation::{ObservedState, ResourceObservation};
use crate::changes::{DesiredAction, DesiredChange};
use crate::containers::pinned;
use crate::definition::values::{Suppliers, Values};
use crate::errors::refused;
use crate::host::Run;
use crate::host::progress::{Account, Current, External, Progress};
use crate::state::Snapshot;
use crate::state::work::databases::{DeclaredDatabase, Endpoint, EndpointConnection};
use crate::state::work::observed::{self, Observed, SchemaChange};

// --- [VALUES] --------------------------------------------------------------------------

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FIELDS]

struct Fields<'request> {
    of: &'request Address,
    values: BTreeMap<Property, SecretString>,
    certificates: BTreeMap<String, String>,
}

impl Fields<'_> {
    fn text(&self, property: Property) -> Option<&str> { self.values.get(&property).map(ExposeSecret::expose_secret) }

    fn required(&self, property: Property) -> Result<&SecretString, DeploymentError> {
        self.values.get(&property).ok_or_else(|| refused(self.of, format!("is bound to an endpoint without `{}`", property.member())))
    }

    fn server(&self) -> Result<(Host<String>, NonZero<u16>), DeploymentError> {
        let [host, port] = [Property::Host, Property::Port].try_map(|property| self.required(property).map(ExposeSecret::expose_secret))?;
        let parsed = match host.parse::<IpAddr>() {
            Ok(IpAddr::V4(address)) => Ok(Host::Ipv4(address)),
            Ok(IpAddr::V6(address)) => Ok(Host::Ipv6(address)),
            Err(_) => Host::parse(host),
        };
        let parsed = parsed.map_err(|source| refused(self.of, format!("is bound to the unusable host `{host}`: {source}")))?;
        Ok((parsed, port.parse().map_err(|_| refused(self.of, format!("is bound to the unusable port `{port}`")))?))
    }

    async fn authority(&self) -> Result<Option<String>, DeploymentError> {
        let reading = self.text(Property::Authority).map(async |file| match self.certificates.get(file) {
            Some(certificate) => Ok(certificate.clone()),
            None => fs_err::tokio::read_to_string(file).await.map_err(|source| DeploymentError::from(source).during(format!("read `{file}`"))),
        });
        OptionFuture::from(reading).await.transpose()
    }

    fn is_encrypted(&self) -> bool { self.text(Property::Tls) == Some("true") }

    fn parameters(&self) -> BTreeMap<Cow<'_, str>, Cow<'_, str>> {
        let query = self.text(Property::Url).and_then(|address| address.split_once('?')).map_or("", |(_, query)| query);
        form_urlencoded::parse(query.as_bytes()).collect()
    }

    fn ssl_mode(&self) -> Option<Cow<'_, str>> { self.parameters().remove("sslmode") }

    fn is_unverified(&self) -> bool { self.ssl_mode().is_some_and(|mode| mode == "require") && !self.parameters().contains_key("sslrootcert") }

    fn endpoint(&self) -> Option<String> {
        let server = self.text(Property::Endpoint).or_else(|| self.text(Property::Issuer)).map(str::to_owned);
        let server = server.or_else(|| self.server().ok().map(|(host, port)| format!("{host}:{port}")))?;
        let object = self.text(Property::Database).or_else(|| self.text(Property::Bucket));
        Some(object.map_or_else(|| server.clone(), |object| format!("{}/{object}", server.trim_end_matches('/'))))
    }
}

// --- [REQUESTS]

#[derive(Debug, Clone)]
pub(crate) struct ExternalRequest<'run> {
    pub(crate) address: Address,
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
                Some(Self { address: app.address(key)?, app, key, request, endpoint, at })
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

    pub(crate) fn change(&self, view: View<'run>, shown: Option<&External>, schemas: &SchemaInputs) -> DesiredChange {
        let ExternalEndpoint { owner, account, .. } = self.endpoint;
        let declared = self.reconciled().map(|database| DeclaredDatabase {
            extensions: database.extensions.clone(),
            settings: database.settings.clone(),
            structure: self.app.structure(database),
            schema: schemas.at_endpoint(&self.address).map(SchemaInput::digest),
        });
        let connection = shown.map(|External { endpoint, login, .. }| EndpointConnection { endpoint: endpoint.clone(), login: login.clone() });
        let work = Endpoint { connection, owner: owner.clone(), account: account.clone(), declared };
        DesiredChange::new(self.address.clone(), DesiredAction::Step(Action::Check), work.into()).needing(self.producers(view))
    }

    fn producers(&self, view: View<'run>) -> BTreeSet<Address> {
        let app = view.program(&Address::from(&self.app.id));
        let inputs = app.iter().flat_map(|program| &program.inputs).filter(|input| matches!(input.destination, Destination::Connection(_, key, _) if key == self.key));
        let producers = inputs.flat_map(|input| input.content.fields()).filter_map(|field| match field.supplier {
            Supplier::Connection { app, key, .. } => app.address(key),
            Supplier::Process(address) | Supplier::Container(address) => Some(address.clone()),
            Supplier::Machine(_) | Supplier::Route(_) | Supplier::Granted(_) => None,
        });
        producers.collect()
    }

    // --- [ENDPOINT]

    fn fields(&self, values: Values<'run>, suppliers: &impl Suppliers) -> Result<Fields<'_>, DeploymentError> {
        let (values, certificates) = values.endpoint(self.app, self.key, suppliers)?;
        Ok(Fields { of: &self.address, values, certificates })
    }

    pub(crate) fn describe(&self, values: Values<'run>, suppliers: &impl Suppliers) -> Result<External, DeploymentError> {
        let fields = self.fields(values, suppliers)?;
        let login = [Property::User, Property::AccessKeyId, Property::ClientId].into_iter().find_map(|property| fields.text(property)).map(str::to_owned);
        let endpoint = fields.endpoint().ok_or_else(|| refused(&self.address, "is bound to an endpoint without an address"))?;
        let account = self.endpoint.account.as_ref().map(|name| Account { name: name.to_string(), is_confirmed: false });
        let refused = self.refused_tasks().map(|(task, refusal)| (task, refusal.to_string())).collect();
        Ok(External { endpoint, login, owner: self.endpoint.owner.clone(), account, schema: self.authority(), changes: Vec::new(), denied_prefix: None, refused })
    }

    // --- [SCHEMA]

    pub(crate) async fn compare(
        &self,
        values: Values<'run>,
        suppliers: &impl Suppliers,
        engine: (&Docker, &Namespace),
        (schemas, state): (&SchemaInputs, &Snapshot),
    ) -> Result<(EndpointPlan, ResourceObservation), DeploymentError> {
        let Some(Postgres { extensions, settings, structure, .. }) = self.reconciled() else { return Ok((EndpointPlan::default(), ObservedState::Current.into())) };
        let fields = self.fields(values, suppliers)?;
        let input = schemas.at_endpoint(&self.address);
        let needed_versions = needed(state, &self.address).into_iter().chain(input.and_then(SchemaInput::returning).cloned()).collect::<BTreeSet<_>>();
        let former_versions = former(state, &self.address);
        let (extensions, settings) = (requested_extensions(extensions), written(settings));
        let schema = match input {
            Some(SchemaInput::Captured(captured)) => Some(Declaration { needed_versions: &needed_versions, former_versions: &former_versions, ..captured.declared() }),
            Some(SchemaInput::Applied { .. }) | None => None,
        };
        let spec = EndpointSpec { extensions: &extensions, settings: &settings, schema };
        let plan = self.with_database(&fields, engine, async |database| database.plan(&spec).await.map_err(|failure| attributed(failure, &self.address))).await?;
        let compatibility = match &plan.schema {
            Some(approved) => approved.compatibility().clone(),
            None if needed_versions.is_empty() => BTreeMap::new(),
            None => self.compatibility(values, suppliers, &needed_versions).await?,
        };
        let proposal = plan.schema.as_ref().filter(|proposal| proposal.has_changes());
        let differs = [("extensions", !plan.extensions.is_empty()), ("settings", plan.settings.is_some()), ("schema", proposal.is_some())];
        let differs = differs.into_iter().filter(|(_, is_changed)| *is_changed).map(|(part, _)| part.to_owned()).collect::<BTreeSet<_>>();
        let schema = (!differs.is_empty()).then(|| observed::Schema::Changes { first: None, readers: None, change: Box::new(SchemaChange::from(&plan)) });
        let (interruption, data) = schema.as_ref().map_or((Interruption::None, DataEffect::Retained), |schema| schema.effects(structure.as_ref()));
        let is_upgraded = plan.extensions.iter().any(|change| change.installed.is_some());
        let catalog = proposal.and_then(|proposal| {
            let declared = json!(proposal.steps.changes.target);
            let recorded = if applied(state, &self.address) == Some(proposal.version.as_str()) { declared.clone().into() } else { Reading::Unknown };
            Field::compared("schema.catalog", [declared.into(), recorded, json!(proposal.live).into()])
        });
        let found = observed::Database { schema, compatibility, ..observed::Database::default() };
        let observation = ResourceObservation {
            effects: Some((if is_upgraded { Interruption::Unknown } else { interruption }, data)),
            fields: BTreeMap::from([(None, catalog.into_iter().collect())]),
            observed: (found != observed::Database::default()).then_some(Observed::Database(found)),
            ..ObservedState::from(differs).into()
        };
        Ok((plan, observation))
    }

    pub(crate) async fn compatibility(&self, values: Values<'run>, suppliers: &impl Suppliers, versions: &BTreeSet<String>) -> Result<BTreeMap<String, Compatibility>, DeploymentError> {
        self.with_login(&self.fields(values, suppliers)?, async |login| Ok(administered(login).schema_compatibility(login.database, versions).await?)).await
    }

    pub(crate) async fn require_version(&self, values: Values<'run>, suppliers: &impl Suppliers, version: &str) -> Result<(), DeploymentError> {
        let fields = self.fields(values, suppliers)?;
        self.with_login(&fields, async |login| unfit_version(&administered(login), (&self.address, login.database), version).await.map_or(Ok(()), Err)).await
    }

    pub(crate) async fn apply(&self, run: &Run, values: Values<'run>, suppliers: &impl Suppliers, engine: (&Docker, &Namespace), plan: &EndpointPlan) -> Result<(), DeploymentError> {
        let observer = run.schema_observer(&self.address);
        self.with_database(&self.fields(values, suppliers)?, engine, async |database| database.apply(plan, &observer).await.map_err(|failure| attributed(failure, &self.address))).await
    }

    async fn with_database<T>(
        &self,
        fields: &Fields<'_>,
        (docker, namespace): (&Docker, &Namespace),
        work: impl AsyncFnOnce(docker::Endpoint<'_>) -> Result<T, DeploymentError>,
    ) -> Result<T, DeploymentError> {
        let image = self.image()?;
        self.with_login(fields, async |login| work(docker::Endpoint { login, evaluation: Evaluation { docker, namespace, image: &image }, reserved_schemas: RESERVED_SCHEMAS }).await).await
    }

    async fn with_login<T>(&self, fields: &Fields<'_>, work: impl AsyncFnOnce(Connection<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let (host, port) = fields.server()?;
        let tls = match (fields.is_encrypted(), fields.authority().await?) {
            (false, _) => Tls::Disabled,
            (true, Some(authority)) if fields.ssl_mode().is_some_and(|mode| mode == "verify-ca") => Tls::Server(authority),
            (true, Some(authority)) => Tls::Authority(authority),
            (true, None) if fields.is_unverified() => Tls::Require,
            (true, None) => Tls::PublicRoots,
        };
        let [user, database] = [Property::User, Property::Database].try_map(|property| fields.required(property).map(ExposeSecret::expose_secret))?;
        work(Connection { host: &host, port, tls: &tls, user, password: fields.required(Property::Password)?, database, .. }).await
    }

    // --- [CONNECTION]

    pub(crate) async fn settle(
        &self,
        run: &Run,
        values: Values<'run>,
        suppliers: &impl Suppliers,
        computer: &crate::host::Host,
        engine: Option<(&Docker, &Namespace)>,
        (schemas, state): (&SchemaInputs, &Snapshot),
    ) -> Result<(), DeploymentError> {
        let (current, fields) = (self.describe(values, suppliers)?, self.fields(values, suppliers)?);
        let account = OptionFuture::from(current.account.map(|account| self.confirmed(account, &fields, values, computer))).await.transpose()?;
        let denied_prefix = self.connect(&fields).await?;
        let current = External { account, denied_prefix, ..current };
        let report = |current| run.progressed(Progress::Current { address: self.address.clone(), current: Current::External(current) });
        let reconciling = self.reconciled().map(async |_| {
            let engine = engine.ok_or(DeploymentError::Unresolved("a local Docker engine, which compares the declared schema"))?;
            let (plan, _) = self.compare(values, suppliers, engine, (schemas, state)).await?;
            if plan.is_empty() {
                return Ok(());
            }
            report(External { changes: plan.statements().collect(), ..current.clone() });
            self.apply(run, values, suppliers, engine, &plan).await
        });
        OptionFuture::from(reconciling).await.transpose()?;
        report(current);
        Ok(())
    }

    async fn confirmed(&self, account: Account, fields: &Fields<'_>, values: Values<'run>, computer: &crate::host::Host) -> Result<Account, DeploymentError> {
        let Ok((host, _)) = fields.server() else { return Ok(account) };
        let found = async {
            let accounts = Secrets::suppliers(values.document, values.environment, computer).await?.accounts();
            accounts.holder(&host, &account.name).await
        };
        let holder = found.await.unwrap_or_else(|failure| {
            tracing::warn!(error = %Report::new(failure), %host, "cannot look up the account behind this endpoint");
            None
        });
        match holder {
            None => Ok(account),
            Some(holder) if holder.eq_ignore_ascii_case(&account.name) => Ok(Account { is_confirmed: true, ..account }),
            Some(holder) => Err(self.at.key("account").refuse(format!("names `{}`, while `{host}` stands in `{holder}`", account.name)).into()),
        }
    }

    async fn connect(&self, fields: &Fields<'_>) -> Result<Option<String>, DeploymentError> {
        match self.request {
            Request::Postgres(_) => self.with_login(fields, async |login| Ok(login.with_session(async |_| Ok(None)).await?)).await,
            Request::Cache(_) | Request::Kv(_) => {
                let (host, port) = fields.server()?;
                let tls = match (fields.is_encrypted(), fields.authority().await?) {
                    (false, _) => zirbana_valkey::Tls::Disabled,
                    (true, None) => zirbana_valkey::Tls::Platform,
                    (true, Some(authority)) => zirbana_valkey::Tls::Authority(authority),
                };
                let login = (fields.required(Property::User)?.expose_secret(), fields.required(Property::Password)?);
                let server = Server::connect(&zirbana_valkey::Endpoint { host, port, tls }, login.into(), CONNECT_TIMEOUT).await?;
                match server.check_prefix(fields.text(Property::Prefix).unwrap_or_default()).await {
                    Err(ValkeyError::Prefix { prefix, .. }) => Ok(Some(prefix)),
                    checked => Ok(checked.map(|()| None)?),
                }
            }
            Request::Bucket(_) | Request::Identity(_) | Request::Process(_) | Request::Queue(_) | Request::Receive(_) | Request::Stream(_) => Ok(None),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn administered(login: Connection<'_>) -> zirbana_postgres::Server<'_> { zirbana_postgres::Server { owner: login.user, ..server(login, Hosting::Managed, NonZero::<usize>::MIN) } }
