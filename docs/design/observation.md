# Operating a deployment

## Evidence available now

The operator can select a machine, service, app process or container by name. A qualified address disambiguates a machine. Resolve only objects owned by that deployment. Exclude abandoned replacement stages. A failure on another host must leave a reachable target accessible.

Logs carry container output and support timestamps, a tail and following a running stream. Interactive connections preserve input, standard output, standard error and termination status where the transport supplies them. A terminal may combine the two output streams. Closing input must still permit the process to finish writing.

`metrics` reads the selected project and can print a human summary, JSON or send metrics over OTLP. Keep each successful sample and identify any failed target. Missing measurements are unknown. An explicitly unlimited task count is different from a measured limit of zero.

| Source | Interpretation |
| --- | --- |
| Docker | CPU time and throttling, memory and working set, task count, block I/O and network traffic. Retain interface or device identity. |
| Linux | The named machine inventory can include CPU, memory and I/O pressure. Partial stalls and stalls affecting every active task carry different meanings. |
| PostgreSQL | Connections, active and idle transactions, oldest work, waits, blockers, prepared transactions, replication, retained WAL, slot health, maintenance and restart requirements |
| OTLP | Preserve source timestamps, units, cumulative counters and known reset times. A collector warning and rejected data points have different outcomes. |

A container start time can anchor cgroup counters when it precedes the sample. Network devices can have different lifetimes. Keep their start unknown when the source provides none. A working set is a current value. A count of completed lock waits belongs to the source's statistics interval. A running lock wait can exist before it enters that count.

## Required operating history

- Correlate app, service, host, deployment and request identity across logs, metrics, traces, exceptions, profiling and release events. Keep application instrumentation usable with an external telemetry service.
- Give local inspection a bounded footprint. For persistent storage, size disk, retention and ingestion separately. Limit label cardinality and expose dropped samples, queueing, retry and collector failure.
- Show pool saturation and queue delay by role, vacuum and index progress, WAL runway, replica lag, backup age, object growth, worker retries and failures to settle. Derive alerts from a declared objective or an observed budget.
- Provide time-range queries, dashboards, independent uptime probes, error grouping, release regressions, alert routing and incident resolution. A process reporting healthy cannot establish outside reachability.
- Record what an operator changed, which native resource acknowledged it and where a recovery can resume. Preserve history across a storage or provider move. A point-in-time sample alone supplies no alert history.
