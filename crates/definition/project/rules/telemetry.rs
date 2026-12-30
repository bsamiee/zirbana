use itertools::Itertools;

use crate::errors::{Refusal, repeated};
use crate::monitoring::Indicator;
use crate::rules::Scope;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(scope: &Scope<'_>) -> impl Iterator<Item = Refusal> {
    let Scope { environment, site, .. } = scope;
    let scrapes = site.rows("prometheus", &environment.prometheus);
    let endpoints = repeated(scrapes.clone().map(|(at, scrape)| (&scrape.endpoint, at.key("endpoint"))), |endpoint| format!("another entry already reads `{endpoint}`"));
    let targets = repeated(scrapes.map(|(at, scrape)| (scrape.identity(), at.key("instance"))), |target| format!("another endpoint already reports as `{target}`"));
    let rules = site.rows("alerts", &environment.alerts).map(|(at, alert)| (alert.rule.name.as_str(), at.key("rule")));
    let objectives = site.rows("objectives", &environment.objectives);
    let names = repeated(objectives.clone().map(|(at, held)| (&held.name, at.key("name"))), |name| format!("another objective is already named `{name}`"));
    let monitor = environment.monitoring.as_ref();
    let rehearsals = monitor.and_then(|monitor| monitor.rehearsals.as_ref());
    let missing = rehearsals.filter(|_| environment.backup.is_none()).map(|_| site.keys(&["monitoring", "rehearsals"]).refuse("a restore rehearsal needs a backup store"));
    let stores = environment.collection.iter().flat_map(|held| site.key("collection").rows("stores", &held.stores).map(|(at, store)| (at.key("on"), &store.on))).collect_vec();
    let shared = repeated(stores.iter().map(|(at, machine)| (*machine, at.clone())), |machine| format!("another store already stands on `{machine}`"));
    let assignments =
        [(site.keys(&["monitoring", "probeFrom"]), monitor.and_then(|held| held.probe_from.as_ref())), (site.keys(&["monitoring", "rehearsals", "on"]), rehearsals.and_then(|held| held.on.as_ref()))];
    let stores = stores.into_iter().map(|(at, machine)| (at, Some(machine)));
    let probed = objectives.clone().map(|(at, held)| (at.keys(&["of", "probe", "on"]), held.of.pinned()));
    let absent = assignments.into_iter().chain(stores).chain(probed).filter_map(move |(at, machine)| Some(at.refuse(scope.undeployable(machine?)?)));
    let uncounted = objectives.filter_map(|(at, held)| {
        let Indicator::Requests { to, .. } = &held.of else { return None };
        let is_routed = scope.routes.iter().any(|(_, routed)| routed.route.target.declared() == Some(to));
        (!is_routed).then(|| at.keys(&["of", "requests", "to"]).refuse(format!("no route leads to `{to}`, so nothing counts its requests")))
    });
    endpoints.into_iter().chain(targets).chain(shared).chain(repeated(rules, |name| format!("another rule is already named `{name}`"))).chain(names).chain(missing).chain(absent).chain(uncounted)
}
