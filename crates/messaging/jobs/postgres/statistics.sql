WITH queue_counts AS (
    SELECT q.name, q.paused,
           count(j.id) FILTER (WHERE j.state = 'waiting' AND job.ready) AS ready,
           count(j.id) FILTER (WHERE j.state = 'waiting' AND NOT job.ready AND NOT job.leased AND NOT job.suspended) AS delayed,
           count(j.id) FILTER (WHERE j.state = 'waiting' AND job.leased) AS leased,
           count(j.id) FILTER (WHERE j.state = 'waiting' AND job.suspended AND NOT job.ready) AS suspended,
           count(j.id) FILTER (WHERE j.state = 'dead') AS dead,
           make_interval(secs => extract(epoch FROM transaction_timestamp() - min(j.visible_at) FILTER (WHERE j.state = 'waiting' AND job.ready))::float8) AS oldest_ready
    FROM jobs.queue q LEFT JOIN jobs.job j ON j.queue = q.name AND j.state IN ('waiting', 'dead')
    CROSS JOIN LATERAL (
        SELECT coalesce(j.lease_until > transaction_timestamp(), false) AS leased,
               j.visible_at BETWEEN q.visible_from AND transaction_timestamp()
                 AND (j.lease_until IS NULL OR j.lease_until <= transaction_timestamp()) AS ready,
               j.delivery IS NULL AND EXISTS (
                   SELECT FROM jobs.workflow_step o WHERE o.job = j.id AND o.status = 'pending' AND o.kind IN ('sleep', 'wait')
               ) AS suspended
    ) job
    WHERE q.remote_app IS NULL AND NOT q.stream
    GROUP BY q.name
), group_counts AS (
    SELECT g.stream, g.name, g.position, greatest(s.next_position - g.position, 0) AS lag, g.dropped_records AS dropped,
           coalesce(g.leased_until > transaction_timestamp(), false) AS leased
    FROM jobs.consumer_group g JOIN jobs.stream s ON s.name = g.stream
), outbox_counts AS (
    SELECT q.name AS queue,
           count(o.id) FILTER (WHERE o.conflicted_at IS NULL) AS pending,
           count(o.conflicted_at) AS conflicts,
           make_interval(secs => extract(epoch FROM greatest(transaction_timestamp() - min(o.sent_at) FILTER (WHERE o.conflicted_at IS NULL), '0'))::float8) AS oldest_pending
    FROM jobs.queue q LEFT JOIN jobs.outbox o ON o.queue = q.name AND o.acknowledged_at IS NULL
    WHERE q.remote_app IS NOT NULL
    GROUP BY q.name
)
SELECT json_build_object(
    'at', transaction_timestamp(),
    'queues', coalesce((SELECT json_agg(queue_counts ORDER BY name) FROM queue_counts), '[]'),
    'consumer_groups', coalesce((SELECT json_agg(group_counts ORDER BY stream, name) FROM group_counts), '[]'),
    'outboxes', coalesce((SELECT json_agg(outbox_counts ORDER BY queue) FROM outbox_counts), '[]')
)
