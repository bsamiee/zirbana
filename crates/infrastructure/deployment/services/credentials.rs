use futures::future::OptionFuture;
use secrecy::ExposeSecret;
use zirbana::app::process::Ready;
use zirbana_placement::services::Instance;
use zirbana_postgres::roles::{OpenTransactions, PoolerChanges};
use zirbana_valkey::Changes;

use super::postgres::queues::exchange::MessageExchange;
use super::{Administration, ServiceTarget, object_storage, valkey};
use crate::DeploymentError;
use crate::operator::Context;
use crate::state::record::{Engine, Login};
use crate::state::work::rotation::{Client, Credential, Direction, Replacement};
use crate::state::{Claim, Snapshot};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Issue,
    End(Direction),
}

impl Change {
    const fn sides<T>(self, replacement: &Replacement<T>) -> (&T, &T) {
        match self {
            Self::Issue => replacement.toward(Direction::Forward),
            Self::End(direction) => replacement.toward(direction),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceTarget<'_> {
    pub(crate) async fn change_administrator(self, login: &Replacement<Login>, change: Change) -> Result<(), DeploymentError> {
        let ((active, other), container, within) = (change.sides(login), self.container(), Ready::within().into());
        match (&self.stored.ownership()?.engine, change) {
            (Engine::Postgres(_), Change::Issue) => self.postgres()?.issue_administrator(other.into(), active.into()).await?,
            (Engine::Postgres(_), Change::End(_)) => self.postgres()?.retire_administrator(&other.user).await?,
            (Engine::KeyValue(_), Change::Issue) => valkey::server(self, &container)?.issue_administrator(other.into(), active.into(), within).await?,
            (Engine::KeyValue(_), Change::End(_)) => valkey::server(self, &container)?.retire_administrator(active.into(), &other.user, within).await?,
            (engine @ (Engine::ObjectStorage(_) | Engine::ReverseProxy), _) =>
                return Err(DeploymentError::Unsupported { target: self.stored.name.clone(), reason: format!("{engine} has no recorded administrator") }),
        }
        Ok(())
    }
}

impl Client {
    pub(crate) async fn change(&self, context: &Context<'_>, state: &Snapshot, target: ServiceTarget<'_>, change: Change) -> Result<(), DeploymentError> {
        match &self.credential {
            Credential::Postgres(_) => {
                let server = target.postgres()?;
                self.change_login(&server, change, async |changes| context.follow_routers(state, *target.stored, &server, changes).await).await
            }
            Credential::Valkey(login) => {
                let (active, other) = change.sides(login);
                if !self.dormant {
                    valkey::issue(target, &self.role, (&active.user, &active.password)).await?;
                }
                match change {
                    Change::Issue => Ok(()),
                    Change::End(_) => valkey::change(target, &Changes { users: [(other.user.as_str(), None)].into(), .. }).await,
                }
            }
            Credential::Bucket(key) => {
                let (active, other) = change.sides(key);
                let former = (change == Change::Issue).then(|| other.id.expose_secret());
                object_storage::rotate(target, (&self.role, &self.object), active.access(), former, self.dormant).await
            }
        }
    }

    pub(crate) async fn end_former(&self, context: &Context<'_>, state: &Snapshot, target: ServiceTarget<'_>) -> Result<(), DeploymentError> {
        self.change(context, state, target, Change::End(Direction::Forward)).await
    }

    pub(crate) async fn succeed(&self, context: &Context<'_>, state: &Snapshot, target: ServiceTarget<'_>) -> Result<(), DeploymentError> {
        self.change(context, state, target, Change::Issue).await?;
        self.end_former(context, state, target).await
    }

    async fn change_login(&self, server: &zirbana_postgres::Server<'_>, change: Change, follow: impl AsyncFnOnce(PoolerChanges) -> Result<(), DeploymentError>) -> Result<(), DeploymentError> {
        let Some(login) = self.login() else { return Ok(()) };
        let changes = match (change, login.issued()) {
            (Change::Issue, Some(next)) if !self.dormant => server.issue(&next.issued(&self.role)).await?,
            (Change::End(Direction::Forward), _) => server.retire_login(&self.role, &login.former.user, (!self.dormant).then_some(&login.next.password)).await?,
            (Change::End(Direction::Back), Some(next)) => server.remove_login(&next.user, OpenTransactions::Await).await?,
            (Change::Issue, _) | (Change::End(Direction::Back), None) => return Ok(()),
        };
        follow(changes).await
    }
}

impl Administration<'_> {
    pub(crate) async fn change_logins<P>(&self, claim: &Claim, clients: &[Client], change: Change, serving: Option<(&Instance<P>, &MessageExchange)>) -> Result<(), DeploymentError> {
        for client in clients {
            claim.admit().await?;
            client.change_login(self, change, async |changes| Ok(self.follow(changes).await?)).await?;
        }
        let (Some(hosted), Change::End(_)) = (self.hosted, change) else { return Ok(()) };
        let state = claim.state();
        let sizes = OptionFuture::from(serving.map(|serving| hosted.pool_sizes(self, serving, &state))).await.transpose()?.unwrap_or_default();
        let replaced = clients.iter().filter_map(|client| {
            let (active, other) = change.sides(client.login()?);
            (active.user != other.user).then_some((client.role.as_str(), other.user.as_str(), active.user.as_str()))
        });
        hosted.join_pools(&replaced.collect::<Vec<_>>(), &sizes).await
    }
}
