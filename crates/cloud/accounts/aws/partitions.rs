use std::sync::LazyLock;

use aws_sdk_route53::config::endpoint::EndpointFuture;
use aws_smithy_types::endpoint::Endpoint;
use futures::FutureExt;

use crate::errors::ProviderError;
use crate::provider::Provider;

// --- [OPERATIONS] ----------------------------------------------------------------------

#[must_use]
pub fn home_region(region: &str) -> String {
    static RESOLVER: LazyLock<aws_sdk_route53::config::endpoint::DefaultResolver> = LazyLock::new(aws_sdk_route53::config::endpoint::DefaultResolver::new);
    let supplied = match region {
        "" => "us-east-1",
        name => name,
    };
    let params = aws_sdk_route53::config::endpoint::Params::builder().region(supplied).build().ok();
    let endpoint = params.and_then(|params| resolved(aws_sdk_route53::config::endpoint::ResolveEndpoint::resolve_endpoint(&*RESOLVER, &params)));
    let home = endpoint.as_ref().and_then(|endpoint| endpoint.auth_schemes().iter().find_map(|scheme| scheme.get("signingRegion")?.as_string()));
    home.unwrap_or(supplied).to_owned()
}

pub fn regional_domain(region: &str) -> Result<String, ProviderError> {
    static RESOLVER: LazyLock<aws_sdk_sts::config::endpoint::DefaultResolver> = LazyLock::new(aws_sdk_sts::config::endpoint::DefaultResolver::new);
    let params = aws_sdk_sts::config::endpoint::Params::builder().region(region).build().ok();
    let endpoint = params.and_then(|params| resolved(aws_sdk_sts::config::endpoint::ResolveEndpoint::resolve_endpoint(&*RESOLVER, &params)));
    let domain = endpoint.as_ref().and_then(|endpoint| endpoint.url().strip_prefix("https://sts."));
    domain.map(str::to_owned).ok_or_else(|| Provider::Aws.refuse(region, "it names no AWS region"))
}

fn resolved(endpoint: EndpointFuture<'_>) -> Option<Endpoint> { endpoint.now_or_never()?.ok() }
