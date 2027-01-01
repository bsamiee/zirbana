use core::fmt;
use core::future::{pending, ready};
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, OnceLock, nonpoison};

use futures::future::join_all;
use futures::stream::{FuturesUnordered, StreamExt, TryStreamExt};
use http::{Method, StatusCode, header};
use itertools::Itertools;
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::runtime::Runtime;
use tokio::sync::watch;
use tokio::time::Instant;
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::errors::grouped;
use zirbana::literal;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, reply};
use zirbana_declarations::{Acme, CertificateAuthority, acme};
use zirbana_deployment::state::work::Outputs;
use zirbana_dns_tests::{Hierarchy, Impairment, Symptom};
use zirbana_docker::containers::events::{Action, ContainerEvent};
use zirbana_docker_tests::{Call, Network, Service};
use zirbana_faults::Pause;
use zirbana_state::Scope;
use zirbana_state_tests::holder;

use crate::support::deployment::Deployment;
use crate::support::fixtures::{eventually, eventually_within, visited_every};
use crate::support::machines::{Machine, unblocked};
use crate::support::{BUSYBOX, WITHIN};

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const HOST: &str = "example.test";
pub(crate) const BESIDE: &str = "beside.example.test";
pub(crate) const TTL: u32 = 30;
pub(crate) const TUNNEL: &str = "zone:example.test/tunnel";

const AUTHORITY: &str = "acme.test";

const CLOUDFLARE: [(&str, IpAddr); 2] = [("A", IpAddr::V4(Ipv4Addr::new(104, 16, 0, 1))), ("AAAA", IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0x6810, 1)))];

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Destination {
    Address(IpAddr),
    Cloudflare,
}

impl Destination {
    pub(crate) fn of<const COUNT: usize>(entrances: [&Machine; COUNT]) -> BTreeSet<Self> { entrances.map(Self::from).into() }

    fn lifetime(self) -> Duration {
        match self {
            Self::Address(_) => Duration::from_secs(TTL.into()),
            Self::Cloudflare => Duration::from_mins(5),
        }
    }
}

impl From<&Machine> for Destination {
    fn from(entrance: &Machine) -> Self { Self::Address(entrance.address().into()) }
}

impl From<IpAddr> for Destination {
    fn from(address: IpAddr) -> Self { if CLOUDFLARE.iter().any(|(_, proxy)| *proxy == address) { Self::Cloudflare } else { Self::Address(address) } }
}

#[derive(Debug, Clone)]
pub(crate) struct Names {
    shelf: Arc<Shelf>,
    dns: Arc<Hierarchy<1>>,
    network: Network,
    authority: Arc<OnceLock<Authority>>,
    led: watch::Sender<BTreeMap<String, BTreeSet<Destination>>>,
}

impl Names {
    const NAME_SERVER: &str = "ns.test";
    const RECORDS: &str = "zones/shop/dns_records";

    pub(crate) fn start(network: &Network) -> io::Result<Self> {
        let shelf = Shelf::cloudflare(|objects| {
            objects.stock("zones/shop", &json!({ "name": HOST, "name_servers": [Self::NAME_SERVER], "plan": { "legacy_id": "enterprise" } }));
            objects.stock("zones/shop/ssl/certificate_packs", &json!([{ "hosts": [HOST, format!("*.{HOST}")], "status": "active" }]));
            objects.stock("zones/shop/custom_certificates", &json!([]));
        });
        let dns = Hierarchy::start(network, [Self::NAME_SERVER])?;
        dns.delegate(&format!("{HOST}. NS {}.", Self::NAME_SERVER))?;
        let names = Self { shelf: shelf.into(), dns: dns.into(), network: network.clone(), authority: Arc::default(), led: watch::Sender::default() };
        names.publish().map(|()| names)
    }

