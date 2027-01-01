use core::iter;
use std::collections::{BTreeMap, BTreeSet};

use itertools::Itertools;

use crate::app::App;
use crate::cluster::Cluster;
use crate::container::Container;
use crate::errors::{Refusal, Site, contested, divided, grouped, listed, prefixed, repeated};
use crate::network::host_bits;
use crate::provider::{DnsZone, cloudflare};
use crate::reference::Segment;
use crate::route::{Addressed, Entrance, Exposure, Gateway, Ingress, Route, Target, Translation};
use crate::rules::Place;
use crate::view::View;

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(super) fn check_hostnames(places: &[Place<'_>]) -> Vec<Refusal> {
    let first = places.iter().flat_map(|Place { view, .. }| view.addressed().0.iter().rev().map(|(at, routed)| ((routed.is_published(), &routed.hostname), at.clone())).collect::<BTreeMap<_, _>>());
    repeated(first, |(_, hostname)| format!("another environment already answers at `{hostname}`. Give one of them a `label`"))
}

pub(super) fn check(view: &View<'_>) -> Vec<Refusal> {
    let (site, environment, (routes, unaddressed)) = (view.site(), view.environment, view.addressed());
    let zones = divided(environment.zones().map(|(at, zone)| (zone.id(), zone, at)), |zone| format!("`{zone}` is one zone, and `{}` states it differently elsewhere", environment.id));
    let stated = site.rows("routes", &environment.routes).flat_map(|(at, route)| route.check(&at, view));
    let unrouted = view.apps().filter(|_| environment.zone.is_some() && environment.routes.is_empty()).flat_map(App::listening).collect::<BTreeSet<_>>();
    let unchosen = (unrouted.len() > 1).then(|| {
        let several = unrouted.iter().format_with(", ", |address, write| write(&format_args!("`{address}`")));
        site.key("zone").refuse(format!("no route says which of {several} answers here"))
    });
    let entered = match (&environment.ingress, routes.first()) {
        (Some(ingress), _) => ingress.check(&site.key("ingress"), view, routes),
        (None, Some((_, routed))) => vec![site.key("ingress").refuse(format!("no machine receives the requests for `{}`. State an `ingress` on one of the environment's machines", routed.hostname))],
        (None, None) => Vec::new(),
    };
    stated.chain(unaddressed.iter().cloned()).chain(zones).chain(unchosen).chain(check_paths(routes)).chain(check_records(routes)).chain(entered).chain(check_certificates(view, routes)).collect()
}

fn check_paths(routes: &[(Site, Addressed)]) -> Vec<Refusal> {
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

fn check_records(routes: &[(Site, Addressed)]) -> Vec<Refusal> {
    let published = routes.iter().filter(|(_, routed)| routed.is_published()).map(|(at, routed)| (routed.claim(), (routed.zone.id(), &routed.route.exposure), at.clone()));
    let records = divided(published, |(visibility, hostname)| format!("one DNS record leads to `{hostname}`, and its {visibility} routes state different zones or exposures"));
    let tunnels = routes.iter().filter_map(|(at, Addressed { zone, route, .. })| {
        let cloudflare::Tunnel { credential, origin, options, .. } = route.tunnel()?;
        Some((zone.id(), (credential, origin, options), at.key("exposure")))
    });
    let tunnels = divided(tunnels, |zone| format!("one tunnel publishes the routes of `{zone}`, and they state it differently. Only `cache` can differ"));
    iter::chain(records, tunnels).collect()
}

fn check_certificates(view: &View<'_>, routes: &[(Site, Addressed)]) -> Vec<Refusal> {
    let (at, environment) = (view.site().keys(&["ingress", "certificates", "challenge"]), view.environment);
    if let Some(zone) = environment.challenge_zone().filter(|zone| zone.managed().is_none()) {
        return vec![at.refuse(format!("the engine cannot write into `{}`, which is managed elsewhere. State a zone at its provider", zone.id()))];
    }
    let unprovable = grouped::<_, _, BTreeSet<_>>(routes.iter().filter_map(|(at, routed)| Some((environment.issuance(routed)?.err()?, [(&routed.hostname, at)]))));
    let refused = unprovable.into_iter().map(|(reason, stated)| {
        let names = stated.iter().map(|(hostname, _)| hostname).dedup().format_with(", ", |hostname, write| write(&format_args!("`{hostname}`")));
        Refusal { related: stated.iter().map(|&(_, at)| at.clone()).collect(), ..at.clone().refuse(format!("{names} cannot get a certificate: {reason}")) }
    });
    refused.collect()
}

// --- [ROUTES]

impl Route {
    fn check(&self, at: &Site, view: &View<'_>) -> impl Iterator<Item = Refusal> + use<> {
        let (Self { target, subdomain, .. }, zone) = (self, view.environment.route_zone(self));
        let unnamed = subdomain.as_ref().filter(|_| *target == Target::Identity && self.is_wildcard());
        let unnamed = unnamed.map(|subdomain| format!("apps know `identity` by one hostname, and `{subdomain}` stands for many. State one name"));
        let unanswered = target.declared().and_then(|address| match address.segments() {
            [Segment::App(app), Segment::Process(process)] => view.app(app).and_then(|app| app.served(process)).err(),
            [Segment::Container(name)] => view.usable::<Container>(name).and_then(|container| container.port.ok_or_else(|| format!("`{address}` states no `port`"))).err(),
            _ => Some(format!("a route reaches a process, a container or `identity`, and `{address}` is none of them")),
        });
        let unzoned = zone.is_none().then(|| format!("{target} has no DNS zone to answer under. State `zone` here or in `{}`", view.environment.id));
        let untunnelled = zone.filter(|zone| self.tunnel().is_some() && !matches!(zone, DnsZone::Cloudflare(_)));
        let untunnelled = untunnelled.map(|zone| format!("a tunnel publishes in a Cloudflare zone, and `{}` is at another provider", zone.id()));
        at.faults([(&["subdomain"], unnamed), (&["target"], unanswered), (&["zone"], unzoned), (&["exposure"], untunnelled)])
    }
}

// --- [ENTRANCES]

impl Ingress {
    fn check(&self, at: &Site, view: &View<'_>, routes: &[(Site, Addressed)]) -> Vec<Refusal> {
        let Self { entrances, ttl, certificates, trusted_proxies } = self;
        let twice = listed(&at.key("entrances"), entrances.iter().map(|entrance| entrance.machine().map_or_else(|| entrance.to_string(), ToString::to_string)));
        let ranges = at.rows("trustedProxies", trusted_proxies).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?)));
        let unserved = at.rows("entrances", entrances).filter_map(|(at, entrance)| match entrance {
            Entrance::Machine(machine) | Entrance::Translated(Translation { machine, .. }) => Some(at.key("machine").refuse(view.server(machine).err()?)),
            Entrance::Gateway(Gateway { cluster, .. }) => Some(at.key("cluster").refuse(view.usable::<Cluster>(cluster).err()?)),
        });
        let clustered = Some(self).filter(|ingress| ingress.is_clustered());
        let unused = [("certificates", certificates.is_some()), ("trustedProxies", !trusted_proxies.is_empty())].into_iter().filter(|(_, is_stated)| clustered.is_some() && *is_stated);
        let unused = unused.map(|(field, _)| at.key(field).refuse("holds for machines, and every entrance here is a gateway, which your team configures in its cluster"));
        let unanswered = clustered.into_iter().flat_map(|_| routes).filter_map(|(at, Addressed { hostname, route, .. })| {
            let reason = match route.exposure {
                Exposure::Public => return None,
                Exposure::Private => format!("a gateway answers public routes, and `{hostname}` is private. Add a machine to `entrances`"),
                Exposure::Tunnel(_) => format!("the tunnel of `{hostname}` ends at a machine, and every entrance is a gateway. Add a machine to `entrances`"),
            };
            Some(at.key("exposure").refuse(reason))
        });
        let timed = routes.iter().map(|(_, routed)| routed).filter(|routed| ttl.is_none() && routed.route.target.declared().is_some() && routed.route.tunnel().is_none());
        let untimed = timed.map(|routed| &routed.zone).find(|zone| !matches!(zone, DnsZone::Cloudflare(_) | DnsZone::External { .. }));
        let untimed = untimed.map(|zone| at.key("ttl").refuse(format!("the provider of `{}` needs a time to live for each DNS record, such as 300", zone.id())));
        twice.into_iter().chain(ranges).chain(unserved).chain(unused).chain(unanswered).chain(untimed).collect()
    }
}
