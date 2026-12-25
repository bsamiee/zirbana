# [ARCHITECTURE]

These rules decide what a package holds and where a new operation goes. [Architecture](../ARCHITECTURE.md) names the packages, the decisions each one owns, and the reasons behind the rules on effects.

## [01]-[PACKAGES]

- Give a package every operation a caller installs it for, including those the engine does not use
- Keep the model, invariants and operations of a capability together when they share private state or form one operation for a caller
- Split a package where one part is useful alone. Publish it with the dependencies and assets its operations need
- When `deployment` assembles steps that outside callers need together, give the capability an operation that owns those steps
- Take plain inputs, never a project document. The packages that [know the definition](../ARCHITECTURE.md#031-boundaries) translate it into operations
- Keep the definition model and its schema in `definition/project`. Keep process arguments, exit status and terminal output in `cli/`

For example, [`networking/dns`](../../crates/networking/dns/README.md) compares desired with observed records and knows nothing of routes. `deployment` turns routes into records, and then calls the package as any other program would.

## [02]-[IMPLEMENTATIONS]

- Give implementations that can replace each other one trait, with shared request, observation and result types
- Give each category self-hosted and hosted implementations, as `mesh-networks` has with NetBird and Tailscale. Register each implementation once
- Select the provider and account of each capability explicitly
- Call the maintained SDK of a provider. Without one, generate the calls from its published specification, or implement its published protocol
- Keep the wire types, request construction, ID rules and recovery guarantees of a provider in its implementation module
- Take inputs that one provider alone has through its module, such as `machines::aws::Launch`
- State through the shared contract what an implementation supports, as `ZoneProvider::capabilities` and `Supplier::replay` do
- Put a provider client that several capabilities use in `cloud/accounts`. What it does to a resource stays with the capability

## [03]-[OPERATIONS]

- Compute changes from desired, observed and recorded values. Each change keeps its resource identity and dependencies until it is done
- Make the owner of an effect complete it and clean up after it
- Record a request before you send it, its receipt when it arrives, and completed work as it happens. A later run resumes from these records
- After a lost reply, resume the recorded operation or find it by the identity its provider supports. Report uncertainty when neither works
- Declare a database schema as the state it must have. Renames, removals and moves are explicit, and keep data by default
- Create, change, observe, move, recover and remove a resource through one contract. For objects at a supplier, it is `Supplier`

[Effects](../ARCHITECTURE.md#032-effects) says which effects need no record. [Providers](../design/providers.md#04-lost_replies) lists what each provider guarantees after a lost reply.
