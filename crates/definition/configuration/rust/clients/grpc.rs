use std::io;

use tonic::transport::{Certificate, ClientTlsConfig, Endpoint};

use super::{Process, authority};

// --- [OPERATIONS] ----------------------------------------------------------------------

pub fn endpoint(process: &Process) -> io::Result<Endpoint> {
    let endpoint = Endpoint::from_shared(process.url.clone()).map_err(io::Error::other)?;
    let trust = match authority::read(process, |pem| Ok::<_, !>(Certificate::from_pem(pem)))? {
        Some(authority) => ClientTlsConfig::new().ca_certificate(authority),
        None if process.tls => ClientTlsConfig::new().with_enabled_roots(),
        None => return Ok(endpoint),
    };
    endpoint.tls_config(trust).map_err(io::Error::other)
}
