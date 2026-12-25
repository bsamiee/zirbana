use zirbana_accounts::Provider;

mod cache_rules;
mod certificates;
mod tunnels;

pub use cache_rules::CacheRules;
pub use certificates::check_certificate;
pub use tunnels::Tunnels;

const PROVIDER: Provider = Provider::Cloudflare;
