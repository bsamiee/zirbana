use core::{mem, num::NonZero, time::Duration};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use secrecy::{ExposeSecret, SecretString};
use url::{Host, form_urlencoded};
use zirbana::View;
use zirbana::app::App;
use zirbana::app::process::Trigger;
use zirbana::errors::Site;
use zirbana::overrides::{ExternalEndpoint, SchemaAuthority};
use zirbana::program::Destination;
use zirbana::reference::{Address, Origin};
use zirbana::resource::connection::Property;
use zirbana::resource::postgres::{Limits, Postgres, Structure};
use zirbana::resource::{self, Request};
use zirbana::values::Supplier;
use zirbana_docker::ProjectClient;
use zirbana_placement::catalog::postgres_image;
use zirbana_placement::postgres::installation;
use zirbana_placement::services::{DatabaseShare, Share, ShareKind};
use zirbana_postgres::databases::{Acquisition, Contents, DatabasePlan, Prepared, UndeclaredSettings};
use zirbana_postgres::installation::RoleNames;
use zirbana_postgres::schema::catalog::Compatibility;
use zirbana_postgres::schema::execution::Review;
use zirbana_postgres::{Connection, DatabaseSpec, Hosting, ServerSpec};
use zirbana_provisioning::desired::Desired;
use zirbana_provisioning::graph::Action;
use zirbana_reachability::paths::{Transport, Trust, ip_host};
use zirbana_valkey::{Login, Server, ValkeyError};

use super::postgres::schemas::{DeclaredSchema, SchemaInput, SchemaInputs};
use super::postgres::{DatabaseRequest, attributed, require_schema_version, server};
use crate::changes::observation::ResourceObservation;
use crate::containers::pinned;
use crate::definition::values::Suppliers;
use crate::errors::refused;
use crate::host::progress::{Account, Current, External, Progress};
use crate::notes::Note;
use crate::operator::Context;
use crate::state::Snapshot;
use crate::state::work::databases::Endpoint;
use crate::state::work::{Infrastructure, observed};
use crate::{DeploymentError, during};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct ExternalRequest<'run> {
    pub(crate) address: Address,
    view: View<'run>,
    connection: resource::connection::Connection<'run>,
    endpoint: &'run ExternalEndpoint,
    at: Site,
}

impl<'run> ExternalRequest<'run> {
    pub(crate) fn declared(view: &View<'run>) -> impl Iterator<Item = Self> {
        view.apps().flat_map(App::connections).filter(|connection| !matches!(connection.request, Request::Process(_))).filter_map(move |connection| {
            let (at, endpoint) = view.endpoint(connection)?;
            Some(Self { address: connection.address(), view: view.clone(), connection, endpoint, at })
        })
    }

    pub(crate) fn reconciled(&self) -> Option<&'run Postgres> { self.connection.request.try_as_postgres_ref().filter(|_| self.endpoint.schema == SchemaAuthority::Reconcile) }

