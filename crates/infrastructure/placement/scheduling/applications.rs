use std::collections::{BTreeMap, BTreeSet};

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
        let links = document.apps.iter().filter(|app| present.contains(&app.id)).flat_map(|app| {
            app.resources.values().filter_map(move |request| match request {
                Request::Process(target) if target.app != app.id => Some((&app.id, target)),
                _ => None,
            })
        });
        let links = links.filter(|(_, target)| present.contains(&target.app)).collect::<Vec<_>>();
        let mut graph = DiGraphMap::<_, ()>::from_edges(links.iter().map(|(app, target)| (&target.app, *app)));
        present.iter().for_each(|&app| {
            graph.add_node(app);
        });
        let mut depth = BTreeMap::<_, usize>::new();
        let layers = tarjan_scc(&graph).into_iter().rev().flatten().map(|app| {
            let distance = graph.neighbors_directed(app, Direction::Incoming).filter_map(|parent| depth.get(parent).map(|depth| depth + 1)).max().unwrap_or_default();
            depth.insert(app, distance);
            (distance, [app.clone()])
        });
        let waves = grouped::<_, _, Vec<_>>(layers).into_values().collect();
        Self { waves, needs: grouped(links.into_iter().map(|(app, target)| (app.clone(), [target.clone()]))) }
    }
}
