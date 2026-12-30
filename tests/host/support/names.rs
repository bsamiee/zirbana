use core::error::Error;
use core::future::pending;
use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::pin::pin;
use core::time::Duration;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::process::Stdio;
use std::sync::{Arc, OnceLock, nonpoison};

use base64::Engine;
use base64::prelude::BASE64_STANDARD;
use bollard::query_parameters::EventsOptions;
use futures::StreamExt;
use futures::future::join_all;
use http::{Method, StatusCode, Uri, header};
use itertools::Itertools;
use serde_json::{Map, Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use tokio::sync::watch;
use tokio::task::spawn_blocking;
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;
use zirbana::decoding::read;
use zirbana::reference::Address;
use zirbana_accounts_tests::{Bytes, Cloud, Outcome, Reply, Request, Shelf, reply};
use zirbana_dns_tests::{Hierarchy, Impairment, Symptom};
use zirbana_docker_tests::{Network, Service};
use zirbana_faults::Pause;

use crate::support::deployment::{WITHIN, eventually};
use crate::support::machines::Machine;
use crate::support::{BUSYBOX, home};

// --- [VALUES] --------------------------------------------------------------------------

const ENTER: &str = r#"mount --bind "$0" /etc/resolv.conf && exec "$@""#;

const TOKEN: &str =
    "eyJhIjoiMDIzZTEwNWY0ZWNlZjhhZDljYTMxYTgzNzJkMGMzNTMiLCJ0IjoiZjcwZmY5ODUtYTRlZi00NjQzLWJiYmMtNGEwZWQ0ZmM4NDE1IiwicyI6Ik1EQXdNREF3TURBd01EQXdNREF3TURBd01EQXdNREF3TURBd01EQXdNREE9In0=";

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
        [ -e /tmp/left ] && exit 1
        /busybox wget -qO- --header "Host: $1" --header 'X-Forwarded-For: 203.0.113.9' "$2"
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

const RECORDS: &str = "/client/v4/zones/shop/dns_records";

const TUNNELS: &str = "/client/v4/accounts/023e105f4ecef8ad9ca31a8372d0c353/cfd_tunnel";

const NAME_SERVER: &str = "ns.test";

pub(crate) const AUTHORITY: &str = "acme.test";

const CLOUDFLARE_IPV4: Ipv4Addr = Ipv4Addr::new(104, 16, 0, 1);

const CLOUDFLARE_IPV6: Ipv6Addr = Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0x6810, 1);

pub(crate) const TTL: Duration = Duration::from_secs(30);

// --- [TYPES] ---------------------------------------------------------------------------

// --- [ZONE]

#[derive(Debug)]
struct Connected {
    token: String,
    connectors: BTreeMap<String, Uuid>,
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

#[derive(Debug, Clone)]
pub(crate) struct Names {
    shelf: Arc<Shelf>,
    folder: Arc<TempDir>,
    zone: &'static str,
    published: watch::Sender<Vec<Value>>,
    dns: Arc<OnceLock<Hierarchy<1>>>,
    authority: Arc<OnceLock<Authority>>,
    tunnel: Arc<nonpoison::Mutex<Connected>>,
}

#[async_trait::async_trait]
impl Cloud for Names {
    async fn answer(&self, request: Request<Bytes>) -> Reply {
        if let Some(authority) = self.authority.get().filter(|_| request.headers().get(header::HOST).is_some_and(|host| host == AUTHORITY)) {
            return authority.answer(request).await.unwrap_or_else(|error| reply(StatusCode::BAD_GATEWAY, error.to_string()));
        }
        let (path, is_read) = (request.uri().path(), *request.method() == Method::GET);
        let shown = |result: &Value| reply(StatusCode::OK, json!({ "success": true, "result": result }).to_string());
        let described = |id: &Uuid| json!({ "id": id.to_string(), "conns": [{}] });
        match path.rsplit_once('/') {
            Some((_, "token")) if is_read => shown(&json!(self.tunnel.lock().token)),
            Some((_, "connections")) if is_read => shown(&self.tunnel.lock().connectors.values().map(described).collect()),
            Some((_, "connections")) => {
                let left = request.uri().query().and_then(|query| query.strip_prefix("client_id=")).unwrap_or_default();
                self.tunnel.lock().connectors.retain(|_, id| id.to_string() != left);
                shown(&Value::Null)
            }
            Some((TUNNELS, _)) if *request.method() == Method::PATCH => {
                self.tunnel.lock().token = BASE64_STANDARD.encode(request.body());
                shown(&json!({}))
            }
            Some((tunnel, id)) if is_read && tunnel.ends_with("/connectors") => {
                let found = self.tunnel.lock().connectors.values().find(|connector| connector.to_string() == id).map(described);
                found
                    .map_or_else(|| reply(StatusCode::NOT_FOUND, json!({ "success": false, "errors": [{ "code": 1_003, "message": "not found" }], "result": null }).to_string()), |found| shown(&found))
            }
            _ if !is_read && path.starts_with(RECORDS) => {
                let answer = self.shelf.answer(request).await;
                self.publish().await.map_or_else(|error| reply(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()), |()| answer)
            }
            _ => self.shelf.answer(request).await,
        }
    }

