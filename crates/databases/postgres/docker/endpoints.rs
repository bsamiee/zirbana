use core::num::NonZero;
use std::collections::{BTreeMap, BTreeSet};

use super::schema::{Evaluation, Existence, SchemaRequest};
use crate::connection::Connection;
use crate::databases::{Settings, UndeclaredSettings};
use crate::errors::PostgresError;
use crate::extensions::{self, ExtensionChange};
use crate::schema::Declaration;
use crate::schema::catalog::{Compatibility, Work};
use crate::schema::changes::{Mode, Step};
use crate::schema::execution::{Approved, Progress, change};
use crate::server::{Hosting, Server};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy)]
pub struct Endpoint<'run> {
    pub login: Connection<'run>,
    pub evaluation: Evaluation<'run>,
    pub reserved_schemas: &'run [&'run str] = &[],
}

#[derive(Debug, Clone, Copy)]
pub struct EndpointSpec<'spec> {
    pub extensions: &'spec BTreeMap<String, Option<String>> = const { &BTreeMap::new() },
    pub settings: &'spec BTreeMap<String, String> = const { &BTreeMap::new() },
    pub schema: Option<Declaration<'spec>> = None,
}

#[must_use = "A plan changes nothing until it is applied"]
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EndpointPlan {
    pub extensions: Vec<ExtensionChange>,
    pub settings: Option<String>,
    pub schema: Option<Approved>,
}

impl EndpointPlan {
    pub const fn is_empty(&self) -> bool { self.extensions.is_empty() && self.settings.is_none() && self.schema.is_none() }

    pub fn statements(&self) -> impl Iterator<Item = String> { self.preparation().into_iter().chain(self.schema.iter().flat_map(|approved| approved.statements())) }

    pub fn preparation(&self) -> Vec<String> { self.extensions.iter().map(ExtensionChange::statement).chain(self.settings.clone()).collect() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<'run> Endpoint<'run> {
    const fn server(&self) -> Server<'run> {
        Server { administrator: self.login, hosting: Hosting::Managed, owner: self.login.user, reserved_schemas: self.reserved_schemas, concurrency: NonZero::<usize>::MIN, .. }
    }

    pub async fn plan(&self, spec: &EndpointSpec<'_>) -> Result<EndpointPlan, PostgresError> {
        let (server, Connection { user, database, .. }) = (self.server(), self.login);
        let desired = Settings { declared: spec.settings, undeclared: UndeclaredSettings::Keep };
        let reading = server.with_session(database, async |connection| Ok((extensions::pending(&mut *connection, database, spec.extensions).await?, desired.changes(connection, database).await?)));
        let (extensions, settings) = reading.await?;
        let request = |declaration| SchemaRequest {
            database,
            existence: Existence::Adopted,
            evaluation: self.evaluation,
            owner: user,
            roles: vec![user],
            declaration,
            extensions: &extensions,
            settings: settings.as_ref().map(|_| desired),
        };
        let proposed = server.propose(spec.schema.map(request).into_iter().collect(), None).await;
        let schema = proposed.into_values().next().transpose()?.flatten();
        Ok(EndpointPlan { extensions, settings, schema })
    }

    pub async fn schema_compatibility(&self, versions: &BTreeSet<String>) -> Result<BTreeMap<String, Compatibility>, PostgresError> {
        self.server().schema_compatibility(self.login.database, versions).await
    }

    pub async fn apply(&self, plan: &EndpointPlan, report: &(dyn Fn(Progress<'_>) + Sync)) -> Result<(), PostgresError> {
        let (server, Connection { password, database, .. }) = (self.server(), self.login);
        let preparation = Some(plan.preparation()).filter(|statements| !statements.is_empty());
        match (&plan.schema, preparation) {
            (Some(approved), preparation) => {
                let preparation = preparation.map(|statements| Step { mode: Mode::Transaction(Work::Definition), statements, .. });
                server.settle_schema(approved, preparation.as_ref(), password, report).await
            }
            (None, Some(statements)) => server.with_session(database, async |connection| change(connection, database, &statements.join(";\n")).await).await,
            (None, None) => Ok(()),
        }
    }
}
