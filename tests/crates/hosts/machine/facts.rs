use core::{error::Error, net::IpAddr};

use serde_json::{Value, json};
use zirbana_machine::facts::network::Interface;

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
