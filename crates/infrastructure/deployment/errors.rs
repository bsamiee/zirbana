use core::convert::identity;
use core::error::Error;
use core::fmt;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;
use std::sync::Arc;

use futures::future::join_all;
use futures::{StreamExt, stream};
use itertools::{Either, Itertools};
use nonempty_collections::{IntoNonEmptyIterator, NEVec, NonEmptyIterator};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;
use validated::Validated;
use zirbana::diagnostics::Diagnostic;
use zirbana::errors::{Refusal, Site, grouped};
use zirbana::names::Name;
use zirbana::quantities::Duration;
use zirbana::reference::{Address, Producer, Segment};
use zirbana_docker::installation::GROUP;
use zirbana_provisioning::errors::{ChangeError, LedgerError, Pending, StepError};
use zirbana_service_manager::supervision::Signal;
use zirbana_state::{StateFailure, Unreleased};

use self::class::{Classified, FailureClass, search};
use self::failure::{Failure, SuggestedArguments, SuggestedCall};

// --- [MODULES] -------------------------------------------------------------------------

pub(crate) mod class;
pub(crate) mod failure;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, derive_more::Display, strum::EnumDiscriminants)]
#[strum_discriminants(name(Interruption), derive(Serialize, Deserialize, schemars::JsonSchema), serde(rename_all = "snake_case"))]
pub enum Cancel {
    #[display("was cancelled by the caller")]
    #[strum_discriminants(serde(rename = "cancelled"))]
    Requested,
    #[display("passed its time limit of {_0}")]
    #[strum_discriminants(serde(rename = "deadline"))]
    Timeout(Duration),
    #[display("received the signal `{_0}`")]
    Signal(Signal),
}

// --- [SOURCES]

#[derive(Debug, derive_more::Display)]
#[display("{source}")]
struct Reported {
    class: FailureClass,
    source: Box<dyn Error + Send + Sync>,
}

impl Error for Reported {
    fn source(&self) -> Option<&(dyn Error + 'static)> { self.source.source() }
}

#[derive(Debug, thiserror::Error)]
#[error("`{command}` {cancel}, so it stopped waiting on each call it held and started no other")]
pub struct Ended {
    pub command: &'static str,
    pub cancel: Cancel,
}

#[derive(Debug, thiserror::Error)]
#[error("this process started before its user joined the group `{GROUP}`, which opens Docker. Start it again from a new login")]
pub struct Regroup;

#[derive(Debug, thiserror::Error)]
#[error("{}", waiting(_0))]
pub(crate) struct Unsupplied(pub BTreeMap<Producer, BTreeSet<String>>);

#[derive(Debug, thiserror::Error)]
#[error("the plan for `{environment}` no longer applies because {reason}")]
pub struct Stale {
    environment: Name,
    pub reason: String,
    is_rival: bool,
}

// --- [CAUSES]

#[derive(Debug, Clone, derive_more::Display)]
enum Context {
    #[display("{_0}")]
    At(Site),
    #[display("could not {_0}")]
    During(Cow<'static, str>),
    #[display("cleanup also failed")]
    Cleanup,
}

impl Context {
    const fn site(&self) -> Option<&Site> { if let Self::At(site) = self { Some(site) } else { None } }
}

#[derive(Debug, Clone)]
pub struct Cause {
    context: Vec<Context> = Vec::new(),
    environment: Option<Name> = None,
    preview: Option<Name> = None,
    next: Option<SuggestedCall> = None,
    source: Arc<dyn Classified>,
}

impl Cause {
    pub fn class(&self) -> FailureClass { self.source.class() }
    pub fn exact<E: Error + 'static>(&self) -> Option<&E> { self.error().downcast_ref() }
    pub fn find<E: Error + 'static>(&self) -> Option<&E> { search(self.error()) }

    pub fn site(&self) -> Option<Site> {
        let refused = || self.exact::<Diagnostic>().map(|diagnostic| diagnostic.message.at.clone());
        let changed = || self.exact::<ChangeError<Address>>().map(|change| Site::from(change.address.clone()));
        self.context.iter().rev().find_map(Context::site).cloned().or_else(refused).or_else(changed)
    }

    pub(crate) const fn environment(&self) -> Option<&Name> { self.environment.as_ref() }

    pub(crate) fn reason(&self) -> impl fmt::Display {
        let outermost = self.context.iter().rposition(|context| context.site().is_some());
        let around = self.context.iter().enumerate().rev().filter(move |(index, _)| Some(*index) != outermost).map(|(_, context)| context);
        let refused = self.exact::<Diagnostic>().filter(|_| outermost.is_none());
        fmt::from_fn(move |out| {
            around.clone().try_for_each(|context| write!(out, "{context}: "))?;
            match refused {
                Some(Diagnostic { message, position, .. }) => write!(out, "{}{}", position.iter().format_with("", |place, part| part(&format_args!("{place}: "))), message.reason),
                None => write!(out, "{}", Report::new(self.error())),
            }
        })
    }

