use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_with::skip_serializing_none;
use zirbana::grant::{Grant, KnownSince, Terms};
use zirbana::names::Name;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, RecordedAddress};
use zirbana_state::Scope;
use zirbana_state::exchange::{self, Effect, Ledger, Permit, Reading, Stage, Use};

use super::imports::{Absence, identified};
use super::{Declaration, Grants};
use crate::DeploymentError;
use crate::errors::refused;
use crate::operator::{Claimed, Operator};
use crate::state::grants::{Backends, leases};
use crate::state::{Snapshot, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LISTS]

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GrantList {
    pub environment: Name,
    pub lent: Vec<LentObject>,
    pub borrowed: Vec<BorrowedObject>,
    pub unread: BTreeMap<EnvironmentAddress, DeploymentError>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LentObject {
    pub object: Address,
    pub consumer: EnvironmentAddress,
    pub terms: Terms,
    pub permit: Permit,
    pub logins: Vec<LoginStage>,
    pub programs: BTreeMap<Address, ProgramUse>,
    #[schemars(with = "Option<String>")]
    pub unused_since: Option<Timestamp>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BorrowedObject {
    pub program: Address,
    pub contract: RecordedAddress,
    pub terms: Option<Terms>,
    pub usage: Option<ProgramUse>,
    pub missing: Option<Absence>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum LoginStage {
    #[display("waits for the next `apply`")]
    Waiting,
    #[display("issued")]
    Issued,
    #[display("ends with the next `apply`")]
    Ending,
}

#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ProgramUse {
    pub on: BTreeSet<ComputeTarget>,
    pub copies: usize,
    pub is_waiting: bool,
    pub yields: bool,
}

impl From<&Use<Backends>> for ProgramUse {
    fn from(Use { on, demand, holding, yields }: &Use<Backends>) -> Self { Self { on: on.clone(), copies: demand.copies, is_waiting: !holding.is_taken(), yields: *yields } }
}

impl fmt::Display for ProgramUse {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { on, copies, is_waiting, yields } = self;
        match copies {
            0 => write!(out, "keeps it for a rollback")?,
            copies => write!(out, "{} on {copies} {}", if *is_waiting { "waits for it" } else { "uses it" }, if *copies == 1 { "copy" } else { "copies" })?,
        }
        on.iter().take(1).try_for_each(|_| write!(out, " ({})", on.iter().format(", ")))?;
        if *yields { write!(out, ", and stays only because others use it") } else { Ok(()) }
    }
}

impl fmt::Display for LentObject {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { object, consumer, terms, permit, logins, programs, unused_since } = self;
        write!(out, "  {object} to `{consumer}` to {terms}")?;
        match permit {
            Permit::Offered => Ok(()),
            Permit::Withdrawn => write!(out, ", which the definition no longer offers"),
            Permit::Revoked => write!(out, ", which is revoked"),
        }?;
        let issued = if KnownSince::of(object.kind()) == Some(KnownSince::Login) { "login" } else { "address" };
        logins.iter().take(1).try_for_each(|_| write!(out, "\n    {issued}: {}", logins.iter().format(", ")))?;
        programs.iter().try_for_each(|(program, used)| write!(out, "\n    {program} {used}"))?;
        match (programs.is_empty(), unused_since) {
            (true, Some(since)) => write!(out, "\n    unused since {since}"),
            (true, None) => write!(out, "\n    unused"),
            (false, _) => Ok(()),
        }
    }
}

impl fmt::Display for BorrowedObject {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { program, contract, terms, usage, missing } = self;
        write!(out, "  {program} borrows `{contract}`")?;
        terms.iter().try_for_each(|terms| write!(out, " to {terms}"))?;
        usage.iter().try_for_each(|used| write!(out, "\n    {used}"))?;
        missing.iter().try_for_each(|missing| write!(out, "\n    {}", missing.of(contract)))
    }
}

impl fmt::Display for GrantList {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, lent, borrowed, unread } = self;
        match lent.as_slice() {
            [] => writeln!(out, "{environment} lends nothing"),
            [_, ..] => writeln!(out, "{environment} lends\n{}", lent.iter().format("\n")),
        }?;
        match borrowed.as_slice() {
            [] => writeln!(out, "{environment} borrows nothing"),
            [_, ..] => writeln!(out, "{environment} borrows\n{}", borrowed.iter().format("\n")),
        }?;
        unread.iter().try_for_each(|(environment, reason)| writeln!(out, "What `{environment}` publishes could not be read, so its last known state counts: {}", Report::new(reason)))
    }
}

// --- [REVOCATIONS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Revocation {
    Planned,
    Ended,
    Ending,
    Withdrawing,
    Withdrawn,
}