    pub(crate) fn schema(&self) -> Option<DeclaredSchema<'run>> {
        let declared = self.reconciled()?;
        let structure = Cow::Owned(self.connection.app.structure(declared)?);
        let requested = installation([(self.connection.key.as_ref(), &declared.extensions)]).map_err(|source| refused(&self.address, source.to_string()));
        Some(DeclaredSchema { owner: self.address.clone(), structure, image: requested.map(|requested| pinned(postgres_image(&requested))) })
    }

    pub(crate) fn refused_tasks(&self) -> impl Iterator<Item = (Address, Note)> {
        let is_read = self.authority() == Some(SchemaAuthority::Read);
        let tasks = self.connection.app.processes().filter(move |process| match &process.run {
            Trigger::Release => is_read,
            Trigger::Seed(database) => database == self.connection.key,
            Trigger::Continuous | Trigger::Schedule(_) | Trigger::Manual => false,
        });
        tasks.map(move |process| {
            let (task, endpoint) = (process.address(), self.address.clone());
            (task.clone(), if is_read { Note::ReadOnlyTask { task, endpoint } } else { Note::LeftOutSeed { task, endpoint } })
        })
    }

    pub(crate) fn notes(&self) -> impl Iterator<Item = Note> {
        let tables = self.reconciled().and_then(|declared| declared.structure.as_ref()).map(Structure::partitioned).filter(|tables| !tables.is_empty());
        let partitioned = tables.map(|tables| Note::PartitionsByApply { endpoint: self.address.clone(), tables: tables.keys().map(ToString::to_string).collect() });
        self.refused_tasks().map(|(_, refused)| refused).chain(partitioned)
    }

    pub(crate) fn change(&self, context: &Context<'_>, suppliers: &impl Suppliers, schemas: &SchemaInputs) -> Desired<Infrastructure> {
        let ExternalEndpoint { owner, account, .. } = self.endpoint;
        let shown = self.resolve(context, suppliers).and_then(|endpoint| endpoint.describe()).ok();
        let (endpoint, login) = shown.map(|External { endpoint, login, .. }| (endpoint, login)).unzip();
        let app = self.view.program(&Address::from(&self.connection.app.id));
        let inputs = app.iter().flat_map(|program| &program.inputs).filter(|input| matches!(input.destination, Destination::Connection(connection, _) if connection.key == self.connection.key));
        let producers = inputs.flat_map(|input| input.content.fields()).filter_map(|field| match field.supplier {
            Supplier::Connection(connection) => Some(connection.address()),
            Supplier::Process { address, .. } | Supplier::Container(address) => Some(address.clone()),
            Supplier::Machine { .. } | Supplier::Computer | Supplier::Route { .. } | Supplier::Granted(_) => None,
        });
        let work = Endpoint {
            address: endpoint,
            login: login.flatten(),
            owner: owner.clone(),
            account: account.clone(),
            declared: self.database(),
            schema: schemas.get(&self.address).map(SchemaInput::digest),
        };
        Desired { work: work.into(), ..Desired::<Infrastructure>::step(self.address.clone(), Action::Check) }.needing(producers)
    }

    pub(crate) fn resolve<'resolved>(&'resolved self, context: &'resolved Context<'resolved>, suppliers: &impl Suppliers) -> Result<ResolvedEndpoint<'resolved>, DeploymentError> {
        let (values, certificates) = context.values().endpoint(self.connection, suppliers)?;
        Ok(ResolvedEndpoint { request: self, context, values, certificates })
    }

    fn authority(&self) -> Option<SchemaAuthority> { self.connection.request.try_as_postgres_ref().map(|_| self.endpoint.schema) }

    fn database(&self) -> Option<DatabaseShare> {
        let ordered = DatabaseShare::ordered(self.connection.app, self.reconciled()?);
        Some(DatabaseShare { max_staleness: None, limits: Limits { .. }, ..ordered })
    }
}

