use std::collections::BTreeSet;
use std::sync::{Arc, nonpoison::Mutex};

use jsonc_parser::ParseOptions;
use jsonc_parser::cst::CstRootNode;
use reqwest::Url;
use serde_json::{Value, json};
use uuid::Uuid;
use zirbana_accounts::{Identity, Lookup, ObjectReference, Owner, Supplier};
use zirbana_accounts_tests::{Bytes, Cloud, Internet, Objects, Outcome, Request, Shelf, online};
use zirbana_machine::Machine;
use zirbana_mesh_networks::access::{Caller, Connection, Protocol};
use zirbana_mesh_networks::peers::Peer;
use zirbana_mesh_networks::{Enrollment, Membership, Mesh, MeshError, netbird, tailscale};
use zirbana_ssh_tests::with_host;

// --- [TYPES] ---------------------------------------------------------------------------

// --- [CONTROL_PLANES]

#[derive(Clone, Copy)]
pub(crate) struct ControlPlane {
    pub(crate) client: &'static str,
    pub(crate) peers: &'static str,
    pub(crate) keys: &'static str,
    pub(crate) mesh: fn(&[&str]) -> Outcome<Mesh>,
    pub(crate) shelf: fn() -> Shelf,
    pub(crate) openings: fn(&Objects) -> BTreeSet<Connection>,
    pub(crate) run: fn(&mut Program, &mut Objects, &str) -> (u32, String),
    pub(crate) rival: fn(&Request<Bytes>) -> Option<Request<Bytes>> = |_| None,
}