    pub(crate) fn located(self, locate: impl FnOnce(&Refusal) -> Diagnostic) -> Self {
        match self.exact::<Diagnostic>().map(|refused| locate(&refused.message)) {
            Some(located) => Self { source: Arc::new(located), ..self },
            None => self,
        }
    }

    fn cancel(&self) -> Option<Cancel> {
        let recorded = || self.exact::<Failure<Value>>().filter(|failure| failure.cancelled).map(|_| Cancel::Requested);
        self.exact::<Ended>().map(|ended| ended.cancel).or_else(recorded)
    }

    fn is_held(&self) -> bool { matches!(self.exact(), Some(StateFailure::Held { .. })) }
    fn is_cleanup(&self) -> bool { self.context.iter().any(|context| matches!(context, Context::Cleanup)) }

    fn error(&self) -> &(dyn Error + 'static) {
        let source: &(dyn Error + 'static) = &*self.source;
        match source.downcast_ref::<Reported>() {
            Some(reported) => &*reported.source,
            None => source,
        }
    }

    fn advice(&self) -> Option<SuggestedCall> {
        let call = self.next.clone().or_else(|| self.source.next(self.environment()))?;
        let is_undeclared = matches!(&call, SuggestedCall::Plan(SuggestedArguments { environment, .. }) if self.preview.as_ref() == Some(environment));
        (!is_undeclared).then_some(call)
    }

    fn around(self, context: Context) -> Self { Self { context: self.context.into_iter().chain([context]).collect(), ..self } }

    fn at(self, site: &Site) -> Self {
        let known = self.context.last().map_or_else(|| self.site(), |context| context.site().cloned());
        if known.is_some_and(|known| known.subject == site.subject) { self } else { self.around(Context::At(site.clone())) }
    }
}

impl fmt::Display for Cause {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.context.iter().rev().try_for_each(|context| write!(out, "{context}: "))?;
        write!(out, "{}", Report::new(self.error()))
    }
}

// --- [FAILURES]

#[derive(Debug, Clone, derive_more::Display, schemars::JsonSchema)]
#[schemars(with = "Failure")]
#[display("{}", _0.iter().format("\n"))]
pub struct DeploymentError(NEVec<Cause>);

impl DeploymentError {
    pub fn reported(class: FailureClass, source: impl Into<Box<dyn Error + Send + Sync>>) -> Self { Reported { class, source: source.into() }.into() }
    pub fn refused(name: impl fmt::Display, reason: impl fmt::Display) -> Self { Self::reported(FailureClass::Refused, format!("`{name}`: {reason}")) }
    pub fn unresolved(parts: impl fmt::Display) -> Self { Self::reported(FailureClass::Unavailable, format!("unresolved: {parts}")) }
    pub fn all(errors: impl IntoIterator<Item = Self>) -> Result<(), Self> { NEVec::try_from_vec(errors.into_iter().collect()).map_or(Ok(()), |errors| Err(errors.into())) }

    pub(crate) fn unplanned(name: &Name) -> Self { Self::reported(FailureClass::Defect, format!("the plan holds nothing for `{name}`, which a step of it needs")) }
    pub(crate) fn waiting(reason: impl fmt::Display) -> Self { Pending::Awaiting(reason.to_string()).into() }
    pub(crate) fn stale(environment: &Name, reason: impl fmt::Display) -> Self { Stale { environment: environment.clone(), reason: reason.to_string(), is_rival: false }.into() }
    pub(crate) fn changed(environment: &Name, address: impl fmt::Display) -> Self { Stale { environment: environment.clone(), reason: format!("{address} changed meanwhile"), is_rival: true }.into() }
    pub(crate) fn unsupplied(producer: Producer, value: impl fmt::Display) -> Self { Unsupplied(BTreeMap::from([(producer, BTreeSet::from([value.to_string()]))])).into() }

    pub(crate) fn retained(reasons: impl IntoIterator<Item = String>) -> Result<(), Self> {
        Self::all(reasons.into_iter().map(|reason| Self::reported(FailureClass::Refused, format!("cannot transfer data implicitly. {reason}"))))
    }

    pub(crate) fn collected<T, Values: FromIterator<T>>(outcomes: impl IntoIterator<Item = Result<T, Self>>) -> Result<Values, Self> {
        let (values, errors): (Vec<_>, Vec<_>) = outcomes.into_iter().partition_result();
        Self::all(errors).map(|()| values.into_iter().collect())
    }

