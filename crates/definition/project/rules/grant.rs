use itertools::Itertools;

use crate::app::App;
use crate::errors::{InvalidValue, Refusal, repeated};
use crate::grant::Grant;
use crate::names::Key;
use crate::overrides::Binding;
use crate::reference::{Address, EnvironmentAddress, Id, ProcessReference, Segment};
use crate::route::{Addressed, Visibility};
use crate::rules::Scope;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { document, environment, site, .. } = scope;
    let rows = site.rows("grants", &environment.grants);
    let own = EnvironmentAddress { backend: document.backend.clone(), environment: environment.id.clone() };
    let refused = rows.clone().flat_map(|(at, grant @ Grant { from, to, .. })| {
        let owned = to.contains(&own).then(|| format!("`{own}` owns it"));
        grant.check(&at).into_iter().chain(at.faults([(&["from"], check_object(scope, from).err()), (&["to"], owned)]))
    });
    let twice = rows.flat_map(|(at, Grant { from, to, .. })| to.iter().map(move |consumer| ((from, consumer), at.key("to"))));
    refused.chain(repeated(twice, |(from, consumer)| format!("another grant already gives `{from}` to `{consumer}`"))).collect()
}

fn check_object(scope: &Scope<'_>, from: &Address) -> Result<(), String> {
    let Scope { environment, running, routes, .. } = scope;
    let is_foreign = |app: &App, key: &Key| matches!(scope.evaluation.view.binding(app, key), Some((_, Binding::Granted(_) | Binding::Endpoint(_))));
    let requested = || {
        let requests = running.iter().flat_map(|app| app.resources.iter().filter(move |(key, request)| request.address(&app.id, key) == *from).map(move |(key, _)| is_foreign(app, key)));
        match requests.reduce(|one, other| one || other) {
            None => Err(format!("no app of `{}` requests `{from}`", environment.id)),
            Some(true) => Err(format!("`{from}` is bound to an object elsewhere. Whoever owns that object can grant it")),
            Some(false) => Ok(()),
        }
    };
    let published = || {
        let answering =
            routes.iter().filter(|(_, Addressed { hostname, route, .. })| route.visibility == Visibility::Public && route.target.declared() == Some(from) && hostname.wildcard_domain().is_none());
        match answering.map(|(_, routed)| format!("`{}`", routed.hostname)).collect_vec().as_slice() {
            [_] => Ok(()),
            [] => Err(format!("a grant gives the public URL of `{from}`, which no public route with a name of its own reaches")),
            several => Err(format!("a grant gives one public URL, and `{from}` answers at {}", several.iter().join(" and "))),
        }
    };
    let reason = |invalid: InvalidValue| invalid.to_string();
    match from.segments() {
        [Segment::App(name), Segment::Database(_) | Segment::Cache(_) | Segment::Kv(_) | Segment::Bucket(_)] => scope.app(&Id::try_from(name.clone()).map_err(reason)?).and_then(|_| requested()),
        [Segment::Bucket(_)] => requested(),
        [Segment::App(_), Segment::Process(_)] => scope.process(&ProcessReference::try_from(from).map_err(reason)?).and_then(|_| published()),
        [Segment::Container(_)] => scope.absent(from.clone()).map_or_else(published, Err),
        [Segment::Machine(_)] => scope.undeployable(&Id::try_from(from).map_err(reason)?).map_or(Ok(()), Err),
        _ => Err(format!("a grant covers a database, cache, key-value store, bucket, process, container or machine, and `{from}` is none")),
    }
}
