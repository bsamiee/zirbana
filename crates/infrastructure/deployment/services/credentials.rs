use secrecy::ExposeSecret;
use zirbana::app::process::Lifecycle;
use zirbana::names::Name;
use zirbana_placement::catalog::ServiceEngine;
use zirbana_placement::services::{Instance, Share};
use zirbana_postgres::Server;
use zirbana_postgres::roles::{IssuedLogin, OpenTransactions, Principal};
use zirbana_valkey::Changes;

use super::hosted::Pools;
use super::postgres::ServerRequest;
use super::postgres::queues::MessageExchange;
use super::{Administration, ServiceTarget, object_storage, valkey};
use crate::DeploymentError;
use crate::errors::refused;
use crate::operator::{Claimed, Context};
use crate::state::logins::{Credential, Direction, Login};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Change {
    Issue,
    End,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl ServiceTarget<'_> {
    pub(crate) async fn change_administrator(self, change: Change) -> Result<(), DeploymentError> {
        let sides = self.stored.instance.administrator.as_ref().and_then(|login| login.sides(change));
        let Some((Credential::Password(active), Credential::Password(other))) = sides else { return Ok(()) };
        let within = Lifecycle::START_TIMEOUT.into();
        match (self.stored.ownership()?.engine, change) {
            (ServiceEngine::Postgres, Change::Issue) => self.postgres()?.issue_administrator(&other.user, active.into()).await?,
            (ServiceEngine::Postgres, Change::End) => self.postgres()?.retire_administrator(&other.user).await?,
            (ServiceEngine::KeyValue(_), Change::Issue) => valkey::server(self)?.container().issue_administrator(other.into(), active.into(), within).await?,
            (ServiceEngine::KeyValue(_), Change::End) => valkey::server(self)?.container().retire_administrator(active.into(), &other.user, within).await?,
            (engine @ (ServiceEngine::ObjectStorage(_) | ServiceEngine::Traefik | ServiceEngine::Zitadel), _) =>
                return Err(DeploymentError::refused(self.stored.name, format!("{engine} has no recorded administrator"))),
        }
        Ok(())
    }

    pub(crate) async fn change_logins(self, claimed: &Claimed<'_, Context<'_>>, roles: impl IntoIterator<Item: AsRef<str>>, change: Change) -> Result<(), DeploymentError> {
        let engine = self.stored.ownership()?.engine;
        if engine == ServiceEngine::Postgres {
            return self.administration()?.change_logins(claimed, self.stored.name, roles, change, None).await;
        }
        let logins = roles.into_iter().filter_map(|role| {
            let login = self.stored.instance.logins.get(role.as_ref())?;
            Some((role, login, login.next.as_ref()?, login.sides(change)?))
        });
        for (role, login, next, sides) in logins {
            claimed.claim.admit().await?;
            match (engine, sides) {
                (ServiceEngine::KeyValue(_), (Credential::Password(active), Credential::Password(other))) => {
                    if !next.is_dormant {
                        valkey::issue(self, role.as_ref(), active.into()).await?;
                    }
                    if change == Change::End {
                        valkey::change(self, &Changes { users: [(other.user.as_str(), None)].into(), .. }).await?;
                    }
                }
                (ServiceEngine::ObjectStorage(_), (Credential::Key(active), Credential::Key(other))) => {
                    let former = (change == Change::Issue).then(|| other.id.expose_secret());
                    object_storage::rotate(self, (role.as_ref(), &login.object), active.access(), former, next.is_dormant).await?;
                }
                _ => return Err(DeploymentError::refused(self.stored.name, format!("{engine} takes no login of the recorded kind"))),
            }
        }
        Ok(())
    }
}

