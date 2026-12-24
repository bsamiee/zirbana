use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;
use petgraph::Direction;
use petgraph::algo::tarjan_scc;
use petgraph::graphmap::DiGraphMap;
use zirbana::errors::grouped;
use zirbana::project::Document;
use zirbana::reference::{Id, Kind, ProcessReference};
use zirbana::resource::Request;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Applications {
    pub waves: Vec<Vec<Id<{ Kind::App }>>>,
    pub needs: BTreeMap<Id<{ Kind::App }>, BTreeSet<ProcessReference>>,
}

impl Applications {
    #[must_use]
    pub fn new<'document>(document: &'document Document, apps: impl IntoIterator<Item = &'document Id<{ Kind::App }>>) -> Self {
        let present = apps.into_iter().collect::<BTreeSet<_>>();
        let calls = document.apps.iter().filter(|app| present.contains(&app.id)).flat_map(|app| {
            app.resources.values().filter_map(|request| match request {
                Request::Process(target) if target.app != app.id && present.contains(&target.app) => Some((&app.id, target)),
                _ => None,
            })
        });
        let calls = calls.collect_vec();
        let mut graph = DiGraphMap::<_, ()>::from_edges(calls.iter().map(|(app, target)| (&target.app, *app)));
        present.iter().for_each(|app| _ = graph.add_node(*app));
        let layers = tarjan_scc(&graph).into_iter().rev().flatten().scan(BTreeMap::new(), |depths, app| {
            let depth = graph.neighbors_directed(app, Direction::Incoming).filter_map(|producer| depths.get(producer).map(|depth: &usize| depth + 1)).max().unwrap_or_default();
            depths.insert(app, depth);
            Some((depth, [app.clone()]))
        });
        let waves = grouped::<_, _, Vec<_>>(layers).into_values().collect();
        Self { waves, needs: grouped(calls.into_iter().map(|(app, target)| (app.clone(), [target.clone()]))) }
    }
}
