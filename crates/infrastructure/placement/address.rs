use serde::{Serialize, Serializer};
use zirbana::names::{Domain, Name};
use zirbana::reference::{Id, Kind, Owner, ProcessReference};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, derive_more::Display, derive_more::From)]
pub enum Address {
    App(Id<{ Kind::App }>),
    Process(ProcessReference),
    Container(Id<{ Kind::Container }>),
    Daemon(Id<{ Kind::Daemon }>),
    #[display("instance:{_0}")]
    Instance(Name),
    Resource(Owner),
    #[display("route:{_0}")]
    Route(Domain),
    Machine(Id<{ Kind::Machine }>),
}

impl<T: Clone> From<&T> for Address
where Self: From<T>
{
    fn from(value: &T) -> Self { value.clone().into() }
}

impl Serialize for Address {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> { serializer.collect_str(self) }
}