    pub(crate) async fn settled<T, Values: FromIterator<T>>(works: impl IntoIterator<Item = impl Future<Output = Result<T, Self>>>) -> Result<Values, Self> { Self::collected(join_all(works).await) }

    pub(crate) async fn in_turn<T, Values: FromIterator<T>>(works: impl IntoIterator<Item = impl Future<Output = Result<T, Self>>>) -> Result<Values, Self> {
        Self::collected(stream::iter(works).then(identity).collect::<Vec<_>>().await)
    }

    pub(crate) fn beside(self, Self(others): Self) -> Self {
        let Self(mut causes) = self;
        causes.extend(others);
        Self(causes)
    }

    pub fn causes(&self) -> impl Iterator<Item = &Cause> { self.0.iter() }
    pub fn find<E: Error + 'static>(&self) -> Option<&E> { self.causes().find_map(Cause::find) }
    pub fn only<E: Error + 'static>(&self) -> Option<&E> { self.causes().exactly_one().ok().filter(|cause| cause.context.is_empty())?.exact() }
    pub fn class(&self) -> FailureClass { self.causes().filter(|cause| !cause.is_cleanup()).map(Cause::class).max().unwrap_or_else(|| self.0.first().class()) }
    pub fn advice(&self) -> Option<SuggestedCall> { self.causes().find_map(Cause::advice) }
    pub fn diagnostics(&self) -> Vec<Diagnostic<String>> { self.causes().flat_map(|cause| cause.source.diagnostics()).collect() }
    pub fn is_cancelled(&self) -> bool { self.causes().all(|cause| matches!(cause.cancel(), Some(Cancel::Requested))) }
    pub fn needs_group(&self) -> bool { self.causes().any(|cause| cause.exact::<Regroup>().is_some()) && self.causes().all(|cause| cause.cancel().is_none()) }

    pub(crate) fn reason_at(&self, address: &Address) -> impl fmt::Display {
        let is_own = move |cause: &Cause| cause.site().is_some_and(|site| site.subject == *address);
        fmt::from_fn(move |out| write!(out, "{}", self.causes().format_with("\n", |cause, line| if is_own(cause) { line(&cause.reason()) } else { line(cause) })))
    }

    pub(crate) fn cancel(&self) -> Option<Cancel> { self.only::<Ended>().map(|ended| ended.cancel) }
    pub(crate) fn is_unfinished(&self) -> bool { self.causes().all(|cause| cause.find::<Pending>().is_some()) }
    pub(crate) fn is_held(&self) -> bool { self.causes().all(Cause::is_held) }
    pub(crate) fn is_waiting(&self) -> bool { self.causes().all(|cause| cause.is_held() || matches!(cause.exact(), Some(Pending::Awaiting(_)))) }

    pub(crate) fn is_postponed(&self) -> bool {
        self.causes().all(|cause| {
            let is_rival = cause.is_held() || matches!(cause.exact(), Some(Stale { is_rival: true, .. }));
            let is_stopped = matches!(cause.exact(), Some(Ended { cancel: Cancel::Requested | Cancel::Signal(_), .. }));
            is_rival || is_stopped || cause.find::<Pending>().is_some_and(|pending| !matches!(pending, Pending::Expired(_)))
        })
    }

    fn recorded(&self) -> Option<&Failure<Value>> { self.causes().exactly_one().ok()?.exact() }

    pub fn at(self, site: impl Into<Site>) -> Self {
        let site = site.into();
        let entered = if let [Segment::Environment(name)] = site.subject.segments() { Some(name) } else { None };
        self.map(|cause| cause.at(&site)).within(entered)
    }

    pub fn during(self, operation: impl Into<Cow<'static, str>>) -> Self {
        let operation = operation.into();
        self.map(|cause| cause.around(Context::During(operation.clone())))
    }

    pub(crate) fn map(self, change: impl Fn(Cause) -> Cause) -> Self { Self(self.0.into_nonempty_iter().map(change).collect()) }
    pub(crate) fn within(self, environment: Option<&Name>) -> Self { self.map(|cause| Cause { environment: cause.environment.or_else(|| environment.cloned()), ..cause }) }
    pub(crate) fn of_preview(self, preview: Option<&Name>) -> Self { self.map(|cause| Cause { preview: cause.preview.or_else(|| preview.cloned()), ..cause }) }
    pub(crate) fn suggesting(self, next: &SuggestedCall) -> Self { self.map(|cause| Cause { next: Some(next.clone()), ..cause }) }
    pub(crate) fn cleanup(self, cleanup: impl Into<Self>) -> Self { self.beside(cleanup.into().map(|cause| cause.around(Context::Cleanup))) }

