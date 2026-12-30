use core::fmt;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::future::OptionFuture;
use itertools::Itertools;
use jiff::Timestamp;
use serde::Serialize;
use serde_with::skip_serializing_none;
use zirbana::environment::Environment;
use zirbana::grant::{Access, Grant, KnownSince};
use zirbana::names::Name;
use zirbana::project::Document;
use zirbana::reference::{Address, ComputeTarget, EnvironmentAddress, RecordedAddress};
use zirbana::resource::connection::Property;
use zirbana_state::Scope;
use zirbana_state::exchange::{self, Effect, Lease, Ledger, Lending, Permit, Reading, Stage, Use};

use super::imports::{MissingImport, identified};
use super::{Declaration, Grants};
use crate::DeploymentError;
use crate::definition::target;
use crate::errors::refused;
use crate::host::{Host, Run};
use crate::operator::Operator;
use crate::state::grants::Backends;
use crate::state::{Snapshot, environment_address};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [LISTS]

#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct GrantList {
    pub environment: Name,
    pub lent: Vec<LentObject>,
    pub borrowed: Vec<BorrowedObject>,
    pub unread: BTreeMap<EnvironmentAddress, String>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LentObject {
    pub object: Address,
    pub consumer: EnvironmentAddress,
    pub access: Access,
    pub fields: BTreeSet<Property>,
    pub permit: Permit,
    pub logins: Vec<LoginStage>,
    pub programs: BTreeMap<Address, ProgramUse>,
    #[schemars(with = "Option<String>")]
    pub unused_since: Option<Timestamp>,
}

#[skip_serializing_none]
#[derive(Debug, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BorrowedObject {
    pub program: Address,
    pub contract: RecordedAddress,
    pub access: Option<Access>,
    pub fields: BTreeSet<Property>,
    pub usage: Option<ProgramUse>,
    pub missing: Option<MissingImport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, derive_more::Display, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum LoginStage {
    #[display("waits for the next `apply`")]
    Waiting,
    #[display("issued")]
    Issued,
    #[display("ends with the next `apply`")]
    Ending,
}

#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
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
        let Self { object, consumer, access, fields, permit, logins, programs, unused_since } = self;
        write!(out, "  {object} to `{consumer}` to {access} [{}]", fields.iter().format_with(", ", |field, out| out(&field.member())))?;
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
        let Self { program, contract, access, fields, usage, missing } = self;
        write!(out, "  {program} borrows `{contract}`")?;
        access.iter().try_for_each(|access| write!(out, " to {access} [{}]", fields.iter().format_with(", ", |field, out| out(&field.member()))))?;
        usage.iter().try_for_each(|used| write!(out, "\n    {used}"))?;
        missing.iter().try_for_each(|missing| write!(out, "\n    {missing}"))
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
        unread.iter().try_for_each(|(environment, reason)| writeln!(out, "What `{environment}` publishes could not be read, so its last known state counts: {reason}"))
    }
}

// --- [REVOCATIONS]

