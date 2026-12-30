use core::{fmt, iter, net::IpAddr, num::NonZero};
use std::collections::BTreeMap;

use ipnet::IpNet;
use itertools::Itertools;
use nonempty_collections::NEVec;
use schemars::JsonSchema;
use serde::{Deserialize, Deserializer, Serialize, de::Error};
use serde_untagged::UntaggedEnumVisitor;

use crate::decoding::{Either, OneOrMore};
use crate::errors::{Refusal, Site, listed, prefixed};
use crate::names::{Email, Hostname, HttpsEndpoint, Name, RoutePath, VariableName, domain, text};
use crate::network::host_bits;
use crate::provider::{DnsZone, ProviderName, cloudflare};
use crate::quantities::Duration;
use crate::reference::{Address, Id, Kind, ResourceOptions};
use crate::schema::{Annotation, builder, record, words};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ROUTES]

#[record]
#[schemars(description = "Map a hostname and path to an app process, container, or identity endpoint.", transform = builder(&["target"]))]
pub struct Route {
    #[schemars(description = "Process, container, or identity endpoint that receives matching requests.")]
    pub target: Target,
    #[schemars(description = "Subdomain within the DNS zone. `*` answers for every name one level below the zone that no other route names, and `*.eu` for those below `eu`. \
        Defaults to the zone apex for workloads and `auth` for identity.")]
    pub subdomain: Option<Subdomain> = None,
    #[schemars(description = "URL path prefix that matches the path and its descendants. Defaults to `/`.")]
    pub path: Option<RoutePath> = None,
    #[schemars(description = "Time the reverse proxy waits for an upstream response. Omit for no limit.")]
    pub timeout: Option<Duration> = None,
    #[schemars(description = "DNS zone override for this route. Defaults to the environment's zone.")]
    pub zone: Option<DnsZone> = None,
    #[schemars(description = "Who the route answers. `public` publishes its hostname in the DNS zone. `private` answers over HTTPS at port 8443 of the addresses the entrances have in the \
        environment's networks, \
        and a DNS zone at its provider leads the hostname there.")]
    pub visibility: Visibility = Visibility::Public,
    #[schemars(description = "Edge network that publishes the route without opening a port of an entrance. Every public route of one hostname states the same edge.")]
    pub edge: Option<Edge> = None,
    #[serde(flatten)]
    pub options: ResourceOptions = ResourceOptions { .. },
}

impl Route {
    pub(crate) const fn is_direct(&self) -> bool { matches!(self, Self { target: Target::Declared(_), visibility: Visibility::Public, edge: None, .. }) }

    pub(crate) fn is_wildcard(&self) -> bool { self.subdomain.as_ref().is_some_and(|subdomain| subdomain.as_ref().starts_with('*')) }

    pub(crate) fn check(&self, at: &Site) -> Option<Refusal> {
        let subdomain = self.subdomain.as_ref().filter(|_| self.target == Target::Identity && self.is_wildcard())?;
        Some(at.key("subdomain").refuse(format!("apps know `identity` by one hostname, and `{subdomain}` stands for many. State one name")))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema)]
pub struct Addressed {
    pub hostname: Hostname,
    pub zone: DnsZone,
    pub route: Route,
}

impl Addressed {
    #[must_use]
    pub fn published<'routes>(routes: impl IntoIterator<Item = &'routes Self>) -> BTreeMap<&'routes Hostname, Visibility> {
        let named = routes.into_iter().filter(|routed| routed.is_published()).map(|routed| (&routed.hostname, routed.route.visibility));
        named.into_grouping_map().min().into_iter().collect()
    }

    #[must_use]
    pub fn is_published(&self) -> bool { self.route.visibility == Visibility::Public || self.zone.managed().is_some() }

    pub(crate) const fn claim(&self) -> (Visibility, &Hostname) { (self.route.visibility, &self.hostname) }
}

