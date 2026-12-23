use core::assert_matches;
use core::num::NonZero;
use core::time::Duration;
use std::collections::HashSet;
use std::io;

use oci_client::errors::{OciDistributionError, OciErrorCode};
use oci_spec::distribution::Reference;
use oci_spec::image::{Arch, Os};
use rstest::rstest;
use serde_json::error::Category;
use tokio::time::timeout;
use zirbana_registry::credentials::CredentialError;
use zirbana_registry::platforms::display;
use zirbana_registry::{Client, Host, PinnedImage, RegistryError};

// --- [FIXTURES] ------------------------------------------------------------------------

const GHCR_PUBLIC: &str = "ghcr.io/containerd/busybox:1.36";
const GHCR_DIGEST: &str = "sha256:7b3ccabffc97de872a30dfd234fd972a66d247c8cfc69b0550f276481852627c";
const GHCR_PRIVATE: &str = "ghcr.io/bsamiee/zirbana-trial-private:1";
const HUB_PRIVATE: &str = "docker.io/bsamiee/zirbana-trial-private:1";
const HUB_ABSENT: &str = "docker.io/bsamiee/zirbana-trial-absent:1";
const DEADLINE: Duration = Duration::from_secs(30);

#[rustfmt::skip]
const NODE_EXPORTER: &[(&str, &str, &str)] = &[
    ("linux/amd64", "sha256:065914c03336590ebed517e7df38520f0efb44465fde4123c3f6b7328f5a9396", "sha256:71dc9668b154bd072420bf69f59140ceeac04b88cf300bfa24053eb02a04f169"),
    ("linux/arm64/v8", "sha256:1eabab826c9d9f0c534e4e8fa745445f743fef9aee276d561d12811edea74004", "sha256:95133add9e51d0bfd49f0135f5000b5a681bcc0f4a2d90d6d379794a6e03e7bd"),
    ("linux/ppc64le", "sha256:72b5fdf7e57499b17f9cfb23abefbf4f70f3a1933e3a8ad364f014a7e163784a", "sha256:e5af134915fe05f400268328e7a74cfcd0b1047039b89d5f6dc5ac748736729c"),
    ("linux/s390x", "sha256:cc135e1baea95cf258a52b239cb4c2ae77e10fafba4bd1ce606570e4c97ba78a", "sha256:6d09d0282eccac03dd185013d7afa22460eddcce5730159ae72bd1eb84777e31"),
    ("linux/arm/v7", "sha256:e0f9ebfe8ba2077e0c70dc7eded651261dcce8434ae1abf870841cda44487604", "sha256:0814d45c5e169a3e09f4ce3c314207e84afee4fc7b96e247ade48925903fd06e"),
];

#[rustfmt::skip]
const BUSYBOX: &[(&str, &str, &str)] = &[
    ("linux/s390x", "sha256:069e43a261e5dd787655dbeba5eed96e40f4c9f80f024ecd5d2bd17aab357204", "sha256:0af8c5262529b2acebe9e308296ea619f25b2b3b47c632f7ff154e931d18064c"),
    ("linux/386", "sha256:1c8bbeaff20b74c3918ae3da99db0f0d8563adb33fcb346592e2882d82c28ab5", "sha256:9af22d424aada215bab8c43d48ba6c8e4ddae9018628ab2098f16520bfdcd6d8"),
    ("linux/arm/v6", "sha256:4ff685e2bcafdab0d2a9b15cbfd9d28f5dfe69af97e3bb1987ed483b0abf5a99", "sha256:a22ab831b2b2565a624635af04e5f76b4554d9c84727bf7e6bc83306b3b339a9"),
    ("linux/arm64/v8", "sha256:5e42fbc46b177f10319e8937dd39702e7891ce6d8a42d60c1b4f433f94200bd2", "sha256:abaa813f94fdeebd3b8e6aeea861ab474a5c4724d16f1158755ff1e3a4fde8b0"),
    ("linux/arm/v7", "sha256:77ed5ebc3d9d48581e8afcb75b4974978321bd74f018613483570fcd61a15de8", "sha256:1d57ab16f681953c15d7485bf3ee79a49c2838e5f9394c43e20e9accbb1a2b20"),
    ("linux/riscv64", "sha256:8f23e10f4610afdde9b856b9367742f1f5ded5c35e2aaa0630d3c5d9ebc2e4cf", "sha256:c3505dfdb7a6ef524d17d0ee391749f94de950c43642e3286e06172577e184a3"),
    ("linux/amd64", "sha256:907ca53d7e2947e849b839b1cd258c98fd3916c60f2e6e70c30edbf741ab6754", "sha256:66ba00ad3de8677a3fa4bc4ea0fc46ebca0f14db46ca365e7f60833068dd0148"),
    ("linux/ppc64le", "sha256:db6ea0cbfcdfe2e7fff3f36b40c2c6ac27933977d71317b30c1905675ec29349", "sha256:93f830f96e6d4290268f3d7adb078a66ddc24c23dddbd4899fd72a8041a5a1c8"),
    ("linux/arm/v5", "sha256:dde8e930c7b6a490f728e66292bc9bce42efc9bbb5278bae40e4f30f6e00fe8c", "sha256:99ee43e96ff50e90c5753954d7ce2dfdbd7eb9711c1cd96de56d429cb628e343"),
    ("linux/mips64le", "sha256:e954aa43bc3d58a30a967d36b0b0ebf408eea4b1283106d2ca553b0243858d6b", "sha256:2bc9dea49d1a226db134bce761bfa89dd456109555c3ee4c490db84ad48d53b0"),
];

// --- [MANIFESTS] -----------------------------------------------------------------------

