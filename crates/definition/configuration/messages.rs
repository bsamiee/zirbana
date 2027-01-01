use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use heck::AsUpperCamelCase;
use itertools::Itertools;
use zirbana::app::App;
use zirbana::reference::{Address, Segment};
use zirbana::resource::connection::Capability;
use zirbana::resource::message::Reference;
use zirbana_bindings::messages::{Contract, Direction};
use zirbana_bindings::pascal;
use zirbana_bindings::types::{Shape, Type, Types};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Messages {
    pub(crate) names: BTreeMap<Address, String>,
    pub(crate) types: Types,
}

impl Messages {
    pub(crate) fn declared(&self) -> Option<&Types> { (!self.types.declarations.is_empty()).then_some(&self.types) }
}

impl From<&App> for Messages {
    fn from(app: &App) -> Self {
        let requests = app.connections().filter_map(|connection| {
            let direction = if connection.request.capabilities().contains(&Capability::Sender) { Direction::Sent } else { Direction::Received };
            Some((connection.address(), (direction, connection.request.message()?)))
        });
        let messages = requests.into_grouping_map().min_by_key(|_, (direction, _)| *direction).into_iter().collect::<BTreeMap<_, _>>();
        let mut taken = BTreeSet::new();
        let lowered = messages.into_iter().map(|(address, (direction, message))| {
            let (whole, schemas) = (Reference::default(), message.schemas());
            let queue = address.segments().last().and_then(Segment::name).map_or_default(ToString::to_string);
            let prefix = format!("{}Message", pascal(&queue));
            let root = iter::successors(Some(&whole), |reference| schemas.get(*reference)?.reference()).last();
            let name = |_: Direction, reference: &Reference| if root == Some(reference) { String::new() } else { AsUpperCamelCase(reference.names().join("_")).to_string() };
            let ([mut annotations], types) = Types::lower([Contract::new(direction, schemas)], &prefix, &mut taken, name);
            ((address, if let Some(Type(Shape::Named(name))) = annotations.remove(&whole) { name } else { prefix }), types.declarations)
        });
        let (names, declarations): (_, Vec<_>) = lowered.unzip();
        Self { names, types: Types { declarations: declarations.into_iter().flatten().collect(), ..Types::default() } }
    }
}
