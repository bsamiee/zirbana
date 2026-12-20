# Service administration

`zirbana-shares` reconciles the databases, roles, prefixes, buckets and routes assigned to application requests. It administers PostgreSQL, Valkey, SeaweedFS and Traefik through service-specific operations.

## Use in a Rust project

Add `zirbana-shares` to your Cargo dependencies and use the repository's nightly Rust toolchain. Pass the names your application manages when observing a service. Those names define the scope of retirement.

- PostgreSQL takes an explicit `postgres::server::Address`, desired databases and access to their credentials. Use `server::observe`, `postgres::plan` and `server::apply` for database ownership, grants, extensions and connection limits. Apply returns completed changes and any interruption by database or role. Use `postgres::recovery::Snapshot::read` to export a consistent snapshot for a dump.
- Valkey accepts a native Redis multiplexed connection in `valkey::observe` and `valkey::apply`. Apply returns each user's ACL result and a separate persistence result.
- SeaweedFS accepts native AWS S3 and IAM clients in `seaweedfs::Server::new`. Use `Server::observe`, `seaweedfs::plan` and `Server::apply` to reconcile buckets and identities. Apply returns completed actions, request IDs when available and the first failure for each share.
- Traefik's `Routes` and `BucketRoutes` render their file-provider configuration and compare it with effective router state.
