use crate::environment::Environment;
use crate::errors::{Refusal, repeated};
use crate::monitoring::{Indicator, Rehearsals};
use crate::values::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: View<'_>, environment: &Environment) -> Vec<Refusal> {
    let Environment { prometheus, alerts, objectives, monitoring, collection, backup, .. } = environment;
    let site = view.site();
    let scrapes = site.rows("prometheus", prometheus);
    let endpoints = repeated(scrapes.clone().map(|(at, scrape)| (&scrape.endpoint, at.key("endpoint"))), |endpoint| format!("another entry already reads `{endpoint}`"));
    let targets = repeated(scrapes.map(|(at, scrape)| (scrape.identity(), at.key("instance"))), |target| format!("another endpoint already reports as `{target}`"));
    let rules = repeated(site.rows("alerts", alerts).map(|(at, alert)| (alert.rule.name.as_str(), at.key("rule"))), |name| format!("another rule is already named `{name}`"));
    let objectives = site.rows("objectives", objectives);
    let names = repeated(objectives.clone().map(|(at, held)| (&held.name, at.key("name"))), |name| format!("another objective is already named `{name}`"));
    let stores = collection.iter().flat_map(|held| site.key("collection").rows("stores", &held.stores)).map(|(at, store)| (&store.on, at.key("on")));
    let shared = repeated(stores.clone(), |machine| format!("another store already stands on `{machine}`"));

    let at = site.key("monitoring");
    let rehearsals = monitoring.as_ref().and_then(|monitoring| monitoring.rehearsals.as_ref());
    let unbacked = rehearsals.filter(|_| backup.is_none()).map(|_| at.key("rehearsals").refuse("a restore rehearsal needs a backup store"));
    let probing = monitoring.as_ref().and_then(|monitoring| monitoring.probe_from.as_ref()).map(|machine| (machine, at.key("probeFrom")));
    let rehearsing = rehearsals.and_then(|Rehearsals { on, .. }| on.as_ref()).map(|machine| (machine, at.keys(&["rehearsals", "on"])));
    let probed = objectives.clone().filter_map(|(at, held)| Some((held.of.pinned()?, at.keys(&["of", "probe", "on"]))));
    let absent = stores.chain(probing).chain(rehearsing).chain(probed).filter_map(|(machine, at)| Some(at.refuse(view.server(machine).err()?)));

    let (routes, _) = view.addressed_routes();
    let uncounted = objectives.filter_map(|(at, held)| {
        let Indicator::Requests { to, .. } = &held.of else { return None };
        let is_routed = routes.iter().any(|(_, routed)| routed.route.target.declared() == Some(to));
        (!is_routed).then(|| at.keys(&["of", "requests", "to"]).refuse(format!("no route leads to `{to}`, so nothing counts its requests")))
    });
    endpoints.into_iter().chain(targets).chain(rules).chain(names).chain(shared).chain(unbacked).chain(absent).chain(uncounted).collect()
}