impl ControlPlane {
    pub(crate) fn opened(self, case: impl AsyncFnOnce(&World<'_>) -> Outcome) -> Outcome {
        let shelf = Arc::new((self.shelf)());
        online(Arc::clone(&shelf).preceded(1, self.rival), async |internet| case(&World::new(self, internet, shelf)?).await)
    }

    pub(crate) fn on_a_machine(self, case: impl AsyncFnOnce(&World<'_>) -> Outcome) -> Outcome {
        let shelf = Arc::new((self.shelf)());
        online(Arc::clone(&shelf).preceded(1, self.rival).in_real_time(), async |internet| {
            let world = World::new(self, internet, shelf)?;
            with_host(world.host(), async |client| case(&World { machine: client.into(), ..world }).await).await
        })
    }
}

// --- [PROGRAMS]

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Login {
    pub(crate) peer: String,
    pub(crate) name: String,
    pub(crate) network: String,
    pub(crate) is_paused: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Program {
    pub(crate) login: Option<Login>,
    pub(crate) has_ended: bool,
    pub(crate) commands: Vec<String>,
    users: BTreeSet<Uuid>,
}

// --- [WORLD]

#[derive(Clone)]
pub(crate) struct World<'internet> {
    pub(crate) plane: ControlPlane,
    pub(crate) internet: &'internet Internet,
    pub(crate) shelf: Arc<Shelf>,
    pub(crate) mesh: Mesh,
    pub(crate) machine: Machine,
    pub(crate) program: Arc<Mutex<Program>>,
}

impl<'internet> World<'internet> {
    fn new(plane: ControlPlane, internet: &'internet Internet, shelf: Arc<Shelf>) -> Outcome<Self> {
        Ok(Self { plane, internet, shelf, mesh: (plane.mesh)(&["servers"])?, machine: Machine::LOCAL, program: Arc::default() })
    }

    // --- [PEERS]

    pub(crate) fn supplier(&self) -> Outcome<&dyn Supplier<Peer>> { Ok(self.mesh.peers().ok_or("the control plane supplies no peers")?) }

    pub(crate) async fn router(&self) -> Outcome<ObjectReference> {
        let router = self.supplier()?.read(Lookup::Id(ROUTER)).await?.ok_or("the router is gone")?;
        Ok(self.supplier()?.record(&router, Some(Uuid::new_v4())).await?)
    }

    pub(crate) fn names(&self) -> Vec<String> {
        let label = |peer: &Value| peer["name"].as_str().and_then(|name| name.split('.').next()).unwrap_or_default().to_owned();
        self.shelf.change(|objects| objects.rows(self.plane.peers).map(|(_, peer)| label(peer)).collect())
    }

    pub(crate) fn keys(&self) -> usize { self.shelf.change(|objects| objects.rows(self.plane.keys).count()) }

    pub(crate) fn openings(&self) -> BTreeSet<Connection> { self.shelf.change(|objects| (self.plane.openings)(objects)) }

    // --- [MACHINE]

    fn host(&self) -> impl FnMut(&str) -> (u32, Vec<u8>) + Send + 'static + use<> {
        let (plane, shelf, program) = (self.plane, Arc::clone(&self.shelf), Arc::clone(&self.program));
        let address = json!({ "local": ADDRESS, "prefixlen": 32, "scope": "global" });
        let interfaces = json!([{ "ifindex": 7, "ifname": "wt0", "flags": ["UP"], "mtu": 1280, "operstate": "UNKNOWN", "addr_info": [address] }]).to_string();
        let profile = move |user: &Uuid| format!("/etc/sysctl.d/{}.conf\0\0file\x00644:0:root:0:root:0:0\0\0", Owner::name(plane.client, *user));
        move |command| {
            let mut program = program.lock();
            program.commands.push(command.to_owned());
            let (status, output) = match command {
                _ if command.contains("folders()") => (0, program.users.iter().map(profile).collect()),
                _ if command.contains("address show") => (0, interfaces.clone()),
                _ if command.contains("systemctl disable") => {
                    (program.login, program.has_ended) = (None, true);
                    (0, String::new())
                }
                _ if program.has_ended => (0, String::new()),
                _ => shelf.change(|objects| (plane.run)(&mut program, objects, command)),
            };
            (status, output.into_bytes())
        }
    }

    pub(crate) async fn restart(&self) -> Outcome {
        *self.program.lock() = Program::default();
        self.internet.reset().await
    }

    pub(crate) fn log_in(&self, network: &str, is_paused: bool) {
        self.shelf.change(|objects| objects.stock(&format!("{}/shop-desk", self.plane.peers), &json!({ "name": "desk", "hostname": "desk", "dns_label": "desk.netbird.cloud" })));
        self.program.lock().login = Some(Login { peer: format!("{network}-desk"), name: "desk".to_owned(), network: network.to_owned(), is_paused });
    }

    pub(crate) async fn join(&self, enrollment: &Enrollment<'_>) -> Result<Membership, MeshError> {
        let membership = match self.mesh.join(&self.machine, enrollment).await {
            Err(MeshError::Exposed { membership, .. }) => *membership,
            outcome => outcome?,
        };
        self.program.lock().users.insert(enrollment.request);
        Ok(membership)
    }

    pub(crate) async fn leave(&self, request: Uuid, membership: Option<&Membership>, machine: Option<&Machine>) -> Result<(), MeshError> {
        self.program.lock().users.remove(&request);
        match self.mesh.leave(request, membership, machine).await {
            Ok(_) | Err(MeshError::Firewall(_)) => Ok(()),
            Err(failure) => Err(failure),
        }
    }
}

// --- [VALUES] --------------------------------------------------------------------------

pub(crate) const ROUTER: &str = "n1";

pub(crate) const MEMBER: &str = "p1";

const ADDRESS: &str = "100.87.74.78";

pub(crate) const POLICY: &str = r#"{
	// Everybody reaches everything until somebody removes this rule
	"ACLs": [{"action": "accept", "src": ["*"], "dst": ["*:*"]}],
	"tagOwners": {"tag:shop": ["autogroup:admin"]},
	"grants": [
		{"src": ["group:ops"], "dst": ["tag:shop"], "ip": ["tcp:22"]}, // for the night shift
	],
}
"#;

pub(crate) const TAILSCALE: ControlPlane = ControlPlane {
    client: "tailscale",
    peers: "tailnet/shop/devices",
    keys: "tailnet/shop/keys",
    mesh: |_| Ok(tailscale::Client::connect(tailscale::Credential::AccessToken("token"))?.tailnet("shop", ["tag:shop".to_owned()].into()).into()),
    shelf: || {
        Shelf::tailscale(|objects| {
            objects.stock("tailnet/shop/acl", &json!({ "text": POLICY, "version": 1 }));
            for (id, name, address) in [(ROUTER, "router", "100.64.0.1"), ("n2", "data", "100.64.0.2")] {
                objects.stock(&format!("tailnet/shop/devices/{id}"), &json!({ "name": format!("{name}.example.ts.net"), "hostname": name, "addresses": [address] }));
            }
        })
    },
    openings: grants,
    run: run_tailscale,
    ..
};

