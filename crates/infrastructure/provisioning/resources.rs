use core::fmt::{Debug, Display};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;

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

    #[must_use]
    fn supplied(_: &Outputs<Self>) -> Option<Self::Supplied> { None }

    fn native_fields(observed: &Self::Observed) -> Result<Value, serde_json::Error> { serde_json::to_value(observed) }
}
