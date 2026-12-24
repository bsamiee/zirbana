use core::error::Error;
use core::fmt::{self, Debug, Display};
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::error::Report;

use futures::StreamExt;
use futures::future::join_all;
use futures::stream::FuturesUnordered;
use itertools::{Either, Itertools};
use petgraph::stable_graph::NodeIndex;
use schemars::JsonSchema;
use secrecy::SecretString;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Semaphore, SetOnce};
use uuid::Uuid;

use crate::change::{Change, Input, Key, Output};
use crate::graph::Graph;
use crate::journal::{Fault, Intent, Refusal};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [OUTPUTS]

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Produced {
    r#type: Cow<'static, str>,
    value: Value,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Outputs {
    values: BTreeMap<String, Produced>,
    #[serde(skip)]
    secrets: BTreeMap<String, SecretString>,
}

impl Outputs {
    pub fn with<T: JsonSchema + Serialize>(mut self, name: impl Into<String>, value: &T) -> Result<Self, serde_json::Error> {
        self.values.insert(name.into(), Produced { r#type: T::schema_name(), value: serde_json::to_value(value)? });
        Ok(self)
    }

    #[must_use]
    pub fn with_secret(mut self, name: impl Into<String>, value: SecretString) -> Self {
        self.secrets.insert(name.into(), value);
        self
    }

    pub fn values(&self) -> impl Iterator<Item = (&str, &Value)> { self.values.iter().map(|(name, produced)| (name.as_str(), &produced.value)) }

    pub fn secrets(&self) -> impl Iterator<Item = (&str, &SecretString)> { self.secrets.iter().map(|(name, secret)| (name.as_str(), secret)) }

    pub(crate) fn differs(&self, declared: &BTreeMap<String, Output>) -> Option<Fault> {
        let values = self.values.iter().map(|(name, Produced { r#type, .. })| (name, Output { r#type: r#type.clone(), secret: false }));
        let produced = values.chain(self.secrets.keys().map(|name| (name, Output::secret()))).collect::<BTreeSet<_>>();
        let expected = declared.iter().map(|(name, output)| (name, output.clone())).collect::<BTreeSet<_>>();
        let names = produced.symmetric_difference(&expected).map(|(name, _)| name).dedup().join(", ");
        (produced != expected).then_some(Fault::Output(names))
    }
}

// --- [EVENTS]

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event<Address> {
    pub change: Key<Address>,
    pub status: Status<Address>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status<Address> {
    Started,
    Requested { request: Uuid, resumed: bool },
    Submitted { object: Option<String> },
    Completed { outputs: BTreeMap<String, Value> },
    Failed { error: String },
    Withheld { needs: Vec<Key<Address>> },
}

#[derive(Debug)]
pub struct Execution<Address, E> {
    pub completed: BTreeMap<Key<Address>, Outputs>,
    pub failed: BTreeMap<Key<Address>, E>,
    pub withheld: BTreeMap<Key<Address>, Vec<Key<Address>>>,
}

// --- [TASKS]

pub struct Task<'run, Address> {
    pub change: &'run Change<Address>,
    inputs: BTreeMap<&'run str, Supplied<'run>>,
    events: &'run (dyn Fn(Event<Address>) + Send + Sync),
}

#[derive(Debug, Clone, Copy)]
enum Supplied<'run> {
    Value(&'run Value),
    Secret(&'run SecretString),
}

impl<Address: Debug> Debug for Task<'_, Address> {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result { out.debug_struct("Task").field("change", &self.change).field("inputs", &self.inputs).finish_non_exhaustive() }
}

impl<Address: Clone + Display> Task<'_, Address> {
    pub fn input<T: DeserializeOwned>(&self, name: &str) -> Result<T, Refusal<Address>> {
        let unusable = |source| self.refused(Fault::Input { name: name.to_owned(), source });
        match self.inputs.get(name) {
            Some(Supplied::Value(value)) => serde_path_to_error::deserialize(*value).map_err(|source| unusable(Some(source))),
            Some(Supplied::Secret(_)) | None => Err(unusable(None)),
        }
    }

    pub fn secret(&self, name: &str) -> Result<&SecretString, Refusal<Address>> {
        match self.inputs.get(name) {
            Some(Supplied::Secret(secret)) => Ok(secret),
            Some(Supplied::Value(_)) | None => Err(self.refused(Fault::Input { name: name.to_owned(), source: None })),
        }
    }

    pub fn report(&self, status: Status<Address>) { (self.events)(Event { change: self.change.key(), status }); }

    pub(crate) fn intent(&self) -> Intent<Address>
    where Address: Ord {
        let Change { address, account, protected, .. } = self.change;
        let inputs = self.change.inputs.iter().map(|(name, input)| match self.inputs.get(name.as_str()) {
            Some(Supplied::Value(value)) => (name.clone(), (*value).clone()),
            Some(Supplied::Secret(_)) | None => (name.clone(), Value::String(input.to_string())),
        });
        let dependencies = self.change.needs().into_iter().map(|need| &need.address).filter(|&needed| needed != address).cloned().collect();
        Intent { inputs: Value::Object(inputs.collect()), account: account.clone(), dependencies, protected: *protected }
    }

    pub(crate) fn refused(&self, fault: Fault) -> Refusal<Address> { Refusal { address: self.change.address.clone(), fault } }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

impl<Address: Clone + Debug + Display + Ord> Graph<Address> {
    pub async fn execute<E: Error>(
        &self,
        limit: NonZero<usize>,
        events: &(dyn Fn(Event<Address>) + Send + Sync),
        apply: impl AsyncFn(&Task<'_, Address>) -> Result<Outputs, E>,
    ) -> Execution<Address, E> {
        let finished = self.order.iter().map(|&node| (node, SetOnce::<Option<Outputs>>::new())).collect::<BTreeMap<_, _>>();
        let permits = Semaphore::new(limit.get());
        let changes = self.order.iter().map(async |&node| {
            let change = &self.changes[node];
            let needs = join_all(self.changes.neighbors(node).map(async |need| (self.changes[need].key(), waited(&finished, need).await))).await;
            let (supplied, stopped): (BTreeMap<_, _>, Vec<_>) = needs.into_iter().partition_map(|(need, outputs)| match outputs {
                Some(outputs) => Either::Left((need, outputs)),
                None => Either::Right(need),
            });
            let inputs = change.inputs.iter().filter_map(|(name, input)| Some((name.as_str(), supply(input, &supplied)?))).collect();
            let task = Task { change, inputs, events };
            let result = match stopped.as_slice() {
                [] => {
                    let _permit = permits.acquire().await;
                    task.report(Status::Started);
                    apply(&task).await.map_err(Either::Left)
                }
                _ => Err(Either::Right(stopped)),
            };
            task.report(match &result {
                Ok(outputs) => Status::Completed { outputs: outputs.values().map(|(name, value)| (name.to_owned(), value.clone())).collect() },
                Err(Either::Left(error)) => Status::Failed { error: Report::new(error).to_string() },
                Err(Either::Right(producers)) => Status::Withheld { needs: producers.clone() },
            });
            let (outputs, incomplete) = result.map_or_else(|cause| (None, Some((change.key(), cause))), |outputs| (Some(outputs), None));
            finished.get(&node)?.set(outputs).ok().and(incomplete)
        });
        let incomplete = changes.collect::<FuturesUnordered<_>>().collect::<Vec<_>>().await;
        let (failed, withheld) = incomplete.into_iter().flatten().partition_map(|(key, cause)| match cause {
            Either::Left(error) => Either::Left((key, error)),
            Either::Right(needs) => Either::Right((key, needs)),
        });
        let completed = finished.into_iter().filter_map(|(node, outputs)| Some((self.changes[node].key(), outputs.into_inner()??))).collect();
        Execution { completed, failed, withheld }
    }
}

async fn waited(finished: &BTreeMap<NodeIndex, SetOnce<Option<Outputs>>>, node: NodeIndex) -> Option<&Outputs> { finished.get(&node)?.wait().await.as_ref() }

fn supply<'run, Address: Ord>(input: &'run Input<Address>, supplied: &BTreeMap<Key<Address>, &'run Outputs>) -> Option<Supplied<'run>> {
    match input {
        Input::Known(value) => Some(Supplied::Value(value)),
        Input::Output { producer, name, .. } => {
            let Outputs { values, secrets } = supplied.get(producer)?;
            values.get(name).map(|produced| Supplied::Value(&produced.value)).or_else(|| secrets.get(name).map(Supplied::Secret))
        }
    }
}
