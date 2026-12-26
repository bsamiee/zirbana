use core::{assert_matches, error::Error, future::ready, num::NonZero, pin::pin};
use std::sync::Arc;

use jiff::Timestamp;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use rstest::rstest;
use russh::keys::ssh_key::certificate::{Builder, CertType};
use russh::keys::{Certificate, HashAlg, PrivateKey};
use russh::server::{self, Config, Handler, VerifiedPublicKey};
use tokio::{net::TcpListener, task::JoinSet};
use zirbana_ssh::{Client, ClientConfig, SshError, host_keys::HostKeyPolicy};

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
    policy: HostKeyPolicy,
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
    let mut connection = pin!(test(client_config(HOST, port, policy)));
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
async fn host_certificates_require_a_trusted_issuer_and_valid_host_identity(
    #[case] certificate: HostCertificate,
    #[case] revoked: &[u8],
    #[case] accepted: bool,
    #[values(false, true)] accepts_new: bool,
) -> Result<(), Box<dyn Error>> {
    let public = |seed| key(seed).public_key().clone();
    let policy = HostKeyPolicy { authorities: vec![public(0), public(AUTHORITY)], revoked: revoked.iter().copied().map(public).collect(), accepts_new, ..HostKeyPolicy::default() };
    with_identities([(key(HOST_KEY), Some(certificate.sign()?))], policy, async |options| {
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
#[case::unknown(HostKeyPolicy::default())]
#[case::unrelated_revocation(HostKeyPolicy { revoked: vec![key(0).public_key().clone()], ..HostKeyPolicy::default() })]
#[tokio::test]
async fn reconnect_rejects_a_change_to_the_first_accepted_key(#[case] policy: HostKeyPolicy) -> Result<(), Box<dyn Error>> {
    let identities = [HOST_KEY, HOST_KEY, AUTHORITY].map(|seed| (key(seed), None));
    with_identities(identities, HostKeyPolicy { accepts_new: true, ..policy }, async |options| {
        let first = Client::open(options).await?;
        let second = first.reconnect().await?;
        assert_matches!(second.reconnect().await, Err(SshError::HostKey { presented, .. }) if *presented == key(AUTHORITY).fingerprint(HashAlg::Sha256));
        Ok(())
    })
    .await
}
