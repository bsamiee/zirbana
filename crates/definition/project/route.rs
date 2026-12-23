use core::net::IpAddr;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::BTreeMap;

use email_address::{EmailAddress, Options};
use itertools::{Either, Itertools};
use nonempty_collections::NEBTreeSet;
use schemars::transform::Transform;
use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::value::MapAccessDeserializer;
use serde::de::{Error, IntoDeserializer, MapAccess, Unexpected, value};
use serde::{Deserialize, Deserializer, Serialize};
use serde_with::serde_as;
use strum::VariantArray;

use crate::app::App;
use crate::app::process::{HttpPath, optional_route_path};
use crate::decoding::{ExternallyTagged, Tagged};
use crate::environment::Environment;
use crate::errors::{By, Field, Refusal, Row, Subject, grouped, repeated};
use crate::names::Domain;
use crate::network::Endpoint;
use crate::project::{Index, Lookup, duplicates};
use crate::provider::{DnsZone, cloudflare};
use crate::quantities::Duration;
use crate::reference::{Id, Kind, ProcessReference, ZoneId};
use crate::resource::Request;
use crate::schema::{Annotation, builder};
use crate::service::Part;

// --- [TYPES] ---------------------------------------------------------------------------

#[serde_as]
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[schemars(description = "A host name and path under its environment's zone, or a zone of its own, that reach a process, a container, or the \
    directory.")]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "route", module: "zirbana", positional: vec!["target"] })]
pub struct Route {
    #[schemars(description = "What it reaches, at that thing's `port`.")]
    #[serde_as(deserialize_as = "ExternallyTagged<Target>")]
    pub target: Target,
    #[schemars(description = "Labels under the zone it answers: the zone's apex unless stated, and the directory's `auth`.")]
    pub subdomain: Option<Domain> = None,
    #[schemars(description = "Path from `/` it answers under, every path below it included: `/` unless stated.")]
    #[schemars(with = "Option<String>")]
    #[serde(default, deserialize_with = "optional_route_path")]
    pub path: Option<HttpPath> = None,
    #[schemars(description = "How long the reverse proxy waits for an answer: its member's own unless stated.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "Zone it answers under, where it is another than its environment's.")]
    pub zone: Option<DnsZone> = None,
    #[serde(default)]
    pub visibility: Visibility = Visibility::Public,
    pub edge: Option<Edge> = None,
}

impl Route {
    pub(crate) fn subject(&self, zone: &ZoneId, subdomain: Option<&Domain>) -> Subject { Row::Route { zone: zone.clone(), subdomain: subdomain.cloned(), path: self.nested_path().cloned() }.into() }

    fn nested_path(&self) -> Option<&HttpPath> { self.path.as_ref().filter(|path| path.as_ref() != "/") }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    pub zone: ZoneId,
    pub subdomain: Option<Domain>,
    pub fqdn: Domain,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize, JsonSchema, VariantArray, derive_more::Display)]
#[serde(rename_all = "camelCase")]
#[display(rename_all = "lowercase")]
pub enum Visibility {
    #[default]
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Target {
    Identity,
    #[serde(untagged)]
    Process(ProcessReference),
    #[serde(untagged)]
    Container(Id<{ Kind::Container }>),
}

impl JsonSchema for Target {
    fn inline_schema() -> bool { true }

    fn schema_name() -> Cow<'static, str> { "Target".into() }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let (process, container) = (generator.subschema_for::<ProcessReference>(), generator.subschema_for::<Id<{ Kind::Container }>>());
        let mut identity = json_schema!({ "type": "string", "const": "identity" });
        Annotation::Uncalled(&Request::schema_name()).transform(&mut identity);
        json_schema!({ "anyOf": [process, container, identity] })
    }
}

impl<'de> Tagged<'de> for Target {
    const EXPECTED: &'static str = "a process, one object of `app` and `process`, a container's identity, or `identity`";

    fn word<E>(word: &str) -> Result<Self, E>
    where E: Error {
        match Part::deserialize(word.into_deserializer()) {
            Ok(Part::Identity) => Ok(Self::Identity),
            Ok(Part::Postgres | Part::Bucket | Part::Cache | Part::Kv | Part::Stream) => Err(E::invalid_value(Unexpected::Str(word), &Self::EXPECTED)),
            Err(value::Error { .. }) => word.parse().map(Self::Container).map_err(E::custom::<Refusal>),
        }
    }

    fn entries<A>(map: A) -> Result<Self, A::Error>
    where A: MapAccess<'de> {
        ProcessReference::deserialize(MapAccessDeserializer::new(map)).map(Self::Process)
    }
}

// --- [EDGE]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub enum Edge {
    #[serde(rename = "cloudflare.tunnel")]
    #[schemars(transform = builder(&[]))]
    Tunnel(cloudflare::Tunnel),
}

// --- [INGRESS]

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "ingress", module: "zirbana", positional: vec!["machine"] })]
pub struct Ingress {
    #[schemars(description = "The machine holding the stable route endpoint.")]
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Stable IPv4 and IPv6 addresses. An empty list asks for the machine's observed public addresses.")]
    #[serde(default)]
    pub addresses: Vec<IpAddr>,
    #[schemars(description = "Time to live for managed DNS records, in seconds.")]
    pub ttl: Option<NonZero<u32>>,
    pub certificates: Option<Acme>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(transform = Annotation::Builder { name: "acme", module: "zirbana", positional: vec!["email"] })]