#[derive(Debug, Clone)]
pub struct Requested {
    pub object: Address,
    pub consumer: EnvironmentAddress,
    pub withdraw: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Revocation {
    Planned,
    Ended,
    Ending,
    Withdrawing,
    Withdrawn,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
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

fn leases(Ledger { grants }: &Ledger<Backends>) -> impl Iterator<Item = (&Address, &EnvironmentAddress, &Lease<Backends>)> {
    grants.iter().flat_map(|(object, grant)| grant.leases().map(move |(consumer, _, lease)| (object, consumer, lease)))
}

fn programs(ledger: &Ledger<Backends>, object: &Address, consumer: &EnvironmentAddress) -> BTreeMap<Address, ProgramUse> {
    let held = leases(ledger).filter(|(lent, to, _)| *lent == object && *to == consumer);
    held.flat_map(|(.., lease)| &lease.uses).map(|(program, used)| (program.clone(), used.into())).collect()
}

fn unread(reading: &Reading<Backends>, of: impl IntoIterator<Item = EnvironmentAddress>) -> impl Iterator<Item = (EnvironmentAddress, String)> {
    of.into_iter().filter_map(|of| match reading.hosts(&of) {
        Err(exchange::Absence::Unread(failure)) => Some((of, Report::new(failure).to_string())),
        Ok(_) | Err(_) => None,
    })
}

impl Grants {
    pub(crate) fn standing(&self, named: &Environment, state: &Snapshot, scope: Scope) -> Declaration {
        let Declaration { hosts, lending, borrowing } = self.recorded(named, state, scope);
        Declaration { hosts, lending: Lending { offers: state.ledger().offers(), ..lending }, borrowing }
    }

    async fn listed(&self, own: &EnvironmentAddress, named: &Environment, state: &Snapshot) -> Result<GrantList, DeploymentError> {
        let asked = Timestamp::now();
        let (recorded, Declaration { lending, .. }) = (state.ledger(), self.standing(named, state, Scope::everything()));
        let consumers = recorded.consumers(&lending);
        let reading = OptionFuture::from(self.exchange.participant().map(|participant| participant.read(consumers.clone()))).await;
        let ledger = match &reading {
            Some(reading) => recorded.observe(reading, &lending)?,
            None => recorded,
        };
        let lent = leases(&ledger).map(|(object, consumer, lease)| {
            let logins = lease.logins.iter().map(|login| match login.stage {
                Stage::Issuing => LoginStage::Waiting,
                Stage::Active(_) => LoginStage::Issued,
                Stage::Ending => LoginStage::Ending,
            });
            LentObject {
                object: object.clone(),
                consumer: consumer.clone(),
                access: lease.terms.access,
                fields: lease.terms.fields.keys().copied().collect(),
                permit: lease.permit,
                logins: logins.collect(),
                programs: lease.uses.iter().map(|(program, used)| (program.clone(), used.into())).collect(),
                unused_since: lease.unused.filter(|since| *since < asked),
            }
        });
        let borrowed = self.borrowed(state);
        let producers = borrowed.iter().map(|borrowed| borrowed.contract.producer.clone()).collect::<BTreeSet<_>>();
        let silent = reading.iter().flat_map(|reading| unread(reading, consumers.iter().cloned().chain([own.clone()])));
        let silent = silent.chain(self.exchange.reading().into_iter().flat_map(|reading| unread(reading, producers.iter().cloned())));
        let failed = self.failure().map(|failure| (own.clone(), Report::new(failure).to_string()));
        Ok(GrantList { environment: named.id.name().clone(), lent: lent.collect(), borrowed, unread: silent.chain(failed).collect() })
    }

    fn borrowed(&self, state: &Snapshot) -> Vec<BorrowedObject> {
        let running =
            state.imports().into_iter().map(|(program, imports)| (program, imports.keys().map(|contract| (contract.clone(), BTreeSet::new())).collect::<BTreeMap<_, _>>())).collect::<Vec<_>>();
        let waiting = self.waiting(state);
        let missing = self.absences(running.iter().map(|(program, contracts)| (program, contracts, BTreeMap::new()))).into_iter().chain(waiting);
        let missing = missing.flat_map(|(program, missing)| missing.into_iter().map(move |missing| ((program.clone(), missing.contract.clone()), missing))).collect::<BTreeMap<_, _>>();
        let held = running.iter().flat_map(|(program, contracts)| contracts.keys().map(move |contract| (program, contract)));
        let awaited = state.waiting.iter().flat_map(|(program, release)| release.imports.keys().map(move |contract| (program, contract)));
        let (uses, offered) = (self.exchange.reading().into_iter().flat_map(Reading::uses).collect::<Vec<_>>(), self.exchange.reading().into_iter().flat_map(Reading::contracts).collect::<Vec<_>>());
        let borrowed = held.chain(awaited).collect::<BTreeSet<_>>().into_iter().map(|(program, contract)| {
            let id = identified(contract);
            let terms = offered.iter().find(|(offered, ..)| Some(offered) == id.as_ref()).map(|(_, contract, _)| &contract.terms);
            BorrowedObject {
                program: program.clone(),
                contract: contract.clone(),
                access: terms.map(|terms| terms.access),
                fields: terms.map_or_default(|terms| terms.fields.keys().copied().collect()),
                usage: uses.iter().find(|(user, used, _)| *user == program && Some(*used) == id.as_ref()).map(|(.., used)| (*used).into()),
                missing: missing.get(&(program.clone(), contract.clone())).cloned(),
            }
        });
        borrowed.collect()
    }
}

// --- [COMMANDS]

pub(crate) async fn list(run: &Run, document: &Document, host: &Host, environment: &Name) -> Result<GrantList, DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let own = EnvironmentAddress { backend: document.backend.clone(), environment: named.id.clone() };
    let listing = run.bounded(async || {
        let state = operator.state().await?;
        Grants::read(&operator, Some(&state)).await.listed(&own, named, &state).await
    });
    listing.await
}

pub(crate) async fn revoke(
    run: &Run,
    document: &Document,
    host: &Host,
    environment: &Name,
    Requested { object, consumer, withdraw }: Requested,
    apply: bool,
) -> Result<(RevocationReport, Vec<DeploymentError>), DeploymentError> {
    let named = target::environment(document, environment)?;
    let operator = Operator::connecting(run, document, Some(named), host);
    let offered = named.grants.iter().filter(|grant| grant.from == object && grant.to.contains(&consumer)).map(Grant::terms).collect::<Vec<_>>();
    let changed = |ledger: Ledger<Backends>| {
        let holders = leases(&ledger).filter(|(lent, ..)| **lent == object).map(|(_, to, _)| to.clone()).collect::<BTreeSet<_>>();
        let changed = if withdraw { ledger.restore(&object, &consumer, |terms| offered.contains(terms)) } else { ledger.revoke(&object, &consumer) };
        changed.ok_or_else(|| {
            let holders = if holders.is_empty() { "nobody".to_owned() } else { holders.iter().format_with(", ", |holder, out| out(&format_args!("`{holder}`"))).to_string() };
            let refusal = if withdraw { "no access that was revoked" } else { "no access" };
            refused(&object, format!("`{consumer}` has {refusal} to it. {environment} lends it to {holders}"))
        })
    };
    (!(withdraw && offered.is_empty())).ok_or_else(|| refused(&object, format!("the definition does not offer it to `{consumer}`. State the grant and apply {environment}")))?;
    let state = run.bounded(async || operator.state().await).await?;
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
    let observed = run.bounded(async || {
        let grants = Grants::read(&operator, Some(&state)).await;
        Ok::<_, DeploymentError>(grants.observed(&state, &grants.standing(named, &state, Scope::everything())).await?)
    });
    let using = programs(&observed.await?, &object, &consumer);
    if !apply {
        return Ok((report(if withdraw { Revocation::Withdrawing } else { Revocation::Planned }, using, &state), Vec::new()));
    }
    let lent = state.leases().filter(|(lent, to, _)| **lent == object && **to == consumer);
    let servers = lent.flat_map(|(.., lease)| &lease.logins).filter_map(|login| Some(state.services.address(&login.server.as_ref()?.instance))).collect::<BTreeSet<_>>();
    let scope = Scope::write([&object]).writing(&servers).reading([environment_address()]);
    let changing = operator.claimed(run, scope, format!("grant revoke {environment} {object} {consumer}"), async |claim| {
        claim.keep(&changed(claim.state().ledger())?).await?;
        let recorded = claim.state();
        let grants = Grants::read(&operator, Some(&recorded)).await;
        let declaration = grants.standing(named, &recorded, claim.scope().clone());
        let failures = grants.lend((run, &operator, named, claim), &declaration, |task| task.effect == Effect::End && task.object == object && task.consumer == consumer).await;
        Ok((claim.state(), failures))
    });
    let (state, failures) = Box::pin(changing).await?;
    let is_ending = state.leases().any(|(lent, to, lease)| *lent == object && *to == consumer && lease.logins.iter().any(|login| login.stage == Stage::Ending));
    let outcome = match (withdraw, is_ending) {
        (true, _) => Revocation::Withdrawn,
        (false, true) => Revocation::Ending,
        (false, false) => Revocation::Ended,
    };
    Ok((report(outcome, using, &state), failures))
}
