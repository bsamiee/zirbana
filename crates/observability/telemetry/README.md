# Workload observation and telemetry

`zirbana-telemetry` samples workloads, receives and exports native OpenTelemetry batches, and evaluates availability.

## Sample workloads

The default features enable Docker and PostgreSQL sampling. Docker observations preserve missing measurements, container states, device and network identity, and independent inspection failures. PostgreSQL observes activity, lock waits, role attribution, WAL, replication, archives and maintenance. Use a SQLx connection for PostgreSQL or the PgBouncer administrative database.

Enable `redis` to read Redis or Valkey through an existing asynchronous Redis connection. `Redis::from_info` accepts an independently collected INFO response. Both paths retain the server timestamp when present.

Enable `prometheus` to scrape an exact Prometheus or OpenMetrics text URL. Supply the request deadline, byte limit and OpenTelemetry resource identity. The scrape preserves metric labels and instrumentation scopes, and returns an OTLP metrics batch for the same storage and export paths as workload samples.

## Send and receive telemetry

Use `otlp::Collector` to send native metrics, logs and traces over HTTP or gRPC. Configure endpoints directly or through standard OTLP environment variables. Delivery distinguishes acceptance, warnings and rejected records.

Enable `receiver` to receive OTLP/HTTP protobuf or JSON and OTLP/gRPC on one listener. Compose the Axum router with your application or serve it directly. The router includes a dashboard, history queries and an OpenMetrics or Prometheus text scrape at `/metrics`.

## Read retained observations

Enable `history` for SQLite retention by age, batch count and encoded bytes. Record native batches with an optional durable identity and filter them by time, resource and trace. Raw results use sequence cursors. Service timings read the full query window. Incident reports group exceptions and report how many earlier incidents exceeded the output limit. The same store supports objective state and pending alert deliveries.

Run an availability probe with a caller-owned HTTP client. Evaluate completed cadence slots with `availability::Objective` and compare error-budget consumption across two windows with an alert rule. The report includes expected, available and failed slots, and an alert can fire when the recorded failures prove that the budget was exceeded despite missing samples.
