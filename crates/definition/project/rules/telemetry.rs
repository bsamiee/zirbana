use crate::environment::Environment;
use crate::errors::{Refusal, repeated};
use crate::monitoring::Indicator;
use crate::view::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: &View<'_>) -> Vec<Refusal> {
    let Environment { prometheus, alerts, objectives, monitoring, collection, .. } = view.environment;
    let site = view.site();
    let scrapes = site.rows("prometheus", prometheus);
    let endpoints = repeated(scrapes.clone().map(|(at, scrape)| (&scrape.endpoint, at.key("endpoint"))), |endpoint| format!("another entry already reads `{endpoint}`"));
    let targets = repeated(scrapes.map(|(at, scrape)| (scrape.identity(), at.key("instance"))), |target| format!("another endpoint already reports as `{target}`"));
    let rules = repeated(site.rows("alerts", alerts).map(|(at, alert)| (alert.rule.name.as_str(), at.key("rule"))), |name| format!("another rule is already named `{name}`"));
    let objectives = site.rows("objectives", objectives);
    let names = repeated(objectives.clone().map(|(at, held)| (&held.name, at.key("name"))), |name| format!("another objective is already named `{name}`"));
    let stores = collection.iter().flat_map(|held| site.key("collection").rows("stores", &held.stores)).map(|(at, store)| (&store.on, at.key("on")));
    let shared = repeated(stores.clone(), |machine| format!("another store already stands on `{machine}`"));

    let probing = monitoring.as_ref().and_then(|monitoring| monitoring.probe_from.as_ref()).map(|machine| (machine, site.keys(&["monitoring", "probeFrom"])));
    let probed = objectives.clone().filter_map(|(at, held)| Some((held.of.pinned()?, at.keys(&["of", "probe", "on"]))));
    let absent = stores.chain(probing).chain(probed).filter_map(|(machine, at)| Some(at.refuse(view.server(machine).err()?)));

    let uncounted = objectives.filter_map(|(at, held)| {
        let Indicator::Requests { to, .. } = &held.of else { return None };
        let is_routed = view.routes().any(|routed| routed.route.target.declared() == Some(to));
        (!is_routed).then(|| at.keys(&["of", "requests", "to"]).refuse(format!("no route leads to `{to}`, so nothing counts its requests")))
    });
    endpoints.into_iter().chain(targets).chain(rules).chain(names).chain(shared).chain(absent).chain(uncounted).collect()
}
