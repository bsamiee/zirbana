use zirbana_accounts::Provider;

mod cache_rules;
mod tunnels;

pub use cache_rules::CacheRules;
pub use tunnels::Tunnels;

const PROVIDER: Provider = Provider::Cloudflare;