#[rstest]
#[case::quay("quay.io/prometheus/node-exporter:v1.8.2", "sha256:4032c6d5bfd752342c3e631c2f1de93ba6b86c41db6b167b9a35372c139e7706", &["amd64", "arm", "arm64", "ppc64le", "s390x"], NODE_EXPORTER)]
#[case::ghcr(GHCR_PUBLIC, GHCR_DIGEST, &["386", "amd64", "arm", "arm64", "mips64le", "ppc64le", "riscv64", "s390x"], BUSYBOX)]
#[tokio::test]
async fn a_tag_and_its_digest_read_the_published_platforms(
    #[case] written: &str,
    #[case] digest: &str,
    #[case] architectures: &[&str],
    #[case] published: &[(&str, &str, &str)],
) -> Result<(), Box<dyn core::error::Error>> {
    let registry = Client::new(None)?;
    let reference = written.parse::<Reference>()?;
    let pinned = reference.clone_with_digest(digest.to_owned());
    let requests = [&reference, &pinned];
    let mut observations = timeout(DEADLINE, registry.inspect_all(requests, NonZero::try_from(requests.len())?)).await?;
    assert_eq!(observations.keys().copied().collect::<HashSet<_>>(), HashSet::from(requests), "tag and digest observations for {written}");
    for request in requests {
        let found = observations.remove(request).ok_or_else(|| io::Error::other(format!("missing observation of {request}")))??;
        assert_eq!((found.image.digest.as_ref(), &found.image.credential), (digest, &None), "{request}");
        assert_eq!(found.linux_architectures().iter().map(Arch::to_string).collect::<Vec<_>>(), architectures, "{request}");
        let mut variants = found
            .variants
            .iter()
            .filter(|variant| variant.platform.os() == &Os::Linux)
            .map(|variant| (display(&variant.platform).to_string(), variant.manifest.to_string(), variant.config.to_string()))
            .collect::<Vec<_>>();
        variants.sort_unstable_by(|one, other| one.1.cmp(&other.1));
        assert_eq!(variants.iter().map(|(platform, manifest, config)| (platform.as_str(), manifest.as_str(), config.as_str())).collect::<Vec<_>>(), published, "{request}");
    }
    assert_eq!(timeout(DEADLINE, registry.digest(&reference)).await??.as_ref(), digest, "root digest of {written}");
    Ok(())
}

#[rstest]
#[case::unconfigured(None)]
#[case::malformed(Some(r#"{"auths":{"ghcr.io":"not a Docker auth entry"}}"#))]
#[tokio::test]
async fn a_batch_keeps_its_public_read_when_private_reads_cannot_be_signed(#[case] written: Option<&str>) -> Result<(), Box<dyn core::error::Error>> {
    let [public, github, hub, absent] = [GHCR_PUBLIC, GHCR_PRIVATE, HUB_PRIVATE, HUB_ABSENT].map(str::parse::<Reference>);
    let (public, github, hub, absent) = (public?, github?, hub?, absent?);
    let references = [&github, &public, &hub, &absent];
    let registry = Client::new(written)?;
    let mut found = timeout(DEADLINE, registry.inspect_all(references, NonZero::try_from(references.len())?)).await?;
    assert_eq!(found.keys().copied().collect::<HashSet<_>>(), HashSet::from(references), "the manifest batch retained every request");

    let image = found.remove(&public).ok_or_else(|| io::Error::other(format!("missing observation of {public}")))??.image;
    assert_eq!(image, PinnedImage::parse(&format!("{GHCR_PUBLIC}@{GHCR_DIGEST}"))?, "{public}");

    for reference in [&github, &hub, &absent] {
        let result = found.remove(reference).ok_or_else(|| io::Error::other(format!("missing observation of {reference}")))?;
        let expected = Host::from(reference);
        match written {
            None => assert_matches!(result, Err(RegistryError::Unauthorized { reference: named, host }) if named == reference.whole() && host == expected, "{reference}"),
            Some(_) => assert_matches!(result, Err(RegistryError::Credential { reference: named, host, source })
                if named == reference.whole() && host == expected
                    && matches!(source.as_ref(), CredentialError::Document { path, category: Category::Data } if path.to_string() == "auths.ghcr.io"),
                "{reference}"),
        }
    }
    Ok(())
}

#[tokio::test]
async fn an_absent_tag_and_an_unreachable_registry_keep_distinct_causes() -> Result<(), Box<dyn core::error::Error>> {
    let manifest = "alpine:zirbana-trial-absent".parse::<Reference>()?;
    let unreachable = "zirbana-trial.invalid/busybox:1.37.0".parse::<Reference>()?;
    let registry = Client::new(None)?;
    let requests = [&manifest, &unreachable];
    let found = timeout(DEADLINE, registry.inspect_all(requests, NonZero::try_from(requests.len())?)).await?;
    assert_eq!(found.keys().copied().collect::<HashSet<_>>(), HashSet::from(requests), "missing tag and unreachable registry observations");
    assert_matches!(found.get(&manifest), Some(Err(RegistryError::Request { reference, source }))
        if reference == "docker.io/library/alpine:zirbana-trial-absent"
            && matches!(source.as_ref(), OciDistributionError::RegistryError { code: 404, envelope, .. }
                if envelope.errors.iter().any(|error| matches!(error.code, OciErrorCode::ManifestUnknown))), "{manifest}");
    assert_matches!(found.get(&unreachable), Some(Err(RegistryError::Request { reference, source }))
        if reference.as_str() == unreachable.whole()
            && matches!(source.as_ref(), OciDistributionError::RequestError(error)
                if error.is_connect() && error.url().and_then(|url| url.host_str()) == Some(unreachable.registry())), "{unreachable}");
    Ok(())
}