    async fn reset(&self) -> Outcome { self.shelf.reset().await }

    fn is_near(&self) -> bool { false }
}

impl Names {
    pub(crate) fn new(zone: &'static str, shelf: Shelf) -> io::Result<Self> {
        Ok(Self {
            shelf: Arc::new(shelf),
            folder: Arc::new(home()?),
            zone,
            published: watch::Sender::default(),
            dns: Arc::default(),
            authority: Arc::default(),
            tunnel: Arc::new(nonpoison::Mutex::new(Connected { token: TOKEN.to_owned(), connectors: BTreeMap::new() })),
        })
    }

    pub(crate) async fn start(&self, network: &Network) -> Result<(), Box<dyn Error>> {
        let dns = Hierarchy::start(network, [NAME_SERVER])?;
        dns.delegate(&format!("{}. NS {NAME_SERVER}.", self.zone))?;
        fs_err::write(self.folder.path().join("resolv.conf"), format!("nameserver {}\n", dns.resolver_address()))?;
        self.dns.set(dns).map_err(|_| "the name servers of this zone run already")?;
        Ok(self.publish().await?)
    }

    pub(crate) async fn start_authority(&self, network: &Network) -> Outcome<reqwest::Certificate> {
        let (address, [network, ip]) = network.place();
        Service::pebble(&format!("{}:53", self.dns()?.resolver_address()), "/test/config/pebble-config.json", &[&network, &ip])?;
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

    pub(crate) fn guide(&self, machine: &Machine) -> Outcome {
        let resolver = self.dns()?.resolver_address().to_string();
        machine.exec(&["sh", "-c", r#"echo "nameserver $0" >/etc/resolv.conf"#, &resolver])?;
        Ok(())
    }

    pub(crate) fn entered(&self, engine: &Command) -> Result<Command, Box<dyn Error>> {
        let (stated, mut entered) = (engine.as_std(), Command::new("unshare"));
        entered.args(["--user", "--map-root-user", "--mount", "sh", "-c", ENTER]).arg(self.folder.path().join("resolv.conf")).arg(stated.get_program()).args(stated.get_args());
        entered.env_clear().envs(stated.get_envs().filter_map(|(name, value)| Some((name, value?))));
        entered.current_dir(stated.get_current_dir().ok_or("the engine runs in a checkout")?);
        entered.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        Ok(entered)
    }

    // --- [RECORDS]

    pub(crate) async fn records(&self) -> Vec<Value> { self.held(RECORDS).await.as_array().cloned().unwrap_or_default() }

    pub(crate) async fn publishes(&self, is_expected: impl Fn(&Value) -> bool) { drop(self.published.subscribe().wait_for(|records| records.iter().any(&is_expected)).await); }

    pub(crate) fn lag(&self) -> Result<Impairment<'_>, Box<dyn Error>> {
        let [server] = &self.dns()?.servers;
        Ok(server.impair(Symptom::Lag)?)
    }

    pub(crate) async fn held(&self, path: &str) -> Value {
        let answer = self.shelf.answer(Request::builder().uri(path).body(Bytes::new()).unwrap_or_default()).await;
        read::<Map<String, Value>>(answer.body()).ok().and_then(|mut object| object.remove("result")).unwrap_or_default()
    }

    fn dns(&self) -> Result<&Hierarchy<1>, &'static str> { self.dns.get().ok_or("no name server of this zone runs") }

    async fn publish(&self) -> io::Result<()> {
        let records = self.records().await;
        let lines = records.iter().format_with("", |record, line| {
            let [name, kind, content] = ["name", "type", "content"].map(|field| text(record, field));
            match (record.get("proxied"), record.get("ttl")) {
                (Some(Value::Bool(true)), _) => line(&format_args!("{name}. A {CLOUDFLARE_IPV4}\n{name}. AAAA {CLOUDFLARE_IPV6}\n")),
                (_, Some(ttl)) => line(&format_args!("{name}. {ttl} {kind} {content}\n")),
                (_, None) => line(&format_args!("{name}. {kind} {content}\n")),
            }
        });
        let zone = format!("@ NS {NAME_SERVER}.\n{lines}");
        self.dns.get().map_or(Ok(()), |dns| dns.servers.iter().try_for_each(|server| server.serve(self.zone, &zone)))?;
        self.published.send_replace(records);
        Ok(())
    }

    // --- [TUNNELS]

    pub(crate) fn connected(&self) -> Vec<String> { self.tunnel.lock().connectors.keys().cloned().collect() }

    async fn forget_stopped(self, docker: bollard::Docker, container: String, connector: Uuid) {
        let filters = HashMap::from([("container".to_owned(), vec![container]), ("event".to_owned(), ["kill", "die"].map(str::to_owned).into())]);
        pin!(docker.events(Some(EventsOptions { since: None, until: None, filters: Some(filters) }))).next().await;
        self.tunnel.lock().connectors.retain(|_, id| *id != connector);
    }

    async fn configuration(&self) -> Option<Value> {
        let tunnel = self.held(TUNNELS).await.pointer("/0/id")?.as_str()?.to_owned();
        Some(self.held(&format!("{TUNNELS}/{tunnel}/configurations")).await)
    }

    async fn origin(&self) -> Option<String> {
        let configuration = self.configuration().await?;
        let rule = configuration.pointer("/config/ingress")?.as_array()?.iter().find(|rule| rule.get("hostname").is_none())?;
        rule.get("service")?.as_str().filter(|service| !service.starts_with("http_status:")).map(str::to_owned)
    }
}

// --- [VISITORS]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Destination {
    Address(IpAddr),
    Cloudflare,
}

impl Destination {
    const fn lifetime(self) -> Duration {
        match self {
            Self::Address(_) => TTL,
            Self::Cloudflare => Duration::from_mins(5),
        }
    }
}

impl From<IpAddr> for Destination {
    fn from(address: IpAddr) -> Self {
        match address {
            IpAddr::V4(CLOUDFLARE_IPV4) | IpAddr::V6(CLOUDFLARE_IPV6) => Self::Cloudflare,
            address => Self::Address(address),
        }
    }
}

pub(crate) struct Visitors<'case> {
    names: &'case Names,
    entrances: Vec<&'case Machine>,
    hosts: [&'case str; 2],
    page: &'case str,
    browser: reqwest::Client,
    cached: nonpoison::Mutex<BTreeMap<(&'case str, Destination), Instant>>,
}

impl<'case> Visitors<'case> {
    pub(crate) fn new(names: &'case Names, entrances: impl IntoIterator<Item = &'case Machine>, hosts: [&'case str; 2], page: &'case str) -> reqwest::Result<Self> {
        let browser = reqwest::Client::builder().no_proxy().pool_max_idle_per_host(0).timeout(Duration::from_secs(5)).build()?;
        Ok(Self { names, entrances: entrances.into_iter().collect(), hosts, page, browser, cached: nonpoison::Mutex::default() })
    }

    pub(crate) async fn during<T>(&self, work: impl Future<Output = Outcome<T>>) -> Outcome<T> {
        let [first, second] = self.hosts.map(async |host| self.interruption(host).await);
        tokio::select! {
            biased;
            interruption = first => Err(interruption),
            interruption = second => Err(interruption),
            done = work => done,
        }
    }

    pub(crate) async fn arrive(&self) -> Outcome { join_all(self.hosts.map(async |host| self.arrive_at(host).await)).await.into_iter().collect() }

    pub(crate) async fn download(&self, host: &str, entrance: &Machine) -> Outcome<String> {
        if self.names.connected().iter().any(|name| name == entrance.name()) {
            Ok(self.carried(entrance, host, "/download").await?.ok_or("the connector left during the download")?)
        } else {
            let download = self.browser.get(format!("http://{}/download", entrance.address())).header(header::HOST, host).timeout(WITHIN);
            Ok(download.send().await?.error_for_status()?.text().await?)
        }
    }

    pub(crate) async fn visit_through_tunnel(&self, host: &str) -> Outcome<String> { self.visit(host, Destination::Cloudflare).await }

    pub(crate) fn forget(&self) { self.cached.lock().clear(); }

    async fn interruption(&self, host: &'case str) -> Box<dyn Error> {
        const BETWEEN: Duration = Duration::from_millis(20);
        loop {
            if let Err(interruption) = self.arrive_at(host).await {
                break interruption;
            }
            sleep(BETWEEN).await;
        }
    }

    async fn arrive_at(&self, host: &'case str) -> Outcome {
        let visits = self.resolve(host).await?.into_iter().map(async |destination| match self.visit(host, destination).await {
            Ok(page) if page == self.page => Ok(()),
            seen => Err(format!("a visitor whose resolver holds {destination:?} for {host} gets {seen:?} in place of {:?}", self.page).into()),
        });
        join_all(visits).await.into_iter().collect()
    }

    async fn resolve(&self, host: &'case str) -> Outcome<Vec<Destination>> {
        const ON_THE_WAY: Duration = Duration::from_secs(1);
        let answer = self.names.dns()?.resolver()?.lookup_ip(format!("{host}.")).await;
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
                let entered = self.entrances.iter().filter(|machine| connected.iter().any(|name| name == machine.name()));
                let visits = join_all(entered.map(async |machine| self.carried(machine, host, "/").await)).await.into_iter().collect::<Outcome<Vec<_>>>()?;
                let pages = visits.into_iter().flatten().collect::<BTreeSet<_>>();
                pages.into_iter().exactly_one().map_err(|pages| format!("the connectors at {connected:?} answer {host} with {:?}", pages.collect::<Vec<_>>()).into())
            }
        }
    }

    async fn carried(&self, entrance: &Machine, host: &str, path: &str) -> Outcome<Option<String>> {
        let origin = self.names.origin().await.ok_or("no tunnel leads to an origin")?;
        let tunnel = format!("zone:{}/tunnel", self.names.zone).parse::<Address>()?;
        loop {
            let Some(connector) = entrance.components().await?.remove(&tunnel) else { break Ok(None) };
            let answer = entrance.run(&connector, &["cloudflared", host, &format!("{origin}{path}"), "carry"]).await;
            if answer.is_err() && entrance.run(&connector, &["/busybox", "test", "-e", "/tmp/left"]).await.is_ok() {
                break Ok(None);
            }
            if answer.is_ok() || entrance.run(&connector, &["/busybox", "test", "!", "-e", "/tmp/left"]).await.is_ok() {
                break Ok(Some(answer?));
            }
        }
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONNECTORS]

fn creates_a_connector(_: &Method, uri: &Uri) -> bool { uri.path().ends_with("/containers/create") && uri.query().is_some_and(|query| query.contains("ingress.proxy-")) }

pub(crate) async fn connecting<T>(names: &Names, machine: &Machine, work: impl Future<Output = Outcome<T>>) -> Outcome<T> {
    let pause = Pause::after(0);
    let _interception = machine.intercept(&pause.point, creates_a_connector)?;
    let mut work = pin!(work);
    let replacing = async {
        let created = timeout(WITHIN, pause.during(pending::<()>())).await??;
        let configuration = names.configuration().await.ok_or("a connector is created before its tunnel")?;
        let connector = Uuid::new_v4();
        let program = format!("#!/busybox sh\nconnector={connector} token={} configuration='{configuration}'\n{STAND_IN}", names.tunnel.lock().token);
        let system = machine.system.clone();
        let replaced = spawn_blocking(move || system.exec(&["sh", "-c", REPLACE, BUSYBOX], &program)).await??;
        names.tunnel.lock().connectors.insert(machine.name().to_owned(), connector);
        let container = replaced.lines().next_back().ok_or("no connector was replaced")?.to_owned();
        drop(tokio::spawn(names.clone().forget_stopped(machine.docker.api().clone(), container, connector)));
        created.resume();
        Ok::<_, Box<dyn Error>>(())
    };
    tokio::select! {
        biased;
        done = &mut work => return done,
        replaced = replacing => replaced?,
    }
    work.await
}

// --- [RECORDS]

pub(crate) fn text<'value>(value: &'value Value, field: &str) -> &'value str { value.get(field).and_then(Value::as_str).unwrap_or_default() }

pub(crate) fn is_proxied(record: &Value) -> bool { record.get("proxied").and_then(Value::as_bool).unwrap_or_default() }