impl Administration<'_> {
    pub(crate) async fn change_logins(
        &self,
        claimed: &Claimed<'_, Context<'_>>,
        instance: &Name,
        roles: impl IntoIterator<Item: AsRef<str>>,
        change: Change,
        serving: Option<(&[Share], &MessageExchange)>,
    ) -> Result<(), DeploymentError> {
        let state = claimed.state();
        let stored = state.services.stored(instance)?;
        let logins = roles.into_iter().filter_map(|role| {
            let login = stored.instance.logins.get(role.as_ref())?;
            let next = login.next.as_ref()?;
            let is_due = change == Change::End || !next.is_dormant && next.credential.user() != login.credential.user();
            is_due.then_some((login, next, role))
        });
        let logins = logins.collect::<Vec<_>>();
        if logins.is_empty() {
            return Ok(());
        }
        let admits = !state.is_stopped() && logins.iter().any(|(_, next, _)| change == Change::Issue || !next.is_dormant && next.phase.direction() == Direction::Forward);
        let opened = claimed.consoles(&state, stored).await.into_iter().filter_map(|(location, console)| match console {
            Ok(None) if admits => {
                let place = location.machine().map_or_else(|| "this computer".to_owned(), ToString::to_string);
                let reason = format!("its PgBouncer on {place} does not run, so apps there could not use their next logins. Start it, and repeat this");
                Some(Err(refused(&state.services.address(instance), reason)))
            }
            opened => opened.transpose(),
        });
        let opened = opened.collect::<Result<Vec<_>, _>>()?;
        let poolers = opened.iter().map(|console| console.pooler(instance)).collect::<Vec<_>>();
        let server = Server { poolers: &poolers, ..self.server };
        for (login, next, role) in &logins {
            claimed.claim.admit().await?;
            let (Credential::Password(former), Credential::Password(issued)) = (&login.credential, &next.credential) else { continue };
            match (change, next.phase.direction()) {
                (Change::Issue, _) => {
                    server.issue(&IssuedLogin { user: &issued.user, principal: Principal::Role(role.as_ref()), password: &issued.password, database: &login.object }).await?;
                }
                (Change::End, Direction::Forward) => server.retire_login(role.as_ref(), &former.user, (!next.is_dormant).then_some(&*issued.password)).await?,
                (Change::End, Direction::Back) if issued.user != former.user => server.remove_login(&issued.user, OpenTransactions::Await).await?,
                (Change::End, Direction::Back) => (),
            }
        }
        if change == Change::Issue {
            return Ok(());
        }
        let sides = logins.iter().filter_map(|(login, ..)| login.sides(change));
        self.close_pools(sides.filter_map(|(active, other)| other.user().filter(|other| active.user() != Some(*other)))).await?;
        let has_pools = self.hosted.is_some_and(|hosted| hosted.service.pools(&hosted.server).is_some());
        let Some((shares, exchange)) = serving.filter(|_| has_pools) else { return Ok(()) };
        let request = ServerRequest::retaining(stored, &state, exchange, shares);
        request.limits(self, async |limits| Pools::divide(self, &request, limits, &[]).await.map(drop)).await
    }
}

impl Claimed<'_, Context<'_>> {
    pub(crate) async fn end_former_logins<P>(&self, instance: &Instance<P>, exchange: &MessageExchange) -> Result<(), DeploymentError> {
        let (name, state) = (instance.name(), self.state());
        let ended = state.unheld_logins(name);
        if ended.is_empty() {
            return Ok(());
        }
        match state.services.stored(name)?.ownership()?.engine {
            ServiceEngine::Postgres => {
                let changing = async |server: Administration<'_>| server.change_logins(self, name, &ended, Change::End, Some((instance.shares.as_slice(), exchange))).await;
                Box::pin(self.administer(self.claim.into(), name, changing)).await?;
            }
            _ => self.serve(self.claim.into(), name, async |target| target.change_logins(self, &ended, Change::End).await).await?,
        }
        Ok(self.claim.settle_logins(name, &ended).await?)
    }
}

impl Login {
    fn sides(&self, change: Change) -> Option<(&Credential, &Credential)> {
        self.toward(match change {
            Change::Issue => Direction::Forward,
            Change::End => self.next.as_ref()?.phase.direction(),
        })
    }
}