    pub(crate) fn cleaned<T>(result: Result<T, Self>, cleanup: Result<(), Self>) -> Result<T, Self> {
        match (result, cleanup) {
            (Err(source), Err(failure)) => Err(source.cleanup(failure)),
            (result, cleanup) => result.and_then(|value| cleanup.map(|()| value)),
        }
    }

    pub(crate) fn contained<T>(result: Result<T, Self>) -> Result<Result<T, Self>, Self> {
        match result {
            Err(error) if error.is_unrecorded() => Err(error),
            result => Ok(result),
        }
    }

    pub(crate) fn waited(result: Result<(), Self>) -> Result<Option<Self>, Self> {
        match result {
            Err(error) if error.is_waiting() => Ok(Some(error)),
            result => result.map(|()| None),
        }
    }

    pub(crate) fn interrupted<T>(result: Result<T, Self>) -> Result<Result<T, Cancel>, Self> {
        match result {
            Err(error) if let Some(cancel) = error.cancel() => Ok(Err(cancel)),
            result => result.map(Ok),
        }
    }
}

impl Error for DeploymentError {}

impl StepError<Address> for DeploymentError {
    fn find_source<Source: Error + 'static>(&self) -> Option<&Source> { self.find() }

    fn pending(&self) -> Option<&Pending> {
        let pending = self.causes().filter_map(Cause::find::<Pending>).max();
        pending.filter(|most| self.is_unfinished() || matches!(most, Pending::Unobserved | Pending::Underway { .. }))
    }

    fn awaited(&self) -> Option<&str> {
        match self.pending() {
            Some(Pending::Awaiting(reason)) => Some(reason),
            Some(Pending::Stopped | Pending::Expired(_) | Pending::Unobserved | Pending::Underway { .. }) => None,
            None => self.recorded().filter(|failure| failure.awaited).map(|failure| failure.message.as_str()),
        }
    }

    fn is_unrecorded(&self) -> bool { self.find::<LedgerError>().is_some() || self.causes().any(|cause| cause.exact::<StateFailure>().is_some()) }

    fn with_cleanup(self, cleanup: Self) -> Self { self.cleanup(cleanup) }
}

impl From<Cause> for DeploymentError {
    fn from(cause: Cause) -> Self { Self(NEVec::new(cause)) }
}

impl<E: Classified> From<E> for DeploymentError {
    fn from(error: E) -> Self { error.raised() }
}

impl<E: Classified> From<Arc<E>> for DeploymentError {
    fn from(source: Arc<E>) -> Self { Cause { source, .. }.into() }
}

impl<E> From<NEVec<E>> for DeploymentError
where Self: From<E>
{
    fn from(failures: NEVec<E>) -> Self {
        let Self(causes) = failures.into_nonempty_iter().map(Self::from).reduce(Self::beside);
        let (needs, causes): (Vec<_>, Vec<_>) = causes.into_iter().partition_map(|cause| match cause.exact().filter(|_| cause.context.is_empty()) {
            Some(Unsupplied(needs)) => Either::Left(needs.clone()),
            None => Either::Right(cause),
        });
        NEVec::try_from_vec(causes).map_or_else(|| Unsupplied(grouped(needs.into_iter().flatten())).into(), Self)
    }
}

impl From<Unreleased<Self>> for DeploymentError {
    fn from(Unreleased { failure, release }: Unreleased<Self>) -> Self { failure.cleanup(release) }
}

impl Serialize for DeploymentError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { Failure::<()>::new(self, None).serialize(serializer) }
}

impl<'de> Deserialize<'de> for DeploymentError {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> { Failure::<Value>::deserialize(deserializer).map(|failure| Failure { partial: None, ..failure }.into()) }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn during<E>(operation: impl fmt::Display) -> impl FnOnce(E) -> DeploymentError
where DeploymentError: From<E> {
    move |error| DeploymentError::from(error).during(operation.to_string())
}

pub(crate) fn refused(address: &Address, reason: impl fmt::Display) -> DeploymentError { DeploymentError::reported(FailureClass::Refused, reason.to_string()).at(address.clone()) }

pub(crate) fn both<A, B>(first: Result<A, DeploymentError>, second: Result<B, DeploymentError>) -> Result<(A, B), DeploymentError> {
    Validated::from(first).map2(Validated::from(second), |first, second| (first, second)).ok().map_err(DeploymentError::from)
}

pub(crate) fn waiting(needs: &BTreeMap<Producer, BTreeSet<String>>) -> impl fmt::Display {
    fmt::from_fn(move |out| write!(out, "waits for {}", needs.iter().format_with(", ", |(producer, values), part| part(&format_args!("the {} of {producer}", values.iter().format(" and "))))))
}
