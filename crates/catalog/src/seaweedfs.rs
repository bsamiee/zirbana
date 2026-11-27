use core::num::NonZero;
use std::collections::BTreeMap;

use nonempty_collections::{NEVec, NonEmptyArrayExt as _};
use secrecy::SecretString;
use zirbana_types::{Generated, Http, HttpPath, HttpProbe, Name, Ready, Stop};

use crate::{Machine, Unit};

// --- [CONSTANTS] -----------------------------------------------------------------------

pub(crate) const PIN: &str = "ghcr.io/chrislusf/seaweedfs:4.55@sha256:7ca46aeae2f223b37e5d91593c17ab37738eec6df6ab69b48a0487f7643342b9";

pub(crate) const PORT: NonZero<u16> = NonZero::new(8333).unwrap();

pub const REGION: &str = "us-east-1";

// --- [OPERATIONS] ----------------------------------------------------------------------

pub(crate) fn machine(_: &Name, secrets: &BTreeMap<Generated, SecretString>) -> Option<Machine> {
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
        "-s3.allowedOrigins=",
        "-metricsPort=9327",
    ];
    let env = [("AWS_ACCESS_KEY_ID", Generated::AccessKeyId), ("AWS_SECRET_ACCESS_KEY", Generated::SecretAccessKey), ("WEED_S3_SSE_KEK", Generated::KeyEncryptionKey)];
    #[expect(clippy::expect_used, reason = "`/healthz` opens with `/` and holds no whitespace or control character, all `HttpPath` refuses")]
    let healthz = HttpPath::try_new("/healthz").expect("a path");
    Some(Machine {
        units: NEVec::new(Unit {
            command: command.map(str::to_owned).into_nonempty_vec(),
            env: env.into_iter().map(|(variable, secret)| Some((variable, secrets.get(&secret)?.clone()))).collect::<Option<_>>()?,
            port: PORT,
            volume: Some("/data"),
            ready: Ready::Http(HttpProbe { http: Http { port: Some(PORT), path: healthz }, .. }),
            stop: Stop { .. },
            ..
        }),
    })
}