    pub(crate) fn resolver(&self) -> Ipv4Addr { self.dns.resolver_address() }
    pub(crate) fn guide(&self, machine: &Machine) -> io::Result<()> { machine.exec(&["sh", "-c", r#"echo "nameserver $0" >/etc/resolv.conf"#, &self.resolver().to_string()]).map(drop) }

    // --- [RECORDS]

    pub(crate) fn led(&self) -> BTreeMap<String, BTreeSet<Destination>> { self.led.borrow().clone() }
    pub(crate) fn leads(&self, host: &str) -> BTreeSet<Destination> { self.led().remove(host).unwrap_or_default() }

    pub(crate) async fn until_led_to(&self, destination: impl Into<Destination>) {
        let destination = destination.into();
        drop(self.led.subscribe().wait_for(|led| led.values().any(|destinations| destinations.contains(&destination))).await);
    }

    pub(crate) fn lag(&self) -> io::Result<Impairment<'_>> {
        let [server] = &self.dns.servers;
        server.impair(Symptom::Lag)
    }

    fn publish(&self) -> io::Result<()> {
        let records = self.shelf.change(|objects| objects.rows(Self::RECORDS).map(|(_, record)| serde_path_to_error::deserialize::<_, Record>(record)).collect::<Result<Vec<_>, _>>());
        let records = records.map_err(io::Error::other)?;
        let zone = format!("@ NS {}.\n{}", Self::NAME_SERVER, records.iter().format(""));
        self.dns.servers.iter().try_for_each(|server| server.serve(HOST, &zone))?;
        self.led.send_replace(grouped(records.into_iter().filter_map(|record| {
            let destination = record.destination()?;
            Some((record.name, [destination]))
        })));
        Ok(())
    }

    // --- [CERTIFICATES]

    pub(crate) async fn start_authority(&self) -> Outcome<reqwest::Certificate> {
        let (address, [network, ip]) = self.network.place();
        Service::pebble(&format!("{}:53", self.resolver()), "/test/config/pebble-config.json", &[&network, &ip])?;
        let client = reqwest::Client::builder().no_proxy().http1_only().user_agent(env!("CARGO_PKG_NAME")).tls_danger_accept_invalid_certs(true).timeout(Duration::from_secs(10)).build()?;
        let root = eventually(async || Ok(client.get(format!("https://{address}:15000/roots/0")).send().await?.error_for_status()?.bytes().await?)).await?;
        self.authority.set(Authority { address, client }).map_err(|_| "the authority of this zone runs already")?;
        Ok(reqwest::Certificate::from_pem(&root)?)
    }

    pub(crate) async fn suggest_renewal(&self, certificate: &str) -> Outcome {
        let Authority { address, client } = self.authority.get().ok_or("no authority of this zone runs")?;
        let window = json!({ "suggestedWindow": { "start": "2026-01-01T00:00:00Z", "end": "2026-01-02T00:00:00Z" } });
        let suggestion = json!({ "Certificate": certificate, "ARIResponse": window.to_string() });
        client.post(format!("https://{address}:15000/set-renewal-info/")).body(suggestion.to_string()).send().await?.error_for_status()?;
        Ok(())
    }

    // --- [TUNNELS]

    pub(crate) fn entrances(&self, host: &str) -> BTreeSet<Destination> {
        let reached = |destination: Destination| if destination == Destination::Cloudflare { self.connected() } else { [destination].into() };
        self.leads(host).into_iter().flat_map(reached).collect()
    }

    pub(crate) fn connected(&self) -> BTreeSet<Destination> {
        let connectors = self.tunnel().map(|tunnel| format!("{tunnel}/connections"));
        let origin = |connector: &Value| connector.pointer("/conns/0/origin_ip")?.as_str()?.parse().ok().map(Destination::Address);
        self.shelf.change(|objects| connectors.iter().flat_map(|connectors| objects.rows(connectors)).filter_map(|(_, connector)| origin(connector)).collect())
    }

    pub(crate) async fn connecting<T, const MACHINES: usize>(&self, shop: &Deployment<MACHINES>, work: impl Future<Output = Outcome<T>>) -> Outcome<T> {
        let creates_a_connector = |call: &Call| matches!(call, Call::Create { name: Some(name) } if name.contains("ingress.proxy-"));
        let created = shop.machines.each_ref().map(|machine| (machine, Pause::after(0)));
        let _interceptions = created.each_ref().try_map(|(machine, pause)| machine.intercept(&pause.point, creates_a_connector))?;
        let replacing = created.map(|(machine, pause)| self.replace(machine, pause)).into_iter().collect::<FuturesUnordered<_>>();
        tokio::select! {
            biased;
            done = work => done,
            Err(failure) = replacing.try_collect::<()>() => Err(failure),
        }
    }

    async fn replace(&self, machine: &Machine, pause: Pause) -> Outcome {
        const STAND_IN: &str = r#"
for word do
    case "$command" in --metrics) metrics=$word ;; esac
    command=$word
done
answer() { printf 'HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n%s' "${#1}" "$1"; }
requests() { /busybox pgrep -f 'cloudflared .* [c]arry' | /busybox wc -l; }
leave() {
    : >/tmp/left
    while [ "$(requests)" -gt 0 ]; do /busybox sleep 0.1; done
    exit
}
case "$command" in
    answer)
        read -r _ path _
        while read -r line && [ ${#line} -gt 1 ]; do :; done
        case "$path" in
            /ready) answer "{\"status\":200,\"readyConnections\":4,\"connectorId\":\"$connector\"}" ;;
            /config) answer "$configuration" ;;
            /metrics) answer "cloudflared_tunnel_concurrent_requests_per_tunnel $(requests)" ;;
        esac ;;
    carry)
        [ -e /tmp/left ] && exit
        origin=http://${configuration#*\"service\":\"http://}
        page=$(/busybox wget -qO- --header "Host: $1" --header 'X-Forwarded-For: 203.0.113.9' "${origin%%\"*}$2") && printf %s "$page" || [ -e /tmp/left ]
        exit ;;
    ready) exec /busybox wget -qO- "http://$metrics/ready" ;;
    run)
        [ "$TUNNEL_TOKEN" = "$token" ] || { echo 'Provided Tunnel token is not valid.' >&2; exit 255; }
        /busybox rm -f /tmp/left
        trap leave TERM
        /busybox nc -lk -s "${metrics%:*}" -p "${metrics##*:}" -e "$0" answer &
        wait ;;
    *) echo "cloudflared has no command $*" >&2; exit 1 ;;
