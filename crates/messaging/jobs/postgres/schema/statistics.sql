create or replace function jobs.statistics() returns json language sql stable as $$
WITH moment AS MATERIALIZED (SELECT jobs.now() AS now),
held AS MATERIALIZED (
    SELECT q.name AS queue, q.paused, q.retired, g.name AS stream_group, g.position, g.dropped_records, open.*,
           (SELECT count(*) FROM jobs.job j
            WHERE j.queue = q.name AND j.stream_group = coalesce(g.name, '') AND j.outcome >= 'failed' AND j.finished_at > statement_timestamp() - q.retention) AS dead
    FROM moment m CROSS JOIN jobs.queue q LEFT JOIN jobs.consumer_group g ON g.stream = q.name CROSS JOIN LATERAL (
        SELECT count(*) AS waiting, count(*) FILTER (WHERE j.visible_at <= m.now) AS ready, count(*) FILTER (WHERE j.visible_at > m.now AND j.delivery IS NOT NULL) AS leased,
               count(*) FILTER (WHERE j.visible_at > m.now AND j.delivery IS NULL
                                  AND EXISTS (SELECT FROM jobs.workflow_step o WHERE o.job = j.id AND o.result IS NULL AND o.kind <> 'step')) AS suspended,
               m.now - min(j.visible_at) FILTER (WHERE j.visible_at <= m.now) AS oldest_ready, min(j.stream_position) AS first_open
        FROM jobs.job j WHERE j.queue = q.name AND j.stream_group = coalesce(g.name, '') AND j.finished_at IS NULL
    ) open WHERE q.remote_app IS NULL AND q.stream = (g.name IS NOT NULL)
)
SELECT json_build_object(
    'at', statement_timestamp(),
    'queues', (
        SELECT coalesce(json_agg(counts ORDER BY counts.name), '[]') FROM (
            SELECT h.queue AS name, h.paused, h.retired, h.ready, h.waiting - h.ready - h.leased - h.suspended AS delayed, h.leased, h.suspended, h.dead,
                   trunc(1000000 * extract(epoch FROM h.oldest_ready)) || 'us' AS oldest_ready
            FROM held h WHERE h.stream_group IS NULL
        ) counts
    ),
    'consumer_groups', (
        SELECT coalesce(json_agg(counts ORDER BY counts.stream, counts.name), '[]') FROM (
            SELECT h.queue AS stream, h.stream_group AS name, h.paused, coalesce(h.first_open, h.position) AS position, h.dropped_records AS dropped, h.leased, h.dead,
                   h.waiting + greatest(s.next_position + (SELECT count(*) FROM jobs.stream_buffer b WHERE b.stream = s.name) - h.position, 0) AS lag
            FROM held h JOIN jobs.stream s ON s.name = h.queue WHERE h.stream_group IS NOT NULL
        ) counts
    ),
    'outboxes', (
        SELECT coalesce(json_agg(counts ORDER BY counts.queue), '[]') FROM (
            SELECT q.name AS queue, sent.pending, (SELECT count(*) FROM jobs.outbox o WHERE o.queue = q.name AND o.conflicted_at IS NOT NULL) AS conflicts,
                   trunc(1000000 * extract(epoch FROM statement_timestamp() - sent.oldest)) || 'us' AS oldest_pending
            FROM jobs.queue q CROSS JOIN LATERAL (
                SELECT count(*) AS pending, min(least(o.sent_at, statement_timestamp())) AS oldest FROM jobs.outbox o WHERE o.queue = q.name AND o.acknowledged_at IS NULL AND o.conflicted_at IS NULL
            ) sent WHERE q.remote_app IS NOT NULL
        ) counts
    )
)
$$;
