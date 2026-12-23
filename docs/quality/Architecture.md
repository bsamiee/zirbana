# [ARCHITECTURE]

Each capability owns the operations a caller installs it to perform. Deployment composes capabilities through their public APIs.

## [01]-[PACKAGES]

- Keep the model, invariants and operations of a capability together when they share private state or form one operation for a caller
- Split a package at an independently useful contract. Publish the package with the dependencies and assets its operations need
- Keep the public capability complete when the engine uses only part of it
- Give optional backends with independent dependencies their own features
- Accept capability inputs without a project document. Resolve project declarations in the packages that translate them into operations
- Keep the definition model and schema in `definition/project`. Keep process arguments, exit status and terminal output in `cli/`

`networking/dns` takes desired and observed DNS records. Deployment resolves routes into records and uses the same DNS API as other callers. [DNS API](../../crates/networking/dns/README.md)

## [02]-[IMPLEMENTATIONS]

- Give interchangeable implementations one trait and shared request, observation and result types
- Give each implementation its own module beside the shared trait
- Give categories self-hosted and hosted implementations. Register each implementation once
- Select a provider and account explicitly for each capability
- Keep each provider's wire types, request construction, ID rules and recovery guarantees in its implementation module
- Call the provider's maintained SDK, generate calls from its published specification when it has no SDK, or implement its published protocol directly
- Report supported operations and settings through the shared contract. Expose provider-specific inputs through the provider module
- Put provider clients shared across capabilities in `cloud/accounts`. Keep resource behavior with the capability using the client

## [03]-[OPERATIONS]

- Compute changes from desired, observed and recorded values. Keep each change's resource identity and dependencies through execution
- Give the effect's owner responsibility for completion and cleanup. Set deadlines and concurrency from caller policy and provider limits
- Record request identity before dispatch. Keep the provider receipt when it arrives so a later invocation can resume the operation
- After a lost reply, resume the recorded operation or recover it by the identity supported by the provider. Report uncertainty when neither works
- Record completed work as it happens. Keep it available for resumption when a later operation fails
- Define database schema as desired state. Give renames, removals and moves explicit semantics that preserve data by default
- Use the same lifecycle contract to create, change, observe, move, recover and remove a resource

Product roles and the dependency graph belong in [Architecture](../ARCHITECTURE.md). Recovery guarantees for individual providers belong in [Providers](../design/providers.md).