#[derive(Debug, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RevocationReport {
    pub environment: Name,
    pub object: Address,
    pub consumer: EnvironmentAddress,
    pub outcome: Revocation,
    pub programs: BTreeMap<Address, ProgramUse>,
    pub is_offered: bool,
    pub is_stopped: bool,
}

impl fmt::Display for RevocationReport {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { environment, object, consumer, outcome, programs, is_offered, is_stopped } = self;
        let command = fmt::from_fn(|out| write!(out, "zirbana grant revoke {environment} {object} {consumer}"));
        match outcome {
            Revocation::Planned => writeln!(out, "End the access of `{consumer}` to {object}, with its sessions. `{command} --apply` does it"),
            Revocation::Ended => writeln!(out, "`{consumer}` has no access to {object} any more"),
            Revocation::Ending if *is_stopped => writeln!(out, "`{consumer}` gets no login of {object} any more. Its present one ends with the next `apply` that starts the server, which is stopped"),
            Revocation::Ending => writeln!(
                out,
                "`{consumer}` gets no login of {object} any more. Its server did not finish that, so the present one can still work. The next `apply` goes on with it, or this command again"
            ),
            Revocation::Withdrawing => writeln!(out, "Let `{consumer}` use {object} again. `{command} --withdraw --apply` does it"),
            Revocation::Withdrawn => writeln!(out, "`{consumer}` can use {object} again. The next `apply` of {environment} opens the path and issues its next login, or the controller does"),
        }?;
        let effect = if matches!(outcome, Revocation::Withdrawing | Revocation::Withdrawn) { "gets it back" } else { "loses it" };
        programs.iter().try_for_each(|(program, used)| writeln!(out, "  {program} {effect}. It {used}"))?;
        match outcome {
            Revocation::Planned | Revocation::Ended | Revocation::Ending if *is_offered =>
                writeln!(out, "  The definition still offers it. No `apply` issues another login, until you take `{consumer}` out of the grant and apply, or run `{command} --withdraw --apply`"),
            Revocation::Planned | Revocation::Ended | Revocation::Ending | Revocation::Withdrawing | Revocation::Withdrawn => Ok(()),
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn unread(reading: &Reading<Backends>, of: impl IntoIterator<Item = EnvironmentAddress>) -> impl Iterator<Item = (EnvironmentAddress, DeploymentError)> {
    of.into_iter().filter_map(|of| match reading.hosts(&of) {
        Err(exchange::Absence::Unread(failure)) => Some((of, failure.into())),
        Ok(_) | Err(_) => None,
    })
}

impl Grants {
    fn borrowed(&self, state: &Snapshot) -> Vec<BorrowedObject> {
        let running = state.imports().into_iter().flat_map(|(program, imports)| imports.keys().map(move |contract| ((program.clone(), contract), (None, BTreeMap::new()))));
        let waiting = state.waiting.iter().flat_map(|(program, release)| release.imports.iter().map(move |(contract, fields)| ((program.clone(), contract), (Some(fields), release.copies()))));
        let borrowed = running.chain(waiting).collect::<BTreeMap<_, _>>().into_iter().map(|((program, contract), (fields, on))| {
            let id = identified(contract);
            let usage = self.uses().find(|(user, used, _)| **user == program && Some(*used) == id.as_ref()).map(|(.., used)| used.into());
            let missing = self.absence(&program, contract, fields.into_iter().flatten(), on.into_keys());
            BorrowedObject { program, contract: contract.clone(), terms: self.contract(contract).map(|offered| offered.terms.clone()), usage, missing }
        });
        borrowed.collect()
    }
}

// --- [COMMANDS]

impl Operator<'_> {
    pub(crate) async fn list_grants(&self) -> Result<GrantList, DeploymentError> {
        let own = EnvironmentAddress { backend: self.document.backend.clone(), environment: self.environment.id.clone() };
        let listing = self.run.bounded(async || {
            let state = self.state().await?;
            let (grants, asked, recorded) = (self.grants(Some(&state)).await, Timestamp::now(), state.ledger());
            let Declaration { lending, .. } = grants.unchanged(&state, Scope::everything());
            let consumers = recorded.consumers(&lending);
            let reading = OptionFuture::from(grants.exchanged().ok().map(|exchanged| exchanged.participant.read(consumers.clone()))).await;
            let ledger = match &reading {
                Some(reading) => recorded.observe(reading, &lending)?,
                None => recorded,
            };
            let lent = leases(&ledger.grants).map(|(object, consumer, lease)| {
                let logins = lease.logins.iter().map(|login| match login.stage {
                    Stage::Issuing => LoginStage::Waiting,
                    Stage::Active(_) => LoginStage::Issued,
                    Stage::Ending => LoginStage::Ending,
                });
                LentObject {
                    object: object.clone(),
                    consumer: consumer.clone(),
                    terms: lease.terms.clone(),
                    permit: lease.permit,
                    logins: logins.collect(),
                    programs: lease.uses.iter().map(|(program, used)| (program.clone(), used.into())).collect(),
                    unused_since: lease.unused.filter(|since| *since < asked),
                }
            });
            let borrowed = grants.borrowed(&state);
            let producers = borrowed.iter().map(|borrowed| borrowed.contract.producer.clone()).collect::<BTreeSet<_>>();
            let silent = reading.iter().flat_map(|reading| unread(reading, consumers.iter().cloned().chain([own.clone()])));
            let silent = silent.chain(grants.exchanged().into_iter().flat_map(|exchanged| unread(&exchanged.reading, producers.iter().cloned())));
            let failed = grants.failure().map(|failure| (own.clone(), Arc::clone(failure).into()));
            let unread = silent.chain(failed).collect();
            Ok::<_, DeploymentError>(GrantList { environment: self.name().clone(), lent: lent.collect(), borrowed, unread })
        });
        listing.await
    }

    pub(crate) async fn revoke_grant(&self, object: &Address, consumer: &EnvironmentAddress, withdraw: bool, apply: bool) -> Result<(RevocationReport, Vec<DeploymentError>), DeploymentError> {
        let environment = self.name();
        let is_held = |lent: &Address, to: &EnvironmentAddress| lent == object && to == consumer;
        let offered = self.environment.grants.iter().filter(|grant| grant.from == *object && grant.to.contains(consumer)).map(Grant::terms).collect::<Vec<_>>();
        let changed = |ledger: Ledger<Backends>| {
            let holders = leases(&ledger.grants).filter(|(lent, ..)| *lent == object).map(|(_, to, _)| to.clone()).collect::<BTreeSet<_>>();
            let changed = if withdraw { ledger.restore(object, consumer, |terms| offered.contains(terms)) } else { ledger.revoke(object, consumer) };
            changed.ok_or_else(|| {
                let holders = if holders.is_empty() { "nobody".to_owned() } else { holders.iter().format_with(", ", |holder, out| out(&format_args!("`{holder}`"))).to_string() };
                let refusal = if withdraw { "no access that was revoked" } else { "no access" };
                refused(object, format!("`{consumer}` has {refusal} to it. {environment} lends it to {holders}"))
            })
        };
        (!(withdraw && offered.is_empty())).ok_or_else(|| refused(object, format!("the definition does not offer it to `{consumer}`. State the grant and apply {environment}")))?;
        let state = self.state().await?;
        changed(state.ledger())?;
        let report = |outcome, programs, state: &Snapshot| RevocationReport {
            environment: environment.clone(),
            object: object.clone(),
            consumer: consumer.clone(),
            outcome,
            programs,
            is_offered: !offered.is_empty(),
            is_stopped: state.is_stopped(),
        };
        let observed = self.run.bounded(async || {
            let grants = self.grants(Some(&state)).await;
            Ok::<_, DeploymentError>(grants.observed(&state, &grants.unchanged(&state, Scope::everything())).await?)
        });
        let observed = observed.await?.grants;
        let using = leases(&observed).filter(|(lent, to, _)| is_held(lent, to)).flat_map(|(.., lease)| &lease.uses).map(|(program, used)| (program.clone(), used.into())).collect();
        if !apply {
            return Ok((report(if withdraw { Revocation::Withdrawing } else { Revocation::Planned }, using, &state), Vec::new()));
        }
        let lent = state.leases().filter(|(lent, to, _)| is_held(lent, to));
        let servers = lent.flat_map(|(.., lease)| &lease.logins).filter_map(|login| Some(state.services.address(&login.server.as_ref()?.instance))).collect::<BTreeSet<_>>();
        let scope = Scope::write([object]).writing(&servers).reading([environment_address()]);
        let changing = self.claimed(scope, format!("grant revoke {environment} {object} {consumer}"), async |claimed: &Claimed<'_>| {
            claimed.claim.record_grants(&changed(claimed.state().ledger())?).await?;
            let recorded = claimed.state();
            let grants = claimed.grants(Some(&recorded)).await;
            let declaration = grants.unchanged(&recorded, claimed.claim.scope().clone());
            let settled = grants.settle(claimed, &declaration, |task| task.effect == Effect::End && is_held(&task.object, &task.consumer)).await;
            Ok((claimed.state(), settled.err().into_iter().collect()))
        });
        let (state, failures) = Box::pin(changing).await?;
        let is_ending = state.leases().any(|(lent, to, lease)| is_held(lent, to) && lease.logins.iter().any(|login| login.stage == Stage::Ending));
        let outcome = match (withdraw, is_ending) {
            (true, _) => Revocation::Withdrawn,
            (false, true) => Revocation::Ending,
            (false, false) => Revocation::Ended,
        };
        Ok((report(outcome, using, &state), failures))
    }
}
