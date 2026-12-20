WITH queued AS (
    SELECT q.name, q.paused,
           count(j.id) FILTER (WHERE j.state = 'waiting' AND phase.ready) AS ready,
           count(j.id) FILTER (WHERE j.state = 'waiting' AND NOT phase.ready AND NOT phase.held AND NOT phase.suspended) AS delayed,
           count(j.id) FILTER (WHERE j.state = 'waiting' AND phase.held) AS leased,
           count(j.id) FILTER (WHERE j.state = 'waiting' AND phase.suspended AND NOT phase.ready) AS suspended,
           count(j.id) FILTER (WHERE j.state = 'dead') AS dead,
           min(j.visible_at) FILTER (WHERE j.state = 'waiting' AND phase.ready) AS oldest_ready
    FROM zirbana.queue q LEFT JOIN zirbana.job j ON j.queue = q.name AND j.state IN ('waiting', 'dead')
    CROSS JOIN LATERAL (
        SELECT coalesce(j.lease_until > transaction_timestamp(), false) AS held,
               j.visible_at BETWEEN q.floor AND transaction_timestamp()
                 AND (j.lease_until IS NULL OR j.lease_until <= transaction_timestamp()) AS ready,
               j.delivery IS NULL AND EXISTS (
                   SELECT FROM zirbana.op o WHERE o.job = j.id AND o.phase = 'pending' AND o.kind IN ('sleep', 'wait')
               ) AS suspended
    ) phase
    WHERE q.receiver IS NULL AND NOT q.stream
    GROUP BY q.name
), reading AS (
    SELECT r.stream, r."group", r.position, greatest(h.next - r.position, 0) AS lag, r.dropped,
           coalesce(r.until > transaction_timestamp(), false) AS held
    FROM zirbana.reader r JOIN zirbana.head h ON h.stream = r.stream
), outboxed AS (
    SELECT q.name AS queue,
           count(o.id) FILTER (WHERE o.parked_at IS NULL) AS pending,
           count(o.parked_at) AS parked,
           min(o.sent_at) FILTER (WHERE o.parked_at IS NULL) AS oldest_pending
    FROM zirbana.queue q LEFT JOIN zirbana.outbox o ON o.queue = q.name AND o.acked_at IS NULL
    WHERE q.receiver IS NOT NULL
    GROUP BY q.name
)
SELECT coalesce((SELECT json_agg(queued ORDER BY name) FROM queued), '[]'),
       coalesce((SELECT json_agg(reading ORDER BY stream, "group") FROM reading), '[]'),
       coalesce((SELECT json_agg(outboxed ORDER BY queue) FROM outboxed), '[]')
