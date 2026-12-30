use core::error::Error;
use core::net::{IpAddr, Ipv4Addr};
use std::collections::BTreeSet;

use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use zirbana_machine::Machine;
use zirbana_machine::facts::network::{Interface, Socket};

// --- [MODULES] -------------------------------------------------------------------------

#[cfg(feature = "opentelemetry")]
mod metrics;

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn an_interface_is_reached_at_the_addresses_others_can_keep_using() -> Result<(), Box<dyn Error>> {
    let address = |local: &str, scope: &str, mark: &str| json!({"local": local, "prefixlen": 24, "scope": scope, mark: true});
    let kept = [("192.0.2.73", "global"), ("2001:db8::19", "global"), ("fec0::7", "site")];
    let local = [("127.0.0.1", "host"), ("fe80::23", "link"), ("169.254.9.1", "global"), ("ff05::1", "global")];
    let settled = kept.into_iter().chain(local).map(|(ip, scope)| address(ip, scope, "dynamic"));
    let passing = ["tentative", "dadfailed", "temporary", "deprecated"].map(|mark| address("2001:db8::17", "global", mark));
    let addresses = settled.chain(passing).collect::<Vec<Value>>();
    let every = kept.into_iter().map(|(ip, _)| ip.parse()).collect::<Result<Vec<IpAddr>, _>>()?;
    for (state, want) in [("UP", every.clone()), ("UNKNOWN", every), ("DOWN", Vec::new())] {
        let interface = serde_path_to_error::deserialize::<_, Interface>(json!({"ifindex": 4, "ifname": "eth7", "operstate": state, "addr_info": addresses}))?;
        assert_eq!(interface.routable_addresses().collect::<Vec<_>>(), want, "{state}");
    }
    Ok(())
}

#[tokio::test]
async fn sockets_name_the_program_that_listens_and_the_one_that_is_connected() -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let server = listener.local_addr()?;
    let connected = TcpStream::connect(server).await?;
    let (_accepted, client) = listener.accept().await?;
    let sockets = Socket::observe(&Machine::LOCAL).await?;
    let own = sockets.into_iter().filter(|socket| socket.program.as_ref().is_some_and(|program| program.pid == std::process::id()));
    let want = [(server, None), (client, Some(server)), (server, Some(client))];
    assert_eq!(own.map(|socket| (socket.address, socket.peer)).collect::<BTreeSet<_>>(), want.into(), "{connected:?}");
    Ok(())
}