esac
"#;
        const REPLACE: &str = r#"set -e
export DOCKER_HOST=unix:///srv/docker/engine.sock
folder=$(mktemp -d)
cat >"$folder/cloudflared"
chmod 755 "$folder/cloudflared"
connector=$(docker ps --all --quiet --no-trunc --filter 'name=ingress\.proxy-' | head -n 1)
donor=$(docker create "$0")
docker cp "$donor:/bin/busybox" "$folder/busybox"
docker cp "$folder/busybox" "$connector:/busybox"
docker cp "$folder/cloudflared" "$connector:/usr/local/bin/cloudflared"
docker rm "$donor"
rm -r "$folder"
echo "$connector""#;
        let created = pause.during(pending::<()>()).await?;
        let tunnel = self.tunnel().ok_or("a connector is created before its tunnel")?;
        let answered = async |part: &str| -> Outcome<Value> {
            let answer = self.shelf.answer(Request::get(format!("/client/v4/{tunnel}/{part}")).body(Bytes::new())?).await;
            Ok(read::<Value>(answer.body())?.get_mut("result").map_or_default(Value::take))
        };
        let (token, configuration, connector) = (answered("token").await?, answered("configurations").await?, Uuid::new_v4());
        let program = format!("#!/busybox sh\nconnector={connector} token={token} configuration='{configuration}'\n{STAND_IN}");
        let system = machine.system.clone();
        let replaced = unblocked(move || system.exec(&["sh", "-c", REPLACE, BUSYBOX], &program)).await?;
        let container = replaced.lines().next_back().ok_or("no connector was replaced")?.to_owned();
        let connection = format!("{tunnel}/connections/{connector}");
        self.shelf.change(|objects| objects.stock(&connection, &json!({ "conns": [{ "origin_ip": machine.address() }] })));
        let is_stop = move |event: &ContainerEvent| event.id == container && matches!(event.action, Action::Signalled | Action::Exited { .. });
        let (shelf, stops) = (Arc::clone(&self.shelf), machine.docker.events(Timestamp::now()).try_filter(move |event| ready(is_stop(event))));
        drop(tokio::spawn(async move {
            pin!(stops).next().await;
            shelf.change(|objects| objects.remove(&connection));
        }));
        created.resume();
        Ok(())
    }

    fn tunnel(&self) -> Option<String> {
        const TUNNELS: &str = "accounts/023e105f4ecef8ad9ca31a8372d0c353/cfd_tunnel";
        self.shelf.change(|objects| objects.rows(TUNNELS).find(|(_, tunnel)| tunnel.get("deleted_at").is_none_or(Value::is_null)).map(|(path, _)| path.clone()))
    }
}