impl fmt::Display for Addressed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { hostname, route: Route { target, path, timeout, visibility, edge, .. }, .. } = self;
        let (path, edge, timeout) = (prefixed("", path.as_ref()), prefixed(" via ", edge.as_ref()), prefixed(" with a timeout of ", *timeout));
        write!(f, "{visibility} route {hostname}{path} to {target}{edge}{timeout}")
    }
}

#[words]
pub enum Visibility {
    Public,
    Private,
}

#[record(derive_more::Display)]
#[serde(expecting = "expected a declared process or container, or `identity`")]
#[schemars(inline)]
pub enum Target {
    #[display("`identity`")]
    Identity,
    #[serde(untagged)]
    #[display("`{_0}`")]
    Declared(#[schemars(transform = Annotation::Reference(vec!["process", "container"]))] Address),
}

impl Target {
    #[must_use]
    pub const fn declared(&self) -> Option<&Address> {
        match self {
            Self::Declared(address) => Some(address),
            Self::Identity => None,
        }
    }
}

impl<T> From<T> for Target
where Address: From<T>
{
    fn from(value: T) -> Self { Self::Declared(value.into()) }
}

// --- [PATHS]

text! {
    Subdomain(named "a subdomain such as `api`, or `*` or `*.api` for every name one level below", &format!(r"\*|(?:\*\.)?{}", domain()), 253);
}

crate::Rewrite! { Subdomain }

// --- [EDGE]

#[record(derive_more::Display, derive_more::From)]
pub enum Edge {
    #[serde(rename = "cloudflare.tunnel")]
    #[schemars(transform = builder(&[]))]
    #[display("Cloudflare Tunnel{}", if _0.cache { " with caching" } else { "" })]
    Tunnel(cloudflare::Tunnel),
}

// --- [INGRESS]

#[record]
#[schemars(description = "Entrances that receive the requests for every route, and what holds for all of them.", transform = builder(&["entrances"]))]
pub struct Ingress {
    #[schemars(description = "Machines that answer the requests, each with all routes and certificates, and gateways of Kubernetes clusters. DNS records lead to every one of them. \
        Several keep the routes up when one is lost. State a machine with `addresses` where others than its own lead to it.")]
    #[schemars(with = "Either<Entrance, Vec<Entrance>>")]
    #[serde_as(deserialize_as = "OneOrMore")]
    pub entrances: NEVec<Entrance>,
    #[schemars(description = "Time to live for managed DNS records, in seconds. Amazon Route 53, Cloud DNS, Azure DNS and DigitalOcean need one.")]
    pub ttl: Option<NonZero<u32>> = None,
    #[schemars(description = "Account that orders the certificates of public routes, and of private routes in a zone at its provider. Omit to answer public routes over HTTP. \
        The environment's own authority issues to all other private routes.")]
    pub certificates: Option<Acme> = None,
    #[schemars(description = "Address ranges of proxies and load balancers in front of the entrances. Apps get the address and scheme of a visitor from what these forward. \
        The same headers from anybody else are dropped. Omit when visitors connect directly.")]
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trusted_proxies: Vec<IpNet> = Vec::new(),
}

impl Ingress {
    pub const HTTP_PORT: u16 = 80;
    pub const HTTPS_PORT: u16 = 443;
    pub const PRIVATE_HTTPS_PORT: u16 = 8443;

    pub fn ports(&self) -> impl Iterator<Item = u16> + Clone + use<> { iter::chain([Self::HTTP_PORT], self.certificates.as_ref().map(|_| Self::HTTPS_PORT)) }

    pub fn machines(&self) -> impl Iterator<Item = &Id<{ Kind::Machine }>> + Clone { self.entrances.iter().filter_map(Entrance::machine) }

    pub fn gateways(&self) -> impl Iterator<Item = &Gateway> + Clone { self.entrances.iter().filter_map(Entrance::try_as_gateway_ref) }

    pub(crate) fn is_clustered(&self) -> bool { self.machines().next().is_none() }

