WITH moment AS MATERIALIZED (SELECT jobs.now() AS now),
reader AS (
    SELECT q.name AS queue, '' AS stream_group FROM jobs.queue q WHERE q.remote_app IS NULL AND NOT q.stream
    UNION ALL SELECT g.stream, g.name FROM jobs.consumer_group g
),
held AS MATERIALIZED (
    SELECT r.queue, r.stream_group, open.* FROM moment m CROSS JOIN reader r CROSS JOIN LATERAL (
        SELECT count(*) AS waiting, count(*) FILTER (WHERE j.visible_at <= m.now) AS ready, count(*) FILTER (WHERE j.visible_at > m.now AND j.delivery IS NOT NULL) AS leased,
               count(*) FILTER (WHERE j.visible_at > m.now AND j.delivery IS NULL
                                  AND EXISTS (SELECT FROM jobs.workflow_step o WHERE o.job = j.id AND o.result IS NULL AND o.kind <> 'step')) AS suspended,
               m.now - min(j.visible_at) FILTER (WHERE j.visible_at <= m.now) AS oldest_ready
        FROM jobs.job j WHERE j.queue = r.queue AND j.stream_group = r.stream_group AND j.finished_at IS NULL
    ) open
)
SELECT json_build_object(
    'at', statement_timestamp(),
    'queues', (
        SELECT coalesce(json_agg(counts ORDER BY counts.name), '[]') FROM (
            SELECT q.name, q.paused, q.retired, h.ready, h.waiting - h.ready - h.leased - h.suspended AS delayed, h.leased, h.suspended,
                   (SELECT count(*) FROM jobs.job j WHERE j.queue = q.name AND j.outcome >= 'failed' AND j.finished_at > statement_timestamp() - q.retention) AS dead,
                   trunc(1000000 * extract(epoch FROM h.oldest_ready)) || 'us' AS oldest_ready
            FROM jobs.queue q JOIN held h ON h.queue = q.name AND h.stream_group = ''
        ) counts
    ),
    'consumer_groups', (
        SELECT coalesce(json_agg(counts ORDER BY counts.stream, counts.name), '[]') FROM (
            SELECT g.stream, g.name, q.paused, jobs.finished_through(g) AS position, g.dropped_records AS dropped, h.leased,
                   (SELECT count(*) FROM jobs.job j WHERE j.queue = g.stream AND j.stream_group = g.name AND j.outcome >= 'failed' AND j.finished_at > statement_timestamp() - q.retention) AS dead,
                   h.waiting + greatest(s.next_position + (SELECT count(*) FROM jobs.stream_buffer b WHERE b.stream = s.name) - g.position, 0) AS lag
            FROM jobs.consumer_group g JOIN jobs.stream s ON s.name = g.stream JOIN jobs.queue q ON q.name = g.stream JOIN held h ON h.queue = g.stream AND h.stream_group = g.name
        ) counts
    ),
    'outboxes', (
        SELECT coalesce(json_agg(counts ORDER BY counts.queue), '[]') FROM (
            SELECT q.name AS queue, sent.pending, (SELECT count(*) FROM jobs.outbox o WHERE o.queue = q.name AND o.conflicted_at IS NOT NULL) AS conflicts,
                   trunc(1000000 * extract(epoch FROM greatest(statement_timestamp() - sent.oldest, interval '0'))) || 'us' AS oldest_pending
            FROM jobs.queue q CROSS JOIN LATERAL (
                SELECT count(*) AS pending, min(o.sent_at) AS oldest FROM jobs.outbox o WHERE o.queue = q.name AND o.acknowledged_at IS NULL AND o.conflicted_at IS NULL
            ) sent WHERE q.remote_app IS NOT NULL
        ) counts
    )
)
