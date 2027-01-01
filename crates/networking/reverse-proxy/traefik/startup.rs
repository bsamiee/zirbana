use core::f64::consts::SQRT_2;
use core::{iter, time::Duration};
use std::collections::BTreeMap;

use ipnet::IpNet;
use itertools::{Either, Itertools, chain};
use nonempty_collections::NEVec;
use secrecy::{ExposeSecret, SecretSlice};
use serde::{Deserialize, Serialize};
use zirbana_certificates::ExternalAccountKey;

use super::{Administration, Certificate, CertificateName, Routes};

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ENTRY_POINTS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Tls {
    Disabled,
    Optional,
    Terminated,
    Redirect { port: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, derive_more::Display)]
#[display(rename_all = "lowercase")]
pub enum AliasHeaders {
    Keep,
    Delete,
    Reject,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustedHeaders {
    Connection,
    Every,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shutdown {
    pub accepts_for: Duration = Duration::ZERO,
    pub finishes_within: Duration = Duration::from_secs(10),
}

impl Shutdown {
    const fn total(self) -> Duration { self.accepts_for.saturating_add(self.finishes_within) }

    fn options(self) -> [String; 2] {
        [format!("transport.lifeCycle.requestAcceptGraceTimeout={}ns", self.accepts_for.as_nanos()), format!("transport.lifeCycle.graceTimeOut={}ns", self.finishes_within.as_nanos())]
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryPoint<'name> {
    pub name: &'name str,
    pub port: u16,
    pub tls: Tls = Tls::Disabled,
    pub forwarded_headers: &'name [IpNet] = &[],
    pub trusted_headers: TrustedHeaders = TrustedHeaders::Connection,
    pub appends_peer: bool = true,
    pub requires_proxy: bool = false,
    pub proxy_protocol: &'name [IpNet] = &[],
    pub alias_headers: AliasHeaders = AliasHeaders::Delete,
    pub removed_headers: &'name [&'name str] = &["Forwarded"],
    pub sanitizes_path: bool = true,
    pub read_timeout: Option<Duration> = Some(Duration::from_mins(1)),
    pub shutdown: Shutdown = Shutdown { .. },
}

impl EntryPoint<'_> {
    pub const fn scheme(&self) -> &'static str {
        match self.tls {
            Tls::Terminated => "https",
            Tls::Disabled | Tls::Optional | Tls::Redirect { .. } => "http",
        }
    }

    pub(super) fn dropped_headers(&self) -> impl Iterator<Item = &str> {
        const UNVOUCHED: [&str; 9] = [
            "X-Forwarded-Host",
            "X-Forwarded-Method",
            "X-Forwarded-Prefix",
            "X-Forwarded-Scheme",
            "X-Forwarded-Tls-Client-Cert",
            "X-Forwarded-Tls-Client-Cert-Info",
            "X-Forwarded-Uri",
            "X-Real-Ip",
            "X-Scheme",
        ];
        let unvouched = match (self.trusted_headers, self.requires_proxy, self.forwarded_headers) {
            (TrustedHeaders::Connection, true, _) | (TrustedHeaders::Connection, false, [_, ..]) => UNVOUCHED.as_slice(),
            (TrustedHeaders::Connection, false, []) | (TrustedHeaders::Every, ..) => &[],
        };
        self.removed_headers.iter().chain(unvouched).copied()
    }

    fn arguments(self) -> impl Iterator<Item = String> {
        let Self { name, port, tls, forwarded_headers, appends_peer, proxy_protocol, alias_headers, sanitizes_path, read_timeout, shutdown, .. } = self;
        let fixed = [
            format!("address=:{port}"),
            format!("transport.respondingTimeouts.readTimeout={}ns", read_timeout.unwrap_or_default().as_nanos()),
            format!("http.aliasHeadersStrategy={alias_headers}"),
            format!("http.sanitizePath={sanitizes_path}"),
            format!("forwardedHeaders.notAppendXForwardedFor={}", !(appends_peer || forwarded_headers.is_empty())),
        ];
        let trusted = [("forwardedHeaders", forwarded_headers), ("proxyProtocol", proxy_protocol)].into_iter().filter(|(_, ranges)| !ranges.is_empty());
        let trusted = trusted.map(|(option, ranges)| format!("{option}.trustedIPs={}", ranges.iter().format(",")));
        let redirect = match tls {
            Tls::Disabled | Tls::Optional | Tls::Terminated => None,
            Tls::Redirect { port } => Some(format!("http.redirections.entryPoint.to=:{port}")),
        };
        chain!(fixed, shutdown.options(), trusted, redirect).map(move |option| format!("--entryPoints.{name}.{option}"))
    }
}

// --- [ORDERS]

#[derive(Debug, Clone, Copy)]
pub struct Authority<'names> {
    pub directory: &'names str,
    pub external_account: Option<&'names ExternalAccountKey> = None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile<'names> {
    pub name: &'names str,
    pub lifetime: Duration,
}

#[derive(Debug, Clone, Copy)]
pub struct Resolver<'names> {
    pub email: &'names str,
    pub http: EntryPoint<'names>,
    pub authority: Option<Authority<'names>> = None,
    pub profile: Option<Profile<'names>> = None,
}

