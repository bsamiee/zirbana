use core::{assert_matches, error::Error, future::ready, num::NonZero, pin::pin};
use std::sync::Arc;

use jiff::Timestamp;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use rstest::rstest;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::{Certificate, HashAlg, PrivateKey, PublicKey};
use russh::server::{self, Config, Handler, VerifiedPublicKey};
use tempfile::NamedTempFile;
use tokio::{net::TcpListener, task::JoinSet};
use zirbana_ssh::host_keys::{HostKeys, Trust};
use zirbana_ssh::{Client, ClientConfig, SshError};

use super::{client_config, key};

// --- [FIXTURES] ------------------------------------------------------------------------

const HOST: &str = "127.0.0.1";
const HOST_KEY: u8 = 1;
const AUTHORITY: u8 = 2;

struct HostCertificate {
    issuer: u8 = AUTHORITY,
    principal: &'static str = HOST,
    valid_seconds: u64 = 3_600,
    critical_option: Option<&'static str> = None,
}

impl HostCertificate {
    fn sign(&self) -> Result<Certificate, Box<dyn Error>> {
        let valid_after = u64::try_from(Timestamp::now().as_second())? - 60;
        let mut builder = Builder::new_with_random_nonce(&mut UnwrapErr(SysRng), key(HOST_KEY).public_key().key_data().clone(), valid_after, valid_after + self.valid_seconds)?;
        builder.cert_type(CertType::Host)?.valid_principal(self.principal)?;
        self.critical_option.map(|name| builder.critical_option(name, "").map(drop)).transpose()?;
        Ok(builder.sign(&key(self.issuer))?)
    }
}

struct PublicKeyServer;

impl Handler for PublicKeyServer {
    type Error = russh::Error;