#[async_trait::async_trait]
impl Cloud for Names {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        if let Some(authority) = self.authority.get().filter(|_| request.headers().get(header::HOST).is_some_and(|host| host == AUTHORITY)) {
            return authority.answer(request).await.unwrap_or_else(|error| reply(StatusCode::BAD_GATEWAY, error.to_string()));
        }
        let changes_records = *request.method() != Method::GET && request.uri().path().contains(Self::RECORDS);
        let answer = self.shelf.answer(request).await;
        changes_records.then(|| self.publish()).transpose().map_or_else(|error| reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()), |_| answer)
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }

    fn is_near(&self) -> bool { false }
}

pub(crate) struct Visitors<'case, const MACHINES: usize> {
    shop: &'case Deployment<MACHINES>,
    names: &'case Names,
    page: &'static str,
    browser: reqwest::Client,
    cached: nonpoison::Mutex<BTreeMap<(&'static str, Destination), Instant>>,
}

impl<'case, const MACHINES: usize> Visitors<'case, MACHINES> {
    pub(crate) fn new(shop: &'case Deployment<MACHINES>, names: &'case Names, page: &'static str) -> reqwest::Result<Self> {
        let browser = reqwest::Client::builder().no_proxy().pool_max_idle_per_host(0).timeout(Duration::from_secs(5)).build()?;
        Ok(Self { shop, names, page, browser, cached: nonpoison::Mutex::default() })
    }

    pub(crate) async fn during<T>(&self, work: impl Future<Output = Outcome<T>>) -> Outcome<T> {
        self.arrive().await?;
        let done = visited_every(Duration::from_millis(20), async || self.arrive().await, work).await?;
        self.arrive().await.map(|()| done)
    }

    pub(crate) async fn download(&self, entrance: &Machine) -> Outcome<String> {
        if self.names.connected().contains(&Destination::from(entrance)) {
            Ok(self.carried(entrance, HOST, "/download").await?.ok_or("the connector left during the download")?)
        } else {
            let download = self.browser.get(format!("http://{}/download", entrance.address())).header(header::HOST, HOST).timeout(WITHIN);
            Ok(download.send().await?.error_for_status()?.text().await?)
        }
    }

    pub(crate) async fn expire_answers(&self) -> Outcome {
        let claim = self.shop.store.open(&literal!(Name, "production"), Scope::everything(), &holder("resolvers")).await?;
        let expiring = claim.update(|state| {
            let publications = state.operations.values_mut().filter_map(|record| if let Outputs::Route(records) = &mut record.outputs_mut()?.values { Some(&mut records.publication) } else { None });
            publications.flat_map(|publication| &mut publication.cached).for_each(|answer| answer.until = Timestamp::now());
        });
        let expired = expiring.await;
        claim.release().await?;
        self.cached.lock().clear();
        Ok(expired?)
    }

    async fn arrive(&self) -> Outcome { join_all([HOST, BESIDE].map(async |host| self.arrive_at(host).await)).await.into_iter().collect() }

    async fn arrive_at(&self, host: &'static str) -> Outcome {
        let visits = self.resolve(host).await?.into_iter().map(async |destination| match self.visit(host, destination).await {
            Ok(page) if page == self.page => Ok(()),
            seen => Err(format!("a visitor whose resolver holds {destination:?} for {host} gets {seen:?} in place of {:?}", self.page).into()),
        });
        join_all(visits).await.into_iter().collect()
    }

    async fn resolve(&self, host: &'static str) -> Outcome<Vec<Destination>> {
        const ON_THE_WAY: Duration = Duration::from_secs(1);
        let answer = self.names.dns.resolver()?.lookup_ip(format!("{host}.")).await;
        let is_nameless = matches!(&answer, Err(error) if error.is_no_records_found());
        let (now, mut cached) = (Instant::now(), self.cached.lock());
        cached.extend(answer.iter().flat_map(|found| found.iter().map(Destination::from)).map(|destination| ((host, destination), now + destination.lifetime())));
        cached.retain(|_, until| *until > now + ON_THE_WAY);
        let known = cached.keys().filter(|(name, _)| *name == host).map(|(_, destination)| *destination).collect::<Vec<_>>();
        (!is_nameless && !known.is_empty()).then_some(known).ok_or_else(|| format!("a visitor who asks for {host} gets no address: {answer:?}").into())
    }

