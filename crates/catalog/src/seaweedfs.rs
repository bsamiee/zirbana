use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{NEVec, NonEmptyArrayExt as _};
use secrecy::SecretString;
use zirbana_types::{Generated, Http, HttpPath, Name, Probe, Ready, Stop};

use crate::{Machine, Unit, Use};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const PIN: &str = "ghcr.io/chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9";

pub(crate) const PORT: NonZero<u16> = NonZero::new(8333).unwrap();

pub(crate) const SECRETS: &[Generated] = &[Generated::AccessKeyId, Generated::SecretAccessKey, Generated::KeyEncryptionKey];

pub(crate) const VOLUME: &str = "/data";

pub const REGION: &str = "us-east-1";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn machine(_: &Name, _: Use, secrets: &BTreeMap<Generated, SecretString>) -> Machine {
    const HEALTHZ: HttpPath = HttpPath::from_static("/healthz");
    let port = format!("-s3.port={PORT}");
    let command = [
        "server",
        "-s3",
        "-ip=127.0.0.1",
        "-ip.bind=0.0.0.0",
        port.as_str(),
        "-volume.preStopSeconds=1",
        "-master.telemetry=false",
        "-s3.autoCreateBucket=false",
        "-s3.iam.readOnly=false",
        "-metricsPort=9327",
    ];
    let env = [(Generated::AccessKeyId, "AWS_ACCESS_KEY_ID"), (Generated::SecretAccessKey, "AWS_SECRET_ACCESS_KEY"), (Generated::KeyEncryptionKey, "WEED_S3_SSE_KEK")];
    Machine {
        units: NEVec::new(Unit {
            command: command.map(str::to_owned).into_nonempty_vec(),
            env: env.into_iter().map(|(word, variable)| (word, (variable, secrets[&word].clone()))).collect(),
            variables: &[("WEED_MASTER_VOLUME_GROWTH_COPY_1", "1")],
            port: PORT,
            volume: Some(VOLUME),
            ready: Ready::Probe { probe: Probe::Http(Http { port: PORT, path: HEALTHZ }), .. },
            stop: Stop { .. },
            ..
        }),
    }
}
