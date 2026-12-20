# Service administration

`zirbana-shares` reconciles the databases, roles, prefixes, buckets and routes assigned to application requests. It administers PostgreSQL, Valkey, SeaweedFS and Traefik through service-specific operations.

## Use in a Rust project

Add `zirbana-shares` to your Cargo dependencies and use the repository's nightly Rust toolchain. Pass the names your application manages when observing a service. Those names define the scope of retirement.

- PostgreSQL takes a `postgres::server::Address`, desired databases and access to their credentials. Use `server::observe`, `postgres::plan` and `server::apply` for database ownership, grants, extensions and connection limits. Supply free storage from the host when known. Apply returns completed changes and any interruption by database or role.
- `postgres::structure::read` reads a SQL directory. `Declaration::digest` identifies the content, and `input_digest` also includes the set of allowed `SchemaRisk` values. Use `SchemaPlan::decode` for native planner output and `Catalog::order` to resolve dependencies and apply the risk policy. Only executable plans enter the resulting order. `SchemaPlan::native` preserves the bytes needed by the planner.
- Use `postgres::recovery::Snapshot::read` to hold a consistent snapshot during a dump. `Restored::compare` distinguishes missing relations, unpopulated relations and changed row counts.
- `redis::Server` accepts a native Redis multiplexed connection for Redis and Valkey. Observe and apply scoped user ACLs. Observation preserves both failures when ACL and command reads fail together. Apply returns each user's result and a separate persistence result.
- SeaweedFS accepts native AWS S3 and IAM clients in `seaweedfs::Server::new`. Use `Server::observe`, `seaweedfs::plan` and `Server::apply` to reconcile buckets and identities. Apply returns completed actions, request IDs when available and the first failure for each share.
- Traefik's `Routes` renders ingress and bucket routes for the file provider and compares them with effective router state.
