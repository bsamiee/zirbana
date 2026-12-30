use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;

use crate::app::App;
use crate::errors::{Refusal, contested, divided, grouped, prefixed, repeated};
use crate::provider::{DnsZone, cloudflare};
use crate::reference::{ProcessReference, Segment};
use crate::route::{Addressed, Edge, Entrance, Gateway, Route, Target, Translation, Visibility};
use crate::rules::Scope;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check_hostnames(scopes: &[Scope<'_>]) -> Vec<Refusal> {
    let first = scopes.iter().flat_map(|scope| scope.routes.iter().rev().map(|(at, routed)| ((routed.is_published(), &routed.hostname), at.clone())).collect::<BTreeMap<_, _>>());
    repeated(first, |(_, hostname)| format!("another environment already answers at `{hostname}`. Give one of them a `label`"))
}

pub(super) fn check(scope: &Scope<'_>) -> Vec<Refusal> {
    check_routes(scope).into_iter().chain(check_paths(scope)).chain(check_records(scope)).chain(check_ingress(scope)).chain(check_certificates(scope)).collect()
}

fn check_routes(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, running, .. } = scope;
    let ported = environment.containers.iter().filter(|container| container.port.is_some()).map(|container| container.id.name()).collect::<BTreeSet<_>>();
    let unanswered = |target: &Target| {
        let address = target.declared()?;
        match (ProcessReference::try_from(address), address.segments()) {
            (Ok(ProcessReference { app, process }), _) => scope.app(&app).map_or_else(Some, |app| app?.served(&process).err()),
            (Err(_), [Segment::Container(name)]) => scope.absent(address.clone()).or_else(|| (!ported.contains(name)).then(|| format!("`{address}` states no `port`"))),
            (Err(_), _) => Some(format!("a route reaches a process, a container or `identity`, and `{address}` is none of them")),
        }
    };
    let stated = site.rows("routes", &environment.routes).flat_map(|(at, route)| {
        let (target, zone) = (&route.target, environment.route_zone(route));
        let unzoned = zone.is_none().then(|| format!("{target} has no DNS zone to answer under. State `zone` here or in `{}`", environment.id));
        let untunnelled = route.edge.as_ref().and(zone).and_then(|zone| match (route.visibility, zone) {
            (Visibility::Public, DnsZone::Cloudflare(_)) => None,
            (Visibility::Public, _) => Some(format!("a tunnel publishes in a Cloudflare zone, and `{}` is at another provider", zone.id())),
            (Visibility::Private, _) => Some(format!("a tunnel publishes {target}, and its route is private. Leave out one of the two")),
        });
        route.check(&at).into_iter().chain(at.faults([(&["target"], unanswered(target)), (&["zone"], unzoned), (&["edge"], untunnelled)]))
    });
    let listening = running.iter().copied().filter(|_| environment.zone.is_some() && environment.routes.is_empty()).flat_map(App::listening);
    let unrouted = listening.collect::<BTreeSet<_>>();
    let unchosen = (unrouted.len() > 1).then(|| {
        let several = unrouted.iter().format_with(", ", |address, write| write(&format_args!("`{address}`")));
        site.key("zone").refuse(format!("no route says which of {several} answers here"))
    });
    stated.chain(unchosen).collect()
}

fn check_paths(Scope { routes, .. }: &Scope<'_>) -> Vec<Refusal> {
    let directories = routes.iter().filter(|(_, routed)| routed.route.target == Target::Identity).map(|(_, routed)| routed.claim()).collect::<BTreeSet<_>>();
    let claims = routes.iter().map(|(at, routed)| {
        let path = routed.route.path.as_ref().filter(|path| AsRef::<str>::as_ref(path) != "/" && !directories.contains(&routed.claim()));
        ((routed.claim(), path.map(|path| path.segments().collect_vec())), at.clone())
    });
    contested(claims, |(claim @ (_, hostname), _), first| {
        if directories.contains(claim) {
            format!("`identity` takes all of `{hostname}`. Give the other route a subdomain of its own")
        } else {
            let earlier = routes.iter().find(|(at, _)| at == first).map(|(_, routed)| routed);
            format!("has the same path as the {}, at {}", prefixed("", earlier), first.field)
        }
    })
}