    async fn visit(&self, host: &str, destination: Destination) -> Outcome<String> {
        match destination {
            Destination::Address(address) => Ok(self.browser.get(format!("http://{address}/")).header(header::HOST, host).send().await?.error_for_status()?.text().await?),
            Destination::Cloudflare => {
                let connected = self.names.connected();
                let entrances = self.shop.machines.iter().filter(|machine| connected.contains(&Destination::from(*machine)));
                let visits = join_all(entrances.map(async |entrance| self.carried(entrance, host, "/").await)).await;
                let pages = visits.into_iter().filter_map(Result::transpose).collect::<Outcome<BTreeSet<_>>>()?;
                pages.into_iter().exactly_one().map_err(|pages| format!("the connectors at {connected:?} answer {host} with {:?}", pages.collect_vec()).into())
            }
        }
    }

    async fn carried(&self, entrance: &Machine, host: &str, path: &str) -> Outcome<Option<String>> {
        const TOLD: Duration = Duration::from_secs(5);
        while let Some(connector) = entrance.newest(TUNNEL).await? {
            let page = entrance.run(&connector, &["cloudflared", host, path, "carry"]).await;
            let has_left = async || -> Outcome {
                let runs = entrance.docker.container(&connector).await?.is_some_and(|held| held.is_running());
                Ok((!runs || entrance.newest(TUNNEL).await?.as_ref() != Some(&connector)).ok_or("the connector runs on")?)
            };
            if page.is_ok() || eventually_within(TOLD, has_left).await.is_err() {
                return Ok(Some(page?).filter(|page| !page.is_empty()));
            }
        }
        Ok(None)
    }
}

#[derive(Debug, Deserialize)]
struct Record {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    content: String,
    ttl: u32,
    proxied: bool,
}

impl Record {
    fn destination(&self) -> Option<Destination> { if self.proxied { Some(Destination::Cloudflare) } else { self.content.parse().ok().map(Destination::Address) } }
}

impl fmt::Display for Record {
    fn fmt(&self, zone: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { name, kind, content, ttl, .. } = self;
        match self.destination() {
            Some(Destination::Cloudflare) => CLOUDFLARE.iter().try_for_each(|(kind, address)| writeln!(zone, "{name}. {kind} {address}")),
            Some(Destination::Address(_)) | None => writeln!(zone, "{name}. {ttl} {kind} {content}"),
        }
    }
}

#[derive(Debug)]
struct Authority {
    address: Ipv4Addr,
    client: reqwest::Client,
}

impl Authority {
    async fn answer(&self, request: Request<Bytes>) -> reqwest::Result<Reply> {
        let (head, body) = request.into_parts();
        let asks_when_to_renew = head.uri.path().contains("/renewalInfo/");
        let answer = self.client.request(head.method, format!("https://{}:14000{}", self.address, head.uri)).headers(head.headers).body(body).send().await?;
        let (status, mut headers) = (answer.status(), answer.headers().clone());
        headers.remove(header::TRANSFER_ENCODING);
        headers.get_mut(header::RETRY_AFTER).filter(|_| asks_when_to_renew).into_iter().for_each(|pause| *pause = 0.into());
        let mut answered = reply(status, answer.bytes().await?);
        *answered.headers_mut() = headers;
        Ok(answered)
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn in_zone<const MACHINES: usize>(booting: impl Future<Output = Outcome<Deployment<MACHINES>>>, run: impl AsyncFnOnce(&Deployment<MACHINES>, &Names) -> Outcome) -> Outcome {
    let systems = Runtime::new()?;
    let mut shop = systems.block_on(booting)?;
    let names = Names::start(&shop.network)?;
    shop.author.resolve_through(names.resolver())?;
    shop.supplied(names.clone(), "CLOUDFLARE_API_TOKEN", async |_| run(&shop, &names).await)
}

pub(crate) fn account() -> Acme { acme("ops@example.test").authority(CertificateAuthority::new(format!("https://{AUTHORITY}/dir"))).profile("default") }
