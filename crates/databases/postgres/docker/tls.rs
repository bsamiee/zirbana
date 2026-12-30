use core::{fmt::Display, iter, net::Ipv4Addr};
use std::collections::BTreeSet;

use ipnet::{IpNet, Ipv4Net};
use itertools::{Either, Itertools};
use secrecy::{ExposeSecret, SecretString};
use zirbana_docker::containers::Signal;
use zirbana_docker::containers::files::{FileUpdate, Upload, UploadChange};

use super::{Container, containers::upload};
use crate::{configuration, errors::PostgresError};

// --- [VALUES] --------------------------------------------------------------------------

pub(super) const SETTINGS: &str = "/etc/postgresql.tls.conf";

pub(super) const RULES: &str = "/etc/pg_hba.conf";

pub(super) const POOLER_SETTINGS: &str = "/etc/pgbouncer/tls.ini";

const CERTIFICATE: &str = "/etc/postgresql.certificate.pem";

const POOLER_CERTIFICATE: &str = "/etc/pgbouncer/certificate.pem";

const POOLER_RULES: &str = "/etc/pgbouncer/hba.conf";

const EVERYONE: &str = "host all,replication all all scram-sha-256\n";

// --- [TYPES] ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct ServerTls {
    pub chain: String,
    pub key: SecretString,
    pub plaintext: BTreeSet<IpNet> = BTreeSet::new(),
}

impl ServerTls {
    fn certificate(&self) -> String { format!("{}\n{}", self.key.expose_secret(), self.chain) }

    fn rules(&self, own: impl IntoIterator<Item: Display>) -> String {
        let plaintext = own.into_iter().map(Either::Left).chain(self.plaintext.iter().map(IpNet::trunc).map(Either::Right));
        let plaintext = plaintext.format_with("", |network, write| write(&format_args!("hostnossl all,replication all {network} scram-sha-256\n")));
        format!("hostssl all,replication all all scram-sha-256\n{plaintext}")
    }
}

// --- [OPERATIONS] ----------------------------------------------------------------------

// --- [FILES]

pub(super) fn server(tls: Option<&ServerTls>, data_directory: &str) -> [Upload; 3] {
    let inherited = format!("include {data_directory}/pg_hba.conf\n");
    let (settings, certificate, rules) = match tls {
        None => (String::new(), String::new(), format!("{inherited}{EVERYONE}")),
        Some(tls) => (
            configuration::lines([("ssl", "on"), ("ssl_cert_file", CERTIFICATE), ("ssl_key_file", CERTIFICATE)]),
            tls.certificate(),
            format!("host all,replication all samehost trust\n{}hostnossl all,replication all all reject\n{inherited}", tls.rules(["samenet"])),
        ),
    };
    [upload(SETTINGS, settings), upload(CERTIFICATE, certificate), upload(RULES, rules)].map(|file| Upload { on_change: UploadChange::Reload, ..file })
}

pub(super) fn pooler(tls: Option<&ServerTls>, own: impl IntoIterator<Item: Display>) -> [Upload; 3] {
    let (settings, certificate, rules) = match tls {
        None => ("auth_type = scram-sha-256\n".to_owned(), String::new(), EVERYONE.to_owned()),
        Some(tls) => {
            let files = ["ca", "cert", "key"].into_iter().format_with("", |file, write| write(&format_args!("client_tls_{file}_file = {POOLER_CERTIFICATE}\n")));
            (format!("auth_type = hba\nauth_hba_file = {POOLER_RULES}\nclient_tls_sslmode = allow\n{files}"), tls.certificate(), tls.rules(own))
        }
    };
    [(POOLER_SETTINGS, settings, UploadChange::Reload), (POOLER_CERTIFICATE, certificate, UploadChange::Reload), (POOLER_RULES, rules, UploadChange::Keep)]
        .map(|(path, contents, on_change)| Upload { on_change, ..upload(path, contents) })
}

pub(super) fn own_networks(pooler: &zirbana_docker::containers::Container) -> impl Iterator<Item = IpNet> { iter::once(Ipv4Net::from(Ipv4Addr::LOCALHOST).into()).chain(pooler.subnets()) }

// --- [ADMISSION]

impl Container<'_> {
    pub(super) async fn admit(&self, tls: &ServerTls) -> Result<(), PostgresError> {
        let (namespace, unit) = (&self.project.namespace, self.pooler_name());
        let Some(pooler) = self.docker.container(&unit).await?.filter(zirbana_docker::containers::Container::is_running) else { return Ok(()) };
        let [.., rules] = self::pooler(Some(tls), own_networks(&pooler));
        self.docker.update_files(namespace, &unit, &FileUpdate { uploads: vec![rules], .. }).await?;
        Ok(self.docker.signal(namespace, &unit, Signal::Hup).await?)
    }
}
