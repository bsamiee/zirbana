use core::net::Ipv4Addr;
use core::time::Duration;
use std::io;

use hickory_resolver::TokioResolver;
use hickory_resolver::config::{NameServerConfig, ResolveHosts, ResolverConfig};
use hickory_resolver::net::{NetError, runtime::TokioRuntimeProvider};
use itertools::Itertools;
use tempfile::TempDir;
use zirbana_docker_tests::Network;

use crate::{container::Container, name_server::NameServer};

// --- [VALUES] --------------------------------------------------------------------------

const RESOLVER_CONFIGURATION: &str = r#"
server:
    username: ""
    chroot: ""
    pidfile: ""
    directory: "/etc/dns"
    use-syslog: no
    interface: 0.0.0.0
    access-control: 0.0.0.0/0 allow
    do-not-query-localhost: no
    module-config: "iterator"
    local-zone: "test." nodefault
    cache-max-ttl: 0
    cache-max-negative-ttl: 0
    infra-host-ttl: 0
forward-zone:
    name: "."
    forward-addr: 127.0.0.11
stub-zone:
    name: "test."
"#;

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug)]
pub struct Hierarchy<const SERVERS: usize> {
    pub parent: [NameServer; 2],
    pub servers: [NameServer; SERVERS],
    resolver: Container,
    hosts: String,
}

impl<const SERVERS: usize> Hierarchy<SERVERS> {
    pub fn start(network: &Network, hosts: [&str; SERVERS]) -> io::Result<Self> {
        let boot = |host| NameServer::boot(network, host);
        let (parent, servers, directory) = (["a.nic.test", "b.nic.test"].try_map(boot)?, hosts.try_map(boot)?, TempDir::new_in("/tmp")?);
        let stubs = parent.iter().format_with("", |server, line| line(&format_args!("    stub-addr: {}\n", server.address)));
        fs_err::write(directory.path().join("unbound.conf"), format!("{RESOLVER_CONFIGURATION}{stubs}"))?;
        let mut resolver = Container::start(network, "unbound", directory, &["-d", "-c", "unbound.conf"])?;
        parent.iter().chain(&servers).try_for_each(NameServer::wait_running)?;
        resolver.wait("start of service")?;

        let authority = parent.iter().format_with("", |server, line| line(&format_args!("@ NS {}.\n", server.host)));
        let addresses = parent.iter().chain(&servers).format_with("", |server, line| line(&format_args!("{}. A {}\n", server.host, server.address)));
        let hosts = format!("{authority}{addresses}");
        let hierarchy = Self { parent, servers, resolver, hosts };
        hierarchy.delegate("")?;
        Ok(hierarchy)
    }

    pub fn delegate(&self, records: &str) -> io::Result<()> {
        let zone = format!("{}{records}", self.hosts);
        self.parent.iter().try_for_each(|server| server.serve("test", &zone))
    }

    #[must_use]
    pub const fn resolver_address(&self) -> Ipv4Addr { self.resolver.address }

    pub fn resolver(&self) -> Result<TokioResolver, NetError> {
        let server = NameServerConfig::udp_and_tcp(self.resolver.address.into());
        let mut builder = TokioResolver::builder_with_config(ResolverConfig::from_name_servers(vec![server]), TokioRuntimeProvider::default());
        let options = builder.options_mut();
        (options.cache_size, options.timeout, options.use_hosts_file) = (0, Duration::from_secs(2), ResolveHosts::Never);
        builder.build()
    }
}