pub(crate) struct ResolvedEndpoint<'run> {
    request: &'run ExternalRequest<'run>,
    context: &'run Context<'run>,
    values: BTreeMap<Property, SecretString>,
    certificates: BTreeMap<String, String>,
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

    // --- [SCHEMA]

    pub(crate) async fn compare(&self, docker: &ProjectClient, schemas: &SchemaInputs, state: &Snapshot) -> Result<ResourceObservation, DeploymentError> {
        self.reconcile(docker, schemas, state, None).await
    }

    pub(crate) async fn compatibility(&self, versions: &BTreeSet<String>) -> Result<BTreeMap<String, Compatibility>, DeploymentError> {
        self.with_login(async |login| Ok(administered(login).schema_compatibility(login.database, versions).await?)).await
    }

    pub(crate) async fn require_version(&self, version: &str) -> Result<(), DeploymentError> {
        self.with_login(async |login| require_schema_version(&administered(login), &self.request.address, login.database, version).await).await
    }

    pub(crate) async fn apply(&self, docker: &ProjectClient, mut schemas: SchemaInputs, state: &Snapshot, planned: Option<&observed::Schema>) -> Result<(), DeploymentError> {
        let address = &self.request.address;
        let (statements, change) = if let Some(observed::Schema::Changes { preparation, change, .. }) = planned { (preparation.as_slice(), change.as_ref()) } else { (&[][..], None) };
        schemas.review(|owner| Ok((owner == address).then(|| change.cloned().map_or(Review::Unchanged, Review::Changes))))?;
        let admit = |planned: &DatabasePlan<'_>| {
            let unplanned = planned.preparation.iter().find(|statement| !statements.contains(statement));
            unplanned.map_or(Ok(()), |statement| Err(refused(address, format!("needs `{statement}` since it was planned. Run `apply` again"))))
        };
        self.reconcile(docker, &schemas, state, Some(&admit)).await.map(drop)
    }

    async fn reconcile(
        &self,
        docker: &ProjectClient,
        schemas: &SchemaInputs,
        state: &Snapshot,
        admit: Option<&dyn Fn(&DatabasePlan<'_>) -> Result<(), DeploymentError>>,
    ) -> Result<ResourceObservation, DeploymentError> {
        let address = &self.request.address;
        let reconciling = async |login: Connection<'_>| {
            let (owner, native_name) = (address.clone(), login.database.to_owned());
            let share = self.request.database().map(|database| Share { owner, native_name, origin: Origin::Create, kind: ShareKind::Database(database), replicas: 0 });
            let declared = share.as_ref().and_then(|share| DatabaseRequest::new(share, state)).ok_or_else(|| refused(address, "declares nothing that this environment may change"))?;
            let request = DatabaseRequest { roles: RoleNames::single(login.user), schema: schemas.get(address), ..declared };
            let contents = Contents { undeclared_settings: UndeclaredSettings::Keep, ..request.contents(Some(docker)) };
            let database = DatabaseSpec { name: login.database, roles: &request.roles, acquisition: Acquisition::Contents(contents), .. };
            let server = administered(login);
            let mut plan = server.plan(&ServerSpec { databases: vec![database], credentials: BTreeMap::from([(login.user, login.password)]), .. }).await?;
            let settled = |failures: BTreeMap<_, _>| DeploymentError::all(failures.into_values().map(|failure| attributed(failure, address)));
            settled(mem::take(&mut plan.refused))?;
            let observation = request.observation(&plan, request.compatibility(&server, &plan).await?);
            if let Some((admit, planned)) = admit.zip(plan.databases.values().find(|planned| !planned.is_empty())) {
                admit(planned)?;
                let observer = self.context.run.schema_observer(address);
                settled(server.apply_with(&plan, async |prepared: Prepared<'_>| prepared.change_schema(&observer).await).await)?;
            }
            Ok(observation)
        };
        self.with_login(reconciling).await
    }

    // --- [CONNECTION]

    pub(crate) async fn settle(&self, docker: Option<&ProjectClient>, schemas: &SchemaInputs, state: &Snapshot) -> Result<(), DeploymentError> {
        let current = self.describe()?;
        let account = match (current.account, self.server()) {
            (Some(account), Ok((host, _))) => {
                let holder = self.context.accounts.holder(&host, &account.name).await.unwrap_or_else(|failure| {
                    tracing::warn!(error = %failure, %host, "cannot look up the account behind this endpoint");
                    None
                });
                let is_confirmed = holder.as_ref().is_some_and(|holder| holder.eq_ignore_ascii_case(&account.name));
                let other = holder.filter(|_| !is_confirmed);
                other.map_or(Ok(()), |holder| Err(self.request.at.key("account").refuse(format!("names `{}`, while `{host}` stands in `{holder}`", account.name))))?;
                Some(Account { is_confirmed, ..account })
            }
            (account, _) => account,
        };
        let current = External { account, denied_prefix: self.connect().await?, ..current };
        let report = |current| self.context.run.progressed(Progress::Current { address: self.request.address.clone(), current: Current::External(current) });
        if self.request.reconciled().is_some() {
            let docker = docker.ok_or(DeploymentError::unresolved("a local Docker engine, which compares the declared schema"))?;
            let announce = |planned: &DatabasePlan<'_>| {
                let changes = planned.preparation.iter().cloned().chain(planned.schema.iter().flat_map(|schema| schema.statements())).collect();
                report(External { changes, ..current.clone() });
                Ok(())
            };
            self.reconcile(docker, schemas, state, Some(&announce)).await?;
        }
        report(current);
        Ok(())
    }

    // --- [SESSIONS]

    async fn with_login<T>(&self, work: impl AsyncFnOnce(Connection<'_>) -> Result<T, DeploymentError>) -> Result<T, DeploymentError> {
        let ((host, port), tls) = (self.server()?, self.transport().await?);
        let [user, database] = [Property::User, Property::Database].try_map(|property| self.required(property).map(ExposeSecret::expose_secret))?;
        work(Connection { host: &host, port, tls: &tls, user, password: self.required(Property::Password)?, database, .. }).await
    }

    async fn connect(&self) -> Result<Option<String>, DeploymentError> {
        const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
        match self.request.connection.request {
            Request::Postgres(_) => self.with_login(async |login| Ok(login.with_session(async |_| Ok(None)).await?)).await,
            Request::Cache(_) | Request::Kv(_) => {
                let (host, port) = self.server()?;
                let login = Login { user: self.required(Property::User)?.expose_secret(), password: self.required(Property::Password)? };
                let server = Server::connect(&zirbana_valkey::Endpoint { host, port, transport: self.transport().await? }, login, CONNECT_TIMEOUT).await?;
                match server.check_prefix(self.text(Property::Prefix).unwrap_or_default()).await {
                    Err(ValkeyError::Prefix { prefix, .. }) => Ok(Some(prefix)),
                    checked => Ok(checked.map(|()| None)?),
                }
            }
            Request::Bucket(_) | Request::Identity(_) | Request::Process(_) | Request::Queue(_) | Request::Receive(_) | Request::Stream(_) => Ok(None),
        }
    }

    // --- [VALUES]

    fn text(&self, property: Property) -> Option<&str> { self.values.get(&property).map(ExposeSecret::expose_secret) }

    fn required(&self, property: Property) -> Result<&SecretString, DeploymentError> {
        self.values.get(&property).ok_or_else(|| refused(&self.request.address, format!("is bound to an endpoint without `{}`", property.member())))
    }

    fn server(&self) -> Result<(Host<String>, NonZero<u16>), DeploymentError> {
        let [host, port] = [Property::Host, Property::Port].try_map(|property| self.required(property).map(ExposeSecret::expose_secret))?;
        let refuse = |reason: String| refused(&self.request.address, format!("is bound to the unusable {reason}"));
        let parsed = host.parse().map(ip_host).or_else(|_| Host::parse(host)).map_err(|source| refuse(format!("host `{host}`: {source}")))?;
        Ok((parsed, port.parse().map_err(|_| refuse(format!("port `{port}`")))?))
    }

    async fn transport(&self) -> Result<Transport, DeploymentError> {
        let authority = match self.text(Property::Authority).map(|file| (file, self.certificates.get(file))) {
            None => None,
            Some((_, Some(certificate))) => Some(certificate.clone()),
            Some((file, None)) => Some(fs_err::tokio::read_to_string(file).await.map_err(during(format_args!("read `{file}`")))?),
        };
        let query = self.text(Property::Url).and_then(|address| address.split_once('?')).map_or("", |(_, query)| query);
        let parameters = form_urlencoded::parse(query.as_bytes()).collect::<BTreeMap<_, _>>();
        let trust = match (authority, parameters.get("sslmode").map(Cow::as_ref)) {
            (Some(authority), Some("verify-ca")) => Trust::Server(authority),
            (Some(authority), _) => Trust::Authority(authority),
            (None, Some("require")) if !parameters.contains_key("sslrootcert") => Trust::Unverified,
            (None, _) => Trust::Public,
        };
        Ok(if self.text(Property::Tls) == Some("true") { Transport::Tls(trust) } else { Transport::Plain })
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

const fn administered(login: Connection<'_>) -> zirbana_postgres::Server<'_> { zirbana_postgres::Server { owner: login.user, ..server(login, Hosting::Managed, NonZero::<usize>::MIN) } }