impl Resolver<'_> {
    pub(super) const NAME: &str = "acme";
    pub(super) const STORAGE: &str = "acme.json";

    fn arguments(&self, folder: &str) -> impl Iterator<Item = String> {
        const PROVES_AFTER: Duration = Duration::from_secs(2);
        let Self { email, http, authority, profile } = *self;
        let account = [format!("storage={folder}/{}", Self::STORAGE), format!("email={email}")];
        let proof = [format!("httpChallenge.entryPoint={}", http.name), format!("httpChallenge.delay={}s", PROVES_AFTER.as_secs())];
        let authority = authority.into_iter().flat_map(|Authority { directory, external_account }| {
            let binding = external_account.map(|ExternalAccountKey { id, key }| [format!("eab.kid={id}"), format!("eab.hmacEncoded={}", key.expose_secret())]);
            iter::once(format!("caServer={directory}")).chain(binding.into_iter().flatten())
        });
        let profile = profile.into_iter().flat_map(|Profile { name, lifetime }| [format!("profile={name}"), format!("certificatesDuration={}", lifetime.as_secs().div_ceil(60 * 60))]);
        chain!(account, proof, authority, profile).map(|option| format!("--certificatesResolvers.{}.acme.{option}", Self::NAME))
    }
}

// --- [TELEMETRY]

#[derive(Debug, Clone, Copy)]
pub struct Metrics<'bounds> {
    pub bounds: &'bounds [Duration] = &[],
}

impl Metrics<'_> {
    fn arguments(self) -> [String; 4] {
        [
            "--metrics.prometheus=true".to_owned(),
            "--metrics.prometheus.addEntryPointsLabels=false".to_owned(),
            "--metrics.prometheus.addRoutersLabels=true".to_owned(),
            format!("--metrics.prometheus.buckets={}", self.seconds().format(",")),
        ]
    }

    fn seconds(self) -> impl Iterator<Item = f64> {
        const SHORTEST: f64 = 1.0 / 1024.0;
        const LONGEST: f64 = 64.0;
        let quarter = SQRT_2.sqrt();
        let doublings = iter::successors(Some(SHORTEST), |bound| Some(bound * 2.0));
        match self.bounds {
            [] => Either::Left(doublings.flat_map(move |bound| [1.0, quarter, SQRT_2, SQRT_2 * quarter].map(|step| bound * step)).take_while(|bound| *bound <= LONGEST)),
            bounds => Either::Right(bounds.iter().sorted_unstable().dedup().map(Duration::as_secs_f64)),
        }
    }
}

// --- [COMMAND]

#[derive(Debug, Clone, Copy)]
pub struct Startup<'names> {
    pub administration: Administration = Administration { .. },
    pub directory: &'names str,
    pub entry_points: &'names [EntryPoint<'names>],
    pub ping: Option<u16> = None,
    pub routes: &'names [(&'names str, &'names Routes)] = &[],
    pub certificates: &'names [(CertificateName<'names>, &'names Certificate)] = &[],
    pub resolver: Option<&'names Resolver<'names>> = None,
    pub metrics: Option<Metrics<'names>> = None,
}

impl Startup<'_> {
    pub fn command(&self) -> NEVec<String> { NEVec::from(("traefik".to_owned(), self.arguments().collect())) }
    pub fn healthcheck(&self) -> NEVec<String> { NEVec::from(("traefik".to_owned(), iter::once("healthcheck".to_owned()).chain(self.management_arguments()).collect())) }

    pub fn arguments(&self) -> impl Iterator<Item = String> {
        let entry_points = self.entry_points().filter(|entry| !entry.name.eq_ignore_ascii_case(Administration::ENTRY_POINT));
        chain!(
            ["--global.checkNewVersion=false".to_owned(), "--log.format=json".to_owned()],
            [format!("--providers.file.directory={}", self.directory), "--providers.providersThrottleDuration=0s".to_owned()],
            self.management_arguments(),
            entry_points.flat_map(EntryPoint::arguments),
            self.resolver.into_iter().flat_map(move |resolver| resolver.arguments(self.directory)),
            self.metrics.into_iter().flat_map(Metrics::arguments),
        )
    }

    pub fn files(&self) -> BTreeMap<String, SecretSlice<u8>> {
        let routes = self.routes.iter().map(|&(name, routes)| (name.to_owned(), routes.document(name)));
        let certificates = self.certificates.iter().map(|&(name, certificate)| (name.file(), name.document(certificate)));
        routes.chain(certificates).map(|(name, file)| (format!("{}/{name}.yml", self.directory), file.contents)).collect()
    }

    pub fn stop_timeout(&self) -> Duration {
        const CLOSES_WITHIN: Duration = Duration::from_secs(10);
        self.entry_points().map(|entry| entry.shutdown.total()).fold(self.management().total(), Duration::max).saturating_add(CLOSES_WITHIN)
    }

    fn entry_points(&self) -> impl Iterator<Item = EntryPoint<'_>> {
        let answering = self.resolver.map(|resolver| resolver.http).filter(|http| self.entry_points.iter().all(|entry| entry.name != http.name));
        self.entry_points.iter().copied().chain(answering)
    }

    fn management(&self) -> Shutdown { Shutdown { accepts_for: self.entry_points().map(|entry| entry.shutdown.accepts_for).max().unwrap_or_default(), .. } }

    fn management_arguments(&self) -> impl Iterator<Item = String> {
        let shutdown = self.management().options();
        let administration = (Administration::ENTRY_POINT, self.administration.address().to_string());
        let ping = self.ping.map(|port| ("ping", format!(":{port}")));
        let answering = ping.as_ref().map_or(Administration::ENTRY_POINT, |(name, _)| *name);
        let entry_points = iter::once(administration).chain(ping).flat_map(move |(name, address)| {
            let options = iter::once(format!("address={address}")).chain(shutdown.clone());
            options.map(move |option| format!("--entryPoints.{name}.{option}"))
        });
        chain!(["--api.insecure=true".to_owned(), "--api.dashboard=false".to_owned(), "--ping=true".to_owned()], [format!("--ping.entryPoint={answering}")], entry_points,)
    }
}
