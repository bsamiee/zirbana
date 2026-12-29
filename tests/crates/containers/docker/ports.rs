use core::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use core::num::NonZero;
use std::collections::BTreeSet;
use std::{io, net::TcpListener};

use zirbana_docker::containers::ports::{lasting, reserve};

// --- [TESTS] ---------------------------------------------------------------------------

#[test]
fn a_reservation_keeps_others_off_both_loopback_addresses() -> io::Result<()> {
    let reservation = reserve(lasting(&BTreeSet::new()))?.ok_or(io::ErrorKind::AddrInUse)?;
    let addresses = [Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), reservation.ipv6.as_ref().map(|_| Ipv6Addr::LOCALHOST.into())];
    let refusals = addresses.into_iter().flatten().map(|address| TcpListener::bind((address, reservation.port.get())).err().map(|refused| refused.kind()));
    assert_eq!(refusals.collect::<BTreeSet<_>>(), BTreeSet::from([Some(io::ErrorKind::AddrInUse)]), "{reservation:?}");
    assert!(reserve([reservation.port])?.is_none(), "{} is reserved", reservation.port);
    Ok(())
}

#[test]
fn ports_run_out_when_all_are_unavailable() {
    let every_port = (1..=u16::MAX).filter_map(NonZero::new).collect::<BTreeSet<_>>();
    assert_eq!(lasting(&every_port).next(), None);
}
