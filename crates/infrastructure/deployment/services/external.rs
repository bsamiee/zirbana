use core::{net::IpAddr, num::NonZero, time::Duration};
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
use zirbana::values::{Supplier, View};
use zirbana_postgres::Connection;
use zirbana_postgres::connection::Tls;
use zirbana_provisioning::graph::Action;

use crate::DeploymentError;
use crate::accounts::Secrets;
use crate::changes::{DesiredAction, DesiredChange};
use crate::definition::values::{Suppliers, Values};
use crate::errors::refused;
use crate::host::progress::{Account, External};

// --- [VALUES] --------------------------------------------------------------------------

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [FIELDS]

struct Fields<'request> {
    of: &'request Address,
    values: BTreeMap<Property, SecretString>,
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
        let reading = self.text(Property::Authority).map(async |file| fs_err::tokio::read_to_string(file).await.map_err(|source| DeploymentError::from(source).during(format!("read `{file}`"))));
        OptionFuture::from(reading).await.transpose()
    }

    fn is_encrypted(&self) -> bool { self.text(Property::Tls) == Some("true") }

    fn is_unverified(&self) -> bool {
        let query = self.text(Property::Url).and_then(|address| address.split_once('?')).map_or("", |(_, query)| query);
        let parameters = form_urlencoded::parse(query.as_bytes()).collect::<BTreeMap<_, _>>();
        parameters.get("sslmode").is_some_and(|mode| mode == "require") && !parameters.contains_key("sslrootcert")
    }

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

    pub(crate) fn refused_tasks(&self) -> impl Iterator<Item = (Address, Refusal)> {
        let is_read = self.authority() == Some(SchemaAuthority::Read);
        let tasks = self.app.processes().filter(move |(_, process)| match &process.run {
            Trigger::Release => is_read,
            Trigger::Seed(database) => is_read && database == self.key,
            Trigger::Continuous | Trigger::Schedule(_) | Trigger::Manual => false,
        });
        tasks.map(move |(name, _)| {
            let reason = format!("`{}/process:{name}` could write to data of `{}`, so it does not run here", self.app.id, self.endpoint.owner);
            (Address::from(&self.app.id).child(Segment::Process(name.clone())), self.at.key("schema").refuse(reason))
        })
    }

    // --- [CHANGES]

    pub(crate) fn change(&self, view: View<'run>, shown: Option<&External>) -> DesiredChange {
        let ExternalEndpoint { owner, schema, account, .. } = self.endpoint;
        let work = json!({ "endpoint": shown.map(|shown| &shown.endpoint), "login": shown.map(|shown| &shown.login), "owner": owner, "account": account, "schema": schema });
        DesiredChange::new(self.address.clone(), DesiredAction::Step(Action::Check), work).needing(self.producers(view))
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
        Ok(Fields { of: &self.address, values: values.endpoint(self.app, self.key, suppliers)? })
    }

    pub(crate) fn describe(&self, values: Values<'run>, suppliers: &impl Suppliers) -> Result<External, DeploymentError> {
        let fields = self.fields(values, suppliers)?;
        let login = [Property::User, Property::AccessKeyId, Property::ClientId].into_iter().find_map(|property| fields.text(property)).map(str::to_owned);
        let endpoint = fields.endpoint().ok_or_else(|| refused(&self.address, "is bound to an endpoint without an address"))?;
        let account = self.endpoint.account.as_ref().map(|name| Account { name: name.to_string(), is_confirmed: false });
        let refused = self.refused_tasks().map(|(task, refusal)| (task, refusal.to_string())).collect();
        Ok(External { endpoint, login, owner: self.endpoint.owner.clone(), account, schema: self.authority(), changes: Vec::new(), refused })
    }

    pub(crate) fn observe(&self, values: Values<'run>, suppliers: &impl Suppliers) -> Result<Option<External>, DeploymentError> {
        self.refuse_reconcile()?;
        Ok(self.describe(values, suppliers).ok())
    }

    pub(crate) async fn settle(&self, values: Values<'run>, suppliers: &impl Suppliers, computer: &crate::host::Host, report: impl Fn(External)) -> Result<(), DeploymentError> {
        self.refuse_reconcile()?;
        let (current, fields) = (self.describe(values, suppliers)?, self.fields(values, suppliers)?);
        let account = OptionFuture::from(current.account.map(|account| self.confirmed(account, &fields, values, computer))).await.transpose()?;
        self.connect(&fields).await?;
        report(External { account, ..current });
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

    fn refuse_reconcile(&self) -> Result<(), Refusal> {
        match self.authority() {
            Some(SchemaAuthority::Reconcile) => {
                let reason = "cannot be `reconcile` yet, as no deployment changes the schema of a server elsewhere";
                Err(self.at.key("schema").refuse(format!("{reason}. State `read`, and apply the schema where `{}` runs the database", self.endpoint.owner)))
            }
            Some(SchemaAuthority::Read) | None => Ok(()),
        }
    }

    async fn connect(&self, fields: &Fields<'_>) -> Result<(), DeploymentError> {
        match self.request {
            Request::Postgres(_) => {
                let (host, port) = fields.server()?;
                let tls = match (fields.is_encrypted(), fields.authority().await?) {
                    (false, _) => Tls::Disabled,
                    (true, Some(authority)) => Tls::Verified { authority },
                    (true, None) if fields.is_unverified() => Tls::Require,
                    (true, None) => Tls::PublicRoots,
                };
                let [user, database] = [Property::User, Property::Database].try_map(|property| fields.required(property).map(ExposeSecret::expose_secret))?;
                let login = Connection { host: &host, port, tls: &tls, user, password: fields.required(Property::Password)?, database, .. };
                Ok(login.with_session(async |_| Ok(())).await?)
            }
            Request::Cache(_) | Request::Kv(_) => {
                let (host, port) = fields.server()?;
                let tls = match (fields.is_encrypted(), fields.authority().await?) {
                    (false, _) => zirbana_valkey::Tls::Disabled,
                    (true, None) => zirbana_valkey::Tls::Platform,
                    (true, Some(authority)) => zirbana_valkey::Tls::Authority(authority),
                };
                let login = (fields.required(Property::User)?.expose_secret(), fields.required(Property::Password)?);
                Ok(zirbana_valkey::Server::connect(&zirbana_valkey::Endpoint { host, port, tls }, login, CONNECT_TIMEOUT).await.map(drop)?)
            }
            Request::Bucket(_) | Request::Identity(_) | Request::Process(_) | Request::Queue(_) | Request::Receive(_) | Request::Stream(_) => Ok(()),
        }
    }
}
