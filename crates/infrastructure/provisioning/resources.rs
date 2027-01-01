use core::fmt::{Debug, Display};
use core::time::Duration;
use std::collections::BTreeSet;
use std::io;

use itertools::Itertools;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};

use crate::errors::{Failure, StepError};
use crate::graph::{Action, Conflict};
use crate::outputs::Outputs;

// --- [TYPES] ---------------------------------------------------------------------------

pub trait Recordable: Clone + Debug + DeserializeOwned + PartialEq + Send + Serialize + Sync + 'static {}

impl<T: Clone + Debug + DeserializeOwned + PartialEq + Send + Serialize + Sync + 'static> Recordable for T {}

pub trait Resources: Clone + Debug + PartialEq + Send + Sync + 'static {
    type Address: Display + Ord + Recordable;
    type Scope: Display + Ord + Recordable = String;
    type Work: Recordable;
    type Observed: Recordable = ();
    type Receipt: Recordable = ();
    type Outputs: Default + Recordable = ();
    type Secrets: Default + Recordable = ();
    type Supplied: Recordable = ();
    type Error: StepError<Self::Address> = Failure<Self::Address, io::Error>;

    fn supplied(_: &Outputs<Self>) -> Option<Self::Supplied> { None }

    #[cfg(feature = "suppliers")]
    fn object(_: &Outputs<Self>) -> Option<&zirbana_accounts::ObjectReference> { None }

    fn native_fields(observed: &Self::Observed) -> Result<Value, serde_json::Error> { serde_json::to_value(observed) }

    fn differences(work: &Self::Work, former: &Self::Work) -> BTreeSet<String> {
        let (next, prior) = (settings(work), settings(former));
        let names = next.keys().chain(prior.keys()).filter(|name| next.get(*name) != prior.get(*name)).cloned().collect::<BTreeSet<_>>();
        if names.is_empty() && work != former { BTreeSet::from(["its settings".to_owned()]) } else { names }
    }

    fn conflict(_: &Self::Address, _: Action, _: &Self::Work) -> Conflict { Conflict::Refuse }
    fn within(_: &Self::Address) -> Option<Duration> { None }
}

#[diagnostic::on_unimplemented(message = "`{Self}` is no work of a kind of resource in `{R}`", note = "implement `Resource` for it, with the receipt, outputs and secrets that belong to this work")]
pub trait Resource<R: Resources>: Into<R::Work> + 'static {
    type Receipt = ();
    type Outputs = ();
    type Secrets = ();

    fn work(work: &R::Work) -> Option<&Self>;

    fn receipt(_: &R::Receipt) -> Option<&Self::Receipt> { None }
    fn outputs(_: &R::Outputs) -> Option<&Self::Outputs> { None }
    fn secrets(_: &R::Secrets) -> Option<&Self::Secrets> { None }

    fn into_receipt(_: Self::Receipt) -> Option<R::Receipt> { None }
    fn into_outputs(_: Self::Outputs) -> R::Outputs { R::Outputs::default() }
    fn into_secrets(_: Self::Secrets) -> R::Secrets { R::Secrets::default() }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

fn settings(work: &impl Serialize) -> Map<String, Value> {
    let Ok(Value::Object(fields)) = serde_json::to_value(work) else { return Map::new() };
    let case = fields.values().exactly_one().ok().and_then(Value::as_object).cloned();
    case.unwrap_or(fields)
}