fn check_records(Scope { routes, .. }: &Scope<'_>) -> Vec<Refusal> {
    let published = routes.iter().filter(|(_, routed)| routed.is_published()).map(|(at, routed)| (routed.claim(), (routed.zone.id(), &routed.route.edge), at.clone()));
    let records = divided(published, |(visibility, hostname)| format!("one DNS record leads to `{hostname}`, and its {visibility} routes state different zones or edges"));
    let tunnels = routes.iter().filter(|(_, routed)| routed.route.visibility == Visibility::Public).filter_map(|(at, Addressed { zone, route, .. })| {
        let Edge::Tunnel(cloudflare::Tunnel { credential, origin, options, .. }) = route.edge.as_ref()?;
        Some((zone.id(), (credential, origin, options), at.key("edge")))
    });
    let tunnels = divided(tunnels, |zone| format!("one tunnel publishes the routes of `{zone}`, and they state it differently. Only `cache` can differ"));
    iter::chain(records, tunnels).collect()
}

fn check_ingress(scope: &Scope<'_>) -> Vec<Refusal> {
    let Scope { environment, site, routes, .. } = scope;
    let at = site.key("ingress");
    let Some(ingress) = &environment.ingress else {
        let unreceived = routes.first().map(|(_, routed)| at.refuse(format!("no machine receives the requests for `{}`. State an `ingress` on one of the environment's machines", routed.hostname)));
        return unreceived.into_iter().collect();
    };
    let unserved = at.rows("entrances", &ingress.entrances).filter_map(|(at, entrance)| match entrance {
        Entrance::Machine(machine) | Entrance::Translated(Translation { machine, .. }) => Some(at.key("machine").refuse(scope.undeployable(machine)?)),
        Entrance::Gateway(Gateway { cluster, .. }) => Some(at.key("cluster").refuse(scope.absent(cluster)?)),
    });
    let unanswered = routes.iter().filter(|_| ingress.is_clustered()).filter_map(|(at, Addressed { hostname, route, .. })| match (route.visibility, &route.edge) {
        (Visibility::Private, _) => Some(at.key("visibility").refuse(format!("a gateway answers public routes, and `{hostname}` is private. Add a machine to `entrances`"))),
        (Visibility::Public, Some(_)) => Some(at.key("edge").refuse(format!("the tunnel of `{hostname}` ends at a machine, and every entrance is a gateway. Add a machine to `entrances`"))),
        (Visibility::Public, None) => None,
    });
    let addressed = |route: &Route| matches!(route, Route { target: Target::Declared(_), edge: None, .. });
    let timed = routes.iter().find(|(_, Addressed { zone, route, .. })| addressed(route) && !matches!(zone, DnsZone::Cloudflare(_) | DnsZone::External { .. }));
    let untimed =
        timed.filter(|_| ingress.ttl.is_none()).map(|(_, routed)| at.key("ttl").refuse(format!("the provider of `{}` needs a time to live for each DNS record, such as 300", routed.zone.id())));
    ingress.check(&at).into_iter().chain(unserved).chain(unanswered).chain(untimed).collect()
}

fn check_certificates(Scope { environment, site, routes, .. }: &Scope<'_>) -> Vec<Refusal> {
    let at = site.keys(&["ingress", "certificates", "challenge"]);
    if let Some(zone) = environment.challenge_zone().filter(|zone| zone.managed().is_none()) {
        return vec![at.refuse(format!("the engine cannot write into `{}`, which is managed elsewhere. State a zone at its provider", zone.id()))];
    }
    let certificates = environment.certificates(routes.iter().map(|(_, routed)| routed));
    let unprovable = grouped::<_, _, BTreeSet<_>>(certificates.into_iter().filter_map(|(hostname, issuance)| Some((issuance.err()?, [hostname]))));
    let refused = unprovable.into_iter().map(|(reason, hostnames)| {
        let names = hostnames.iter().format_with(", ", |hostname, write| write(&format_args!("`{hostname}`")));
        let related = routes.iter().filter(|(_, routed)| routed.route.is_direct() && hostnames.contains(&routed.hostname)).map(|(at, _)| at.clone());
        Refusal { related: related.collect(), ..at.clone().refuse(format!("{names} cannot get a certificate: {reason}")) }
    });
    refused.collect()
}