pub(crate) const NETBIRD: ControlPlane = ControlPlane {
    client: "netbird",
    peers: "peers",
    keys: "setup-keys",
    mesh: |groups| Ok(netbird::Client::connect(Url::parse("https://shop.example.com/api")?, "token")?.in_groups(groups.iter().map(|&group| group.to_owned()).collect()).into()),
    shelf: || {
        Shelf::netbird(|objects| {
            for (id, name, address) in [(ROUTER, "router", "100.64.0.1"), ("n2", "data", "100.64.0.2")] {
                objects.stock(&format!("peers/{id}"), &json!({ "name": name, "dns_label": format!("{name}.netbird.cloud"), "ip": address }));
            }
            let everybody = json!([{ "id": "servers" }]);
            let default = rule(&json!({ "bidirectional": true, "protocol": "all", "sources": everybody, "destinations": everybody }));
            objects.stock("groups/servers", &json!({ "peers": [{ "id": ROUTER }, { "id": "n2" }] }));
            objects.stock("policies/default", &json!({ "rules": [default] }));
            objects.stock("routes/exit", &json!({ "peer": ROUTER }));
            objects.stock("routes/names", &json!({ "peer": ROUTER, "network": "192.0.2.0/32", "domains": ["example.com"] }));
            objects.stock("networks/office", &json!({}));
            objects.stock("networks/office/routers/servers", &json!({ "peer_groups": ["servers"], "metric": 1 }));
            objects.stock("networks/office/resources/printers", &json!({ "enabled": false, "groups": ["office"] }));
        })
    },
    openings: policies,
    run: run_netbird,
    ..
};

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [CONNECTIONS]

pub(crate) fn connection(from: &str, to: &str, protocol: Protocol) -> Connection {
    let member = |id: &str| Identity { id: id.to_owned(), immutable: id.to_owned() };
    Connection { from: Caller::Member(member(from)), to: member(to), protocol }
}

pub(crate) fn peer(id: &str) -> Value { json!({ "type": "peer", "id": id }) }

pub(crate) fn rule(stated: &Value) -> Value {
    let common = json!({ "name": "team", "enabled": true, "action": "accept", "bidirectional": false });
    [&common, stated].into_iter().filter_map(Value::as_object).flatten().map(|(field, value)| (field.clone(), value.clone())).collect()
}

fn texts(list: &Value) -> impl Iterator<Item = &str> { list.as_array().into_iter().flatten().filter_map(Value::as_str) }

fn grants(objects: &Objects) -> BTreeSet<Connection> {
    let text = objects.get("tailnet/shop/acl").and_then(|policy| policy["text"].as_str()).unwrap_or_default();
    let policy = CstRootNode::parse(text, &ParseOptions::default()).ok().and_then(|file| file.to_serde_value()).unwrap_or_default();
    let device = |selectors: &Value| {
        let addresses = policy.get("ipsets")?.get(texts(selectors).next()?)?;
        objects.rows("tailnet/shop/devices").find_map(|(_, device)| device["nodeId"].as_str().filter(|_| device["addresses"] == *addresses))
    };
    let opened = |grant: &Value| {
        let (from, to) = (device(&grant["src"])?, device(&grant["dst"])?);
        let protocols = texts(&grant["ip"]).map(|entry| entry.rsplit_once(':').unwrap_or(("*", entry))).filter_map(|(name, ports)| Protocol::read(name, [ports])).flatten();
        Some(protocols.map(|protocol| connection(from, to, protocol)).collect::<Vec<_>>())
    };
    policy.get("grants").and_then(Value::as_array).into_iter().flatten().filter_map(opened).flatten().collect()
}

fn policies(objects: &Objects) -> BTreeSet<Connection> {
    let opened = |rule: &Value| {
        let [Some(from), Some(to)] = ["sourceResource", "destinationResource"].map(|end| rule.get(end)?.get("id")?.as_str()) else { return None };
        let ranges = rule["port_ranges"].as_array().into_iter().flatten().map(|range| format!("{}-{}", range["start"], range["end"])).collect::<Vec<_>>();
        let protocols = Protocol::read(rule["protocol"].as_str()?, ranges.iter().map(String::as_str))?;
        Some(protocols.into_iter().map(|protocol| connection(from, to, protocol)).collect::<Vec<_>>())
    };
    let enabled = objects.rows("policies").filter(|(_, policy)| policy["enabled"] == true);
    enabled.flat_map(|(_, policy)| policy["rules"].as_array().into_iter().flatten()).filter_map(opened).flatten().collect()
}

