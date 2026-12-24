SELECT json_build_object(
    'at', statement_timestamp(),
    'queues', (
        SELECT coalesce(json_agg(counts ORDER BY counts.name), '[]') FROM (
            SELECT q.name, q.paused,
                   count(*) FILTER (WHERE job.is_due) AS ready,
                   count(*) FILTER (WHERE NOT job.is_due AND j.delivery IS NULL AND NOT job.is_suspended) AS delayed,
                   count(*) FILTER (WHERE NOT job.is_due AND j.delivery IS NOT NULL) AS leased,
                   count(*) FILTER (WHERE NOT job.is_due AND job.is_suspended) AS suspended,
                   (SELECT count(*) FROM jobs.job d WHERE d.queue = q.name AND d.outcome >= 'failed') AS dead,
                   trunc(1000000 * extract(epoch FROM jobs.now() - min(j.visible_at) FILTER (WHERE job.is_due))) || 'us' AS oldest_ready
            FROM jobs.queue q LEFT JOIN jobs.job j ON j.queue = q.name AND j.finished_at IS NULL CROSS JOIN LATERAL (
                SELECT j.visible_at BETWEEN q.visible_from AND jobs.now() AS is_due,
                       j.delivery IS NULL AND EXISTS (SELECT FROM jobs.workflow_step o WHERE o.job = j.id AND o.result IS NULL AND o.kind <> 'step') AS is_suspended
            ) job
            WHERE q.remote_app IS NULL AND NOT q.stream GROUP BY q.name
        ) counts
    ),
    'consumer_groups', (
        SELECT coalesce(json_agg(counts ORDER BY counts.stream, counts.name), '[]') FROM (
            SELECT g.stream, g.name, jobs.finished_through(g) AS position, greatest(s.next_position - g.position, 0) + held.waiting AS lag, g.dropped_records AS dropped, held.leased
            FROM jobs.consumer_group g JOIN jobs.stream s ON s.name = g.stream CROSS JOIN LATERAL (
                SELECT count(*) AS waiting, count(*) FILTER (WHERE j.delivery IS NOT NULL AND j.visible_at > jobs.now()) AS leased
                FROM jobs.job j WHERE j.queue = g.stream AND j.stream_group = g.name AND j.finished_at IS NULL
            ) held
        ) counts
    ),
    'outboxes', (
        SELECT coalesce(json_agg(counts ORDER BY counts.queue), '[]') FROM (
            SELECT q.name AS queue, count(o.id) FILTER (WHERE o.conflicted_at IS NULL) AS pending, count(o.conflicted_at) AS conflicts,
                   trunc(1000000 * extract(epoch FROM greatest(statement_timestamp() - min(o.sent_at) FILTER (WHERE o.conflicted_at IS NULL), interval '0'))) || 'us' AS oldest_pending
            FROM jobs.queue q LEFT JOIN jobs.outbox o ON o.queue = q.name AND o.acknowledged_at IS NULL WHERE q.remote_app IS NOT NULL GROUP BY q.name
        ) counts
    )
)