pub struct Acme {
    #[schemars(description = "Contact address for the ACME account.")]
    #[serde(deserialize_with = "contact_address", serialize_with = "serde_with::As::<serde_with::DisplayFromStr>::serialize")]
    #[schemars(with = "String")]
    pub email: EmailAddress,
    #[schemars(description = "The ACME directory URL. Omit it to use the ingress provider's default.")]
    pub directory: Option<Endpoint>,
}

// --- [FINDINGS]

pub(crate) struct Findings {
    pub(crate) names: Vec<((Visibility, Domain), Subject)>,
    pub(crate) refusals: Vec<Refusal>,
    pub(crate) overlapping: Vec<Refusal>,
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn check(environment: &Environment, declared: &Index<'_, Id<{ Kind::App }>, App>) -> Findings {
    let within = Subject::from(&environment.id);
    let containers = Index::new(environment.containers.iter().map(|container| (&container.id, container)));
    let subject = |(route, address): &(&Route, Address)| route.subject(&address.zone, address.subdomain.as_ref());
    let (addressed, unaddressed): (Vec<_>, Vec<_>) = environment.routes.iter().partition_map(|route| match environment.route_address(route) {
        Ok(Some(address)) => Either::Left((route, address)),
        Ok(None) => Either::Right((route, None)),
        Err(refusal) => Either::Right((route, Some(refusal))),
    });
    let zone_of = |route: &Route| route.zone.as_ref().or(environment.zone.as_ref()).map(DnsZone::id).cloned();
    let (misnamed, zoneless): (Vec<_>, Vec<_>) = unaddressed.into_iter().partition(|(_, refusal)| refusal.is_some());
    let located = misnamed.iter().filter_map(|(route, _)| Some((*route, route.subject(&zone_of(route)?, route.subdomain.as_ref()))));
    let routes = addressed.iter().map(|routed| (routed.0, subject(routed))).chain(located).chain(zoneless.iter().map(|(route, _)| (*route, within.clone()))).collect::<Vec<_>>();
    let edge = routes.iter().filter_map(|(route, at)| {
        let zone = route.zone.as_ref().or(environment.zone.as_ref());
        (route.edge.is_some() && !(route.visibility == Visibility::Public && matches!(zone, Some(DnsZone::Cloudflare(_)))))
            .then(|| Refusal::unhonored(at.clone(), Field::Edge, By::TunnelAuthority, &within))
    });
    let is_ported = |at: Subject, target: &Target| match target {
        Target::Process(reference) => environment.process(declared, at, reference).map(|found| found.map(|(app, process)| app.serving_port(process).is_some())),
        Target::Container(id) => match containers.get(id) {
            Lookup::Missing => Err(Refusal::Unresolved { subject: at, names: Subject::from(id), within: Box::new(within.clone()) }),
            Lookup::Ambiguous => Ok(None),
            Lookup::Found(container) => Ok(Some(container.port.is_some())),
        },
        Target::Identity => Ok(Some(true)),
    };
    let unported = routes.iter().filter_map(|(route, at)| match is_ported(at.clone(), &route.target) {
        Ok(Some(true) | None) => None,
        Ok(Some(false)) => Some(Refusal::unhonored(at.clone(), Field::Target, By::Port, &within)),
        Err(refusal) => Some(refusal),
    });
    let host = |(route, address): &'_ (&Route, Address)| (route.visibility, address.fqdn.clone());
    let directories = addressed.iter().filter(|(route, _)| matches!(route.target, Target::Identity)).rev().map(|routed| (host(routed), subject(routed))).collect::<BTreeMap<_, _>>();
    let claimed = repeated(addressed.iter().map(|routed| (host(routed), subject(routed))))
        .into_iter()
        .filter_map(|(host, by)| directories.get(&host).map(|directory| Refusal::Duplicate { subject: directory.clone(), by }));
    let queried = routes.iter().filter(|(route, _)| route.path.as_ref().is_some_and(HttpPath::has_query)).map(|(_, at)| Refusal::unhonored(at.clone(), Field::RoutePath, By::RouteQuery, &within));
    let refusals = (!zoneless.is_empty())
        .then(|| Refusal::unhonored(within.clone(), Field::Routes, By::NoZone, &Subject::Backend))
        .into_iter()
        .chain(misnamed.iter().filter_map(|(_, refusal)| refusal.clone()))
        .chain(edge)
        .chain(unported)
        .chain(claimed)
        .chain(queried)
        .collect();
    let overlapping = grouped::<_, _, Vec<_>>(addressed.iter().map(|routed| ((host(routed), routed.0.nested_path()), [subject(routed)])))
        .into_iter()
        .filter_map(|((host, _), subjects)| match subjects.as_slice() {
            [] | [_] => None,
            _ if directories.contains_key(&host) => duplicates(subjects, within.clone()).next(),
            [first, ..] => Some(Refusal::Duplicate { subject: first.clone(), by: NEBTreeSet::new(within.clone()) }),
        })
        .collect();
    Findings { names: addressed.iter().map(|routed| (host(routed), within.clone())).collect(), refusals, overlapping }
}

fn contact_address<'de, D: Deserializer<'de>>(deserializer: D) -> Result<EmailAddress, D::Error> {
    let found = String::deserialize(deserializer)?;
    EmailAddress::parse_with_options(&found, Options::default().without_display_text()).map_err(D::Error::custom)
}
