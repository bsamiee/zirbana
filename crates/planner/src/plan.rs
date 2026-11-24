//! What one `plan` or `apply` of `local` does on this computer, and the text and the JSON `plan` prints of it.
//!
//! The plan holds three plans in the order `apply` carries them out: the engine's guest on a Mac, the containers on its Docker, and the daemons
//! under its supervisor (decisions 399, 424, and 425).

use core::{fmt, iter};

use serde::{Serialize, Serializer};

use crate::colima::Guest;
use crate::docker::{self, Steps};
use crate::supervisor;

/// The three plans of `local`, each carried out once the one before it ends.
#[derive(Debug)]
pub struct Plan {
    /// What the engine's Colima guest needs, on a Mac alone.
    pub guest: Option<Guest>,
    /// The steps of the containers, none while the guest needs a start or a replacement before its Docker answers.
    pub containers: Option<Steps>,
    pub daemons: Vec<supervisor::Change>,
}

/// What a row names.
#[derive(Debug, Clone, Copy, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Thing {
    Image,
    Network,
    Container,
    Daemon,
}

/// What a change does to the thing it names.
#[derive(Debug, Clone, Copy, Serialize, derive_more::Display)]
#[serde(rename_all = "lowercase")]
#[display(rename_all = "lowercase")]
enum Act {
    Start,
    Restart,
    Replace,
    Unchanged,
    Pull,
    Create,
    Recreate,
    Update,
    Remove,
    Load,
    Reload,
    Write,
}

/// One change as `plan` prints it.
#[derive(Debug, Serialize)]
struct Row<'plan> {
    thing: Thing,
    name: &'plan str,
    change: Act,
}

/// The rows of each plan: what the guest needs, each change of the containers in the order of their steps, and each change of the daemons.
#[derive(Debug, Serialize)]
struct Rows<'plan> {
    guest: Option<Act>,
    containers: Option<Vec<Row<'plan>>>,
    daemons: Vec<Row<'plan>>,
}

impl Plan {
    fn rows(&self) -> Rows<'_> {
        let guest = self.guest.map(|guest| match guest {
            Guest::Start => Act::Start,
            Guest::Unchanged => Act::Unchanged,
            Guest::Restart => Act::Restart,
            Guest::Replace => Act::Replace,
        });
        let containers = self.containers.as_ref().map(|Steps { prepared, wanted, cleared }| {
            let rows = iter::chain(prepared, wanted).chain(cleared).map(|change| {
                let (thing, name, change) = match change {
                    docker::Change::Pull { image, digest: _ } => (Thing::Image, image.as_str(), Act::Pull),
                    docker::Change::CreateNetwork(network) => (Thing::Network, network.name.as_str(), Act::Create),
                    docker::Change::RemoveNetwork { name } => (Thing::Network, name.as_str(), Act::Remove),
                    docker::Change::Create(made) => (Thing::Container, made.name.as_str(), Act::Create),
                    docker::Change::Recreate(made) => (Thing::Container, made.name.as_str(), Act::Recreate),
                    docker::Change::Update { name, body: _ } => (Thing::Container, name.as_str(), Act::Update),
                    docker::Change::Unchanged { name } => (Thing::Container, name.as_str(), Act::Unchanged),
                    docker::Change::Remove { name } => (Thing::Container, name.as_str(), Act::Remove),
                };
                Row { thing, name, change }
            });
            rows.collect()
        });
        let daemons = self.daemons.iter().map(|change| {
            let (name, change) = match change {
                supervisor::Change::Load { name, files: _ } => (name, Act::Load),
                supervisor::Change::Reload { name, files: _ } => (name, Act::Reload),
                supervisor::Change::Write { name, files: _ } => (name, Act::Write),
                supervisor::Change::Unchanged { name } => (name, Act::Unchanged),
                supervisor::Change::Remove { name, files: _ } => (name, Act::Remove),
            };
            Row { thing: Thing::Daemon, name, change }
        });
        Rows { guest, containers, daemons: daemons.collect() }
    }
}

/// One line per row, `guest: <change>` first, and `<thing> <name>: <change>` for each change of the containers and the daemons, with a line in
/// place of the containers while no plan reached them.
impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Rows { guest, containers, daemons } = self.rows();
        if let Some(change) = guest {
            writeln!(f, "guest: {change}")?;
        }
        if containers.is_none() {
            writeln!(f, "containers: planned once the guest runs")?;
        }
        containers.iter().flatten().chain(&daemons).try_for_each(|Row { thing, name, change }| writeln!(f, "{thing} {name}: {change}"))
    }
}

/// The same rows as an object of `guest`, `containers`, and `daemons`, `null` for a guest of no Mac and for containers no plan reached.
impl Serialize for Plan {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where S: Serializer {
        self.rows().serialize(serializer)
    }
}