    pub(crate) fn check(&self, at: &Site) -> Vec<Refusal> {
        let Self { entrances, certificates, trusted_proxies, .. } = self;
        let twice = listed(&at.key("entrances"), entrances.iter().map(|entrance| entrance.machine().map_or_else(|| entrance.to_string(), ToString::to_string)));
        let unused = [("certificates", certificates.is_some()), ("trustedProxies", !trusted_proxies.is_empty())].into_iter().filter(|(_, is_stated)| self.is_clustered() && *is_stated);
        let unused = unused.map(|(field, _)| at.key(field).refuse("holds for machines, and every entrance here is a gateway, which your team configures in its cluster"));
        let ranges = at.rows("trustedProxies", trusted_proxies).filter_map(|(at, range)| Some(at.refuse(host_bits(range)?)));
        twice.into_iter().chain(unused).chain(ranges).collect()
    }
}

impl fmt::Display for Ingress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { entrances, ttl, certificates, trusted_proxies } = self;
        let proxies = (!trusted_proxies.is_empty()).then(|| trusted_proxies.iter().format(", "));
        let (ttl, acme) = (prefixed(" with DNS TTL ", ttl.map(|ttl| format!("{ttl}s"))), prefixed(" with ACME for ", certificates.as_ref()));
        write!(f, "{}{}{ttl}{acme}", entrances.iter().format(", "), prefixed(" behind ", proxies))
    }
}

#[record(strum::EnumTryAs, derive_more::Display, derive_more::From)]
#[serde(
    untagged,
    expecting = "expected a machine such as `machine:web`, an object with a `machine` and the `addresses` that lead to it, or one with a `cluster`, the `name` of its gateway and a `listener`"
)]
#[schemars(inline)]
pub enum Entrance {
    Machine(Id<{ Kind::Machine }>),
    Translated(Translation),
    Gateway(Gateway),
}

impl Entrance {
    #[must_use]
    pub const fn machine(&self) -> Option<&Id<{ Kind::Machine }>> {
        match self {
            Self::Machine(machine) | Self::Translated(Translation { machine, .. }) => Some(machine),
            Self::Gateway(_) => None,
        }
    }
}

#[record(derive_more::Display)]
#[schemars(rename = "Entrance", transform = builder(&["machine", "addresses"]))]
#[schemars(description = "Machine that receives requests at addresses other than its own, as behind address translation or a load balancer.")]
#[display("{machine} at {}", addresses.iter().format(", "))]
pub struct Translation {
    pub machine: Id<{ Kind::Machine }>,
    #[schemars(description = "Stable IPv4 and IPv6 addresses that DNS records lead to, in place of the public addresses of the machine.")]
    #[schemars(with = "Vec<IpAddr>", length(min = 1))]
    pub addresses: NEVec<IpAddr>,
}

#[record]
#[schemars(description = "Gateway of a Kubernetes cluster that answers public routes, as the Gateway API declares it. Your team runs it with its addresses, certificates and trusted proxies. \
    DNS records lead to the addresses it reports.", transform = builder(&["cluster", "name", "listener"]))]
pub struct Gateway {
    pub cluster: Id<{ Kind::Cluster }>,
    #[schemars(description = "Name of the `Gateway` object.")]
    pub name: Name,
    #[schemars(description = "Listener of the gateway that takes the routes.")]
    pub listener: Name,
    #[schemars(description = "Namespace of the gateway. Defaults to the one with the objects of this environment.")]
    pub namespace: Option<Name> = None,
}

impl fmt::Display for Gateway {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { cluster, name, listener, namespace } = self;
        write!(f, "listener {listener} of gateway {name}{} in {cluster}", prefixed(" of namespace ", namespace.as_ref()))
    }
}

// --- [CERTIFICATES]

