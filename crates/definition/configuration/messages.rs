use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use heck::AsUpperCamelCase;
use itertools::Itertools;
use zirbana::app::App;
use zirbana::reference::{Address, Segment};
use zirbana::resource::message::Reference;
use zirbana::resource::queue::Role;
use zirbana_bindings::messages::{Contract, Direction};
use zirbana_bindings::pascal;
use zirbana_bindings::types::{Shape, Type, Types};

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub(crate) struct Messages {
    pub(crate) names: BTreeMap<Address, String>,
    pub(crate) types: Types,
}

impl From<&App> for Messages {
    fn from(app: &App) -> Self {
        let requests = app.resources.iter().filter_map(|(key, request)| {
            let direction = if request.queue_role() == Some(Role::Receiver) { Direction::Received } else { Direction::Sent };
            Some((request.address(&app.id, key), (direction, request.message()?)))
        });
        let messages = requests.into_grouping_map().min_by_key(|_, (direction, _)| *direction).into_iter().collect::<BTreeMap<_, _>>();
        let mut taken = BTreeSet::new();
        let lowered = messages.into_iter().map(|(address, (direction, message))| {
            let (whole, schemas) = (Reference::default(), message.schemas());
            let queue = address.segments().last().and_then(Segment::name).map_or_default(ToString::to_string);
            let prefix = format!("{}Message", pascal(&queue));
            let root = iter::successors(Some(&whole), |reference| schemas.get(*reference)?.reference()).last();
            let name = |_: Direction, reference: &Reference| if root == Some(reference) { prefix.clone() } else { format!("{prefix}{}", AsUpperCamelCase(reference.names().join("_"))) };
            let ([mut annotations], types) = Types::lower([Contract::new(direction, schemas)], &mut taken, name);
            ((address, if let Some(Type(Shape::Named(name))) = annotations.remove(&whole) { name } else { prefix }), types.declarations)
        });
        let (names, declarations): (_, Vec<_>) = lowered.unzip();
        Self { names, types: declarations.into_iter().flatten().collect::<BTreeMap<_, _>>().into() }
    }
}
