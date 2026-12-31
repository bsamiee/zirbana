use itertools::Itertools;

use crate::container::Container;
use crate::environment::Environment;
use crate::errors::{Refusal, Site, repeated};
use crate::grant::{Access, Grant, KnownSince, offered};
use crate::overrides::Binding;
use crate::reference::{EnvironmentAddress, Segment};
use crate::route::{Addressed, Visibility};
use crate::values::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check(view: View<'_>, environment: &Environment) -> Vec<Refusal> {
    let own = EnvironmentAddress { backend: view.document.backend.clone(), environment: environment.id.clone() };
    let rows = view.site().rows("grants", &environment.grants);
    let twice = rows.clone().flat_map(|(at, Grant { from, to, .. })| to.iter().map(move |consumer| ((from, consumer), at.key("to"))));
    let twice = repeated(twice, |(from, consumer)| format!("another grant already gives `{from}` to `{consumer}`"));
    rows.flat_map(|(at, grant)| grant.check(&at, view, &own)).chain(twice).collect()
}

impl Grant {
    fn check(&self, at: &Site, view: View<'_>, own: &EnvironmentAddress) -> Vec<Refusal> {
        let Self { from, to, access, fields } = self;
        let (kind, offer) = (from.kind(), offered(from.kind()));
        let ungranted = offer.iter().flat_map(|offer| fields.iter().filter(|field| !offer.fields.contains(field)));
        let ungranted = ungranted.map(|field| at.key("fields").refuse(format!("a grant of the kind {kind} gives no `{}`", field.member())));
        let unwritable = offer.iter().find(|offer| *access == Access::Write && offer.known != KnownSince::Login);
        let faults = at.faults([
            (&["from"], self.unavailable(view).err()),
            (&["to"], to.contains(own).then(|| format!("`{own}` owns it"))),
            (&["access"], unwritable.map(|_| format!("a grant of the kind {kind} gives an address and no data to change"))),
        ]);
        faults.chain(ungranted).collect()
    }

    fn unavailable(&self, view: View<'_>) -> Result<(), String> {
        let from = &self.from;
        let requested = || {
            let requests = view.apps().flat_map(|app| app.resources.iter().filter(move |(key, request)| request.address(&app.id, key) == *from).map(move |(key, _)| view.binding(app, key)));
            match requests.map(|binding| matches!(binding, Some((_, Binding::Granted(_) | Binding::Endpoint(_))))).reduce(|one, other| one || other) {
                None => Err(format!("no app of {} requests `{from}`", view.site().subject)),
                Some(true) => Err(format!("`{from}` is bound to an object elsewhere. Whoever owns that object can grant it")),
                Some(false) => Ok(()),
            }
        };
        let published = || {
            let (routes, _) = view.addressed_routes();
            let answering =
                routes.iter().filter(|(_, Addressed { hostname, route, .. })| route.visibility == Visibility::Public && route.target.declared() == Some(from) && hostname.wildcard_domain().is_none());
            match answering.map(|(_, routed)| format!("`{}`", routed.hostname)).collect_vec().as_slice() {
                [_] => Ok(()),
                [] => Err(format!("a grant gives the public URL of `{from}`, which no public route with a name of its own reaches")),
                several => Err(format!("a grant gives one public URL, and `{from}` answers at {}", several.iter().join(" and "))),
            }
        };
        match from.segments() {
            [Segment::App(app), Segment::Database(_) | Segment::Cache(_) | Segment::Kv(_) | Segment::Bucket(_)] => view.app(app).and_then(|_| requested()),
            [Segment::Bucket(_)] => requested(),
            [Segment::App(app), Segment::Process(process)] => view.app(app)?.declared(process).and_then(|_| published()),
            [Segment::Container(name)] => view.usable::<Container>(name).and_then(|_| published()),
            [Segment::Machine(name)] => view.server(name).map(drop),
            _ => Err(format!("a grant covers a database, cache, key-value store, bucket, process, container or machine, and `{from}` is none")),
        }
    }
}