#[record]
#[schemars(description = "Account at a certificate authority that orders TLS certificates.", transform = builder(&["email"]))]
pub struct Acme {
    #[schemars(description = "Contact address for the ACME account.")]
    pub email: Email,
    #[schemars(description = "Certificate authority to order from. Defaults to Let's Encrypt.")]
    pub authority: Option<Authority> = None,
    #[schemars(description = "Certificate profile that the authority offers. At Let's Encrypt, `shortlived` stands for certificates that last six days. Omit for the authority's default.")]
    pub profile: Option<ProviderName> = None,
    #[schemars(description = "How the authority sees that a hostname is yours. Defaults to `dns` for wildcards and beside a second entrance, and to `http` otherwise. \
        Beside a wildcard, every hostname in a zone at its provider takes `dns` too.")]
    pub challenge: Option<Challenge> = None,
}

impl fmt::Display for Acme {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { email, authority, profile, challenge } = self;
        let authority = prefixed(" at ", authority.as_ref().map(|authority| &authority.directory));
        write!(f, "{email}{authority}{}{}", prefixed(" with the profile ", profile.as_ref()), prefixed(" proven by ", challenge.as_ref()))
    }
}

#[record]
#[schemars(rename = "CertificateAuthority", description = "Certificate authority that issues over ACME, in place of Let's Encrypt.")]
pub struct Authority {
    #[schemars(description = "ACME directory URL over HTTPS.")]
    pub directory: HttpsEndpoint,
    #[schemars(description = "Account your team has at the authority. Google Trust Services and ZeroSSL issue to such accounts alone. Omit for an authority that asks for none.")]
    pub external_account: Option<ExternalAccount> = None,
}

#[record]
#[schemars(description = "Account at the authority to which it binds the ACME account (external account binding).")]
pub struct ExternalAccount {
    #[schemars(description = "Key ID that the authority issued.")]
    pub id: ProviderName,
    #[schemars(description = "Name of the supplier secret that holds the MAC key issued with the ID, in base64url as the authority shows it.")]
    pub key: VariableName,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, JsonSchema, strum::EnumTryAs, derive_more::Display, crate::Rewrite)]
#[serde(rename_all = "camelCase")]
#[schemars(description = "Proof that a hostname is yours, as a certificate authority asks for it.")]
pub enum Challenge {
    #[schemars(description = "Answer at port 80 of the only entrance. It proves hostnames that lead there, and no wildcard.")]
    #[display("http")]
    Http,
    #[schemars(description = "Record in the zone of the hostname, or in the environment's where the engine cannot write the former. It also proves wildcards and names nobody can reach yet.")]
    #[display("dns")]
    Dns,
    #[schemars(description = "Same as `dns`, with this zone in place of the environment's. Whoever owns such a hostname points its `_acme-challenge` there once.")]
    #[serde(untagged)]
    #[display("dns in `{}`", _0.id())]
    Zone(DnsZone),
}

impl<'de> Deserialize<'de> for Challenge {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        UntaggedEnumVisitor::new()
            .expecting("`http`, `dns` or a DNS zone at its provider")
            .string(|word| match word {
                "http" => Ok(Self::Http),
                "dns" => Ok(Self::Dns),
                _ => Err(Error::unknown_variant(word, &["http", "dns"])),
            })
            .map(|zone| zone.deserialize().map(Self::Zone))
            .deserialize(deserializer)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Issuance<'definition> {
    Http(&'definition Acme),
    Dns(&'definition Acme, &'definition DnsZone),
    Private,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, thiserror::Error)]
pub enum Unprovable {
    #[error("the authority asks one of the entrances over HTTP, and another one may hold the answer. State `dns`, or leave out `challenge`")]
    Entrances,
    #[error("an answer over HTTP proves one name and no wildcard. State `dns`, or leave out `challenge`")]
    Wildcard,
    #[error("the engine writes into no zone that could hold the proof. State one at its provider as `challenge`, and point `_acme-challenge` of the hostname to it")]
    Zone,
}