    fn auth_publickey(&mut self, _: &str, _: VerifiedPublicKey<'_>) -> impl Future<Output = Result<server::Auth, Self::Error>> + Send { ready(Ok(server::Auth::Accept)) }
}

async fn with_identities<const COUNT: usize>(
    identities: [(PrivateKey, Option<Certificate>); COUNT],
    trust: Trust,
    test: impl AsyncFnOnce(ClientConfig) -> Result<(), Box<dyn Error>>,
) -> Result<(), Box<dyn Error>> {
    let listener = TcpListener::bind((HOST, 0)).await?;
    let port = NonZero::try_from(listener.local_addr()?.port())?;
    let mut sessions = JoinSet::new();
    let accept = async {
        for (host_key, certificate) in identities {
            let mut config = Config::default();
            config.keys = vec![host_key];
            config.certificates = certificate.into_iter().collect();
            let (socket, _) = listener.accept().await?;
            let (_, session) = server::start_stream(Arc::new(config), socket, PublicKeyServer).await?;
            sessions.spawn(session);
        }
        Ok::<_, Box<dyn Error>>(())
    };
    let mut connection = pin!(test(client_config(HOST, port, trust)));
    tokio::select! {
        result = &mut connection => result,
        accepted = Box::pin(accept) => {
            accepted?;
            connection.await
        }
    }
}

// --- [TESTS] ---------------------------------------------------------------------------

#[rstest]
#[case::trusted_authority(HostCertificate { .. }, &[], true)]
#[case::untrusted_issuer(HostCertificate { issuer: HOST_KEY, .. }, &[], false)]
#[case::expired(HostCertificate { valid_seconds: 30, .. }, &[], false)]
#[case::different_principal(HostCertificate { principal: "127.0.0.2", .. }, &[], false)]
#[case::unsupported_critical_option(HostCertificate { critical_option: Some("force-command"), .. }, &[], false)]
#[case::revoked_host_key(HostCertificate { .. }, &[HOST_KEY], false)]
#[case::revoked_authority(HostCertificate { .. }, &[AUTHORITY], false)]
#[case::unrelated_revocation(HostCertificate { .. }, &[0], true)]
#[tokio::test]
async fn host_certificates_require_a_trusted_issuer_and_valid_host_identity(#[case] certificate: HostCertificate, #[case] revoked: &[u8], #[case] accepted: bool) -> Result<(), Box<dyn Error>> {
    let public = |seed| key(seed).public_key().clone();
    let trust = Trust::Keys(HostKeys { authorities: vec![public(0), public(AUTHORITY)], revoked: revoked.iter().copied().map(public).collect(), .. });
    with_identities([(key(HOST_KEY), Some(certificate.sign()?))], trust, async |options| {
        match Client::open(options).await {
            Ok(client) => assert_eq!((accepted, client.host_key().key_data()), (true, public(HOST_KEY).key_data())),
            Err(refused) => {
                assert_matches!(refused, SshError::HostKey { .. });
                assert!(!accepted, "{refused:?}");
            }
        }
        Ok(())
    })
    .await
}

#[rstest]
#[case::recorded_key(Trust::Recorded, "", HOST_KEY, true)]
#[case::other_key_than_recorded(Trust::Recorded, "* <next>", AUTHORITY, false)]
#[case::successor_of_a_revoked_record(Trust::Recorded, "@revoked * <key>\n* <next>", AUTHORITY, true)]
#[case::no_successor_of_a_revoked_record(Trust::Recorded, "@revoked * <key>", AUTHORITY, false)]
#[case::revoked_declaration(|key| Trust::Keys(HostKeys { keys: vec![key], .. }), "@revoked * <key>\n* <next>", AUTHORITY, false)]
#[case::known_key(|_| Trust::Known, "* <next>", AUTHORITY, true)]
#[case::unknown_key(|_| Trust::Known, "", AUTHORITY, false)]
#[case::known_key_of_an_unknown_host(|_| Trust::Unknown, "* <next>", AUTHORITY, true)]
#[case::other_key_than_known(|_| Trust::Unknown, "* <key>", AUTHORITY, false)]
#[case::other_authority_than_known(|_| Trust::Unknown, "@cert-authority * <key>", AUTHORITY, false)]
#[case::first_key(|_| Trust::Unknown, "", AUTHORITY, true)]
#[case::created_at_a_known_address(|_| Trust::Created, "* <key>", AUTHORITY, true)]
#[case::created_with_a_revoked_key(|_| Trust::Created, "@revoked * <next>", AUTHORITY, false)]
#[tokio::test]
async fn known_hosts_decide_only_where_a_record_or_declaration_leaves_it_open(
    #[case] trust: fn(PublicKey) -> Trust,
    #[case] lines: &str,
    #[case] presented: u8,
    #[case] accepted: bool,
) -> Result<(), Box<dyn Error>> {
    let [trusted, next] = [HOST_KEY, AUTHORITY].map(|seed| key(seed).public_key().clone());
    let file = NamedTempFile::new()?;
    fs_err::write(file.path(), lines.replace("<key>", &trusted.to_string()).replace("<next>", &next.to_string()))?;
    with_identities([(key(presented), None)], trust(trusted), async |options| {
        match Client::open(ClientConfig { known_hosts: vec![file.path().to_owned()], ..options }).await {
            Ok(_) => assert!(accepted, "the host key was accepted"),
            Err(refused) => {
                assert_matches!(refused, SshError::HostKey { .. });
                assert!(!accepted, "{refused:?}");
            }
        }
        Ok(())
    })
    .await
}

#[tokio::test]
async fn reconnect_rejects_a_change_to_the_first_accepted_key() -> Result<(), Box<dyn Error>> {
    let identities = [HOST_KEY, HOST_KEY, AUTHORITY].map(|seed| (key(seed), None));
    with_identities(identities, Trust::Unknown, async |options| {
        let first = Client::open(options).await?;
        let second = first.reconnect().await?;
        assert_matches!(second.reconnect().await, Err(SshError::HostKey { presented, .. }) if *presented == key(AUTHORITY).fingerprint(HashAlg::Sha256));
        Ok(())
    })
    .await
}
