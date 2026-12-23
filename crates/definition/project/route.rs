use core::net::IpAddr;
use core::num::NonZero;
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use email_address::{EmailAddress, Options};
use itertools::Itertools;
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
use crate::errors::{InvalidValue, Refusal, Site, grouped, repeated};
use crate::names::Domain;
use crate::network::Endpoint;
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
            Err(value::Error { .. }) => word.parse().map(Self::Container).map_err(E::custom::<InvalidValue>),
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

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn hosts(environment: &Environment) -> impl Iterator<Item = ((Visibility, Domain), Site)> {
    let routes = Site::from(&environment.id).key("routes");
    let answered = environment.routes.iter().enumerate().filter_map(move |(index, route)| Some(((route.visibility, environment.route_address(route).ok()??.fqdn), routes.index(index))));
    grouped::<_, _, Vec<_>>(answered.map(|(host, at)| (host, [at]))).into_iter().filter_map(|(host, sites)| Some((host, sites.into_iter().next()?)))
}

pub(crate) fn check(environment: &Environment, declared: &BTreeMap<&Id<{ Kind::App }>, Option<&App>>) -> Vec<Refusal> {
    let list = Site::from(&environment.id).key("routes");
    let rows = environment.routes.iter().enumerate().map(|(index, route)| (list.index(index), route, environment.route_address(route))).collect_vec();
    let unported = |target: &Target| match target {
        Target::Process(reference) => match environment.process(declared, reference) {
            Ok(Some((app, process))) if app.serving_port(process).is_none() => Some(format!("{reference} listens on no port")),
            Ok(_) => None,
            Err(reason) => Some(reason),
        },
        Target::Container(id) => match environment.containers.iter().filter(|container| container.id == *id).at_most_one() {
            Ok(None) => Some(format!("`{}` holds no `{id}`", environment.id)),
            Ok(Some(container)) if container.port.is_none() => Some(format!("`{id}` states no `port`")),
            Ok(Some(_)) | Err(_) => None,
        },
        Target::Identity => None,
    };
    let refused = rows.iter().flat_map(|(at, route, address)| {
        let public = route.visibility == Visibility::Public && matches!(environment.route_zone(route), Some(DnsZone::Cloudflare(_)));
        let named = match address {
            Ok(Some(_)) => None,
            Ok(None) => Some(at.key("zone").refuse(format!("`{}` states no `zone` to answer under", environment.id))),
            Err(invalid) => Some(at.key("subdomain").refuse(invalid.to_string())),
        };
        let edge = (route.edge.is_some() && !public).then(|| at.key("edge").refuse("a tunnel needs a public route in a Cloudflare zone"));
        let query = route.path.as_ref().is_some_and(HttpPath::has_query).then(|| at.key("path").refuse("a route path holds no query string"));
        [named, edge, unported(&route.target).map(|reason| at.key("target").refuse(reason)), query].into_iter().flatten()
    });
    let addressed = rows.iter().filter_map(|(at, route, address)| Some(((route.visibility, &address.as_ref().ok()?.as_ref()?.fqdn), route, at)));
    let directories = addressed.clone().filter(|(_, route, _)| matches!(route.target, Target::Identity)).map(|(host, ..)| host).collect::<BTreeSet<_>>();
    let claims = addressed.map(|(host, route, at)| {
        let path = route.path.as_ref().filter(|path| path.as_ref() != "/" && !directories.contains(&host));
        ((host, path), at.clone())
    });
    let claimed = repeated(claims, |((_, host), path)| format!("`{host}{}` is stated more than once", path.map_or("", AsRef::as_ref)));
    refused.chain(claimed).collect()
}

fn contact_address<'de, D: Deserializer<'de>>(deserializer: D) -> Result<EmailAddress, D::Error> {
    let found = String::deserialize(deserializer)?;
    EmailAddress::parse_with_options(&found, Options::default().without_display_text()).map_err(D::Error::custom)
}