// --- [CLIENTS]

fn run_tailscale(program: &mut Program, objects: &mut Objects, command: &str) -> (u32, String) {
    let option = |name: &str| command.split(&format!("--{name}=")).nth(1).and_then(|rest| rest.split([' ', '\'']).next()).unwrap_or_default().to_owned();
    let account = |login: &Login| json!({ "ID": "4323", "Name": login.name, "NodeID": login.peer, "NetworkProfile": { "DomainName": login.network } });
    let answer = match &mut program.login {
        login if command.contains("tailscale status") => json!({ "BackendState": login.as_ref().map_or("NeedsLogin", |login| if login.is_paused { "Stopped" } else { "Running" }) }),
        login if command.contains("GET /localapi/v0/profiles/current") => login.as_ref().map_or_else(|| json!({ "ID": "", "Name": "", "NodeID": "", "NetworkProfile": { "DomainName": "" } }), account),
        login if command.contains("GET /localapi/v0/profiles/") => login.iter().map(account).collect(),
        login if command.contains("DELETE /localapi/v0/profiles/4323") => {
            *login = None;
            return (0, String::new());
        }
        Some(login) if command.contains("tailscale set") && command.contains("--nickname=") => {
            login.name = option("nickname");
            return (0, String::new());
        }
        Some(login) if command.contains("tailscale login") && login.name == option("nickname") => return (1, "500 Internal Server Error: profile name already in use".to_owned()),
        login if command.contains("tailscale login") => {
            let unused = objects.rows("tailnet/shop/keys").find(|(_, key)| key["invalid"] == false).map(|(place, _)| place.clone());
            let Some(key) = unused else { return (1, "invalid key".to_owned()) };
            objects.edit(&key, &json!({ "invalid": true }));
            let hostname = option("hostname");
            objects.stock(&format!("tailnet/shop/devices/{MEMBER}"), &json!({ "hostname": hostname, "name": format!("{hostname}.example.ts.net") }));
            *login = Some(Login { peer: MEMBER.to_owned(), name: option("nickname"), network: "shop".to_owned(), is_paused: false });
            return (0, String::new());
        }
        _ => return (0, String::new()),
    };
    (0, answer.to_string())
}

pub(crate) fn run_netbird(program: &mut Program, objects: &mut Objects, command: &str) -> (u32, String) {
    let login = &mut program.login;
    if command.contains("netbird status") {
        let answer = match login {
            None => json!({ "daemonStatus": "SessionExpired", "management": { "url": "https://api.netbird.io:443" } }),
            Some(Login { name, network, is_paused, .. }) => json!({
                "daemonStatus": if *is_paused { "Idle" } else { "Connected" }, "management": { "url": format!("https://{network}.example.com:443") },
                "netbirdIp": format!("{ADDRESS}/16"), "fqdn": format!("{name}.netbird.cloud"),
            }),
        };
        login.take_if(|login| login.network == "shop" && objects.get(&format!("peers/{}", login.peer)).is_none());
        return (0, answer.to_string());
    }
    if !command.contains("netbird up") {
        return (0, String::new());
    }
    let unused = objects.rows("setup-keys").find(|(_, key)| key["valid"] == true).map(|(place, key)| (place.clone(), key["auto_groups"].clone()));
    let Some((key, groups)) = unused else { return (1, "invalid setup key".to_owned()) };
    objects.edit(&key, &json!({ "valid": false }));
    objects.stock(&format!("peers/{MEMBER}"), &json!({}));
    for group in texts(&groups).map(|group| format!("groups/{group}")) {
        let peers = objects.get(&group).and_then(|group| group["peers"].as_array()).cloned().unwrap_or_default();
        objects.edit(&group, &json!({ "peers": peers.into_iter().chain([json!({ "id": MEMBER })]).collect::<Vec<_>>() }));
    }
    *login = Some(Login { peer: MEMBER.to_owned(), name: "web".to_owned(), network: "shop".to_owned(), is_paused: false });
    (0, String::new())
}
