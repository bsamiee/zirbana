create or replace function jobs.statistics(queue_name text default null) returns json language sql stable as $$
WITH moment AS MATERIALIZED (SELECT jobs.now() AS now),
held AS MATERIALIZED (
    SELECT q.name AS queue, q.paused, q.retired, g.name AS stream_group, g.position, g.dropped_records, open.*,
           (SELECT count(*) FROM jobs.job j
            WHERE j.queue = q.name AND j.stream_group = coalesce(g.name, '') AND j.outcome >= 'cancelled'
                AND jobs.retained_dead(j.id, j.outcome, j.finished_at, j.dead_letter_released_at, q.retention)) AS dead
    FROM moment m CROSS JOIN jobs.queue q LEFT JOIN jobs.consumer_group g ON g.stream = q.name CROSS JOIN LATERAL (
        SELECT count(*) AS waiting, count(*) FILTER (WHERE j.visible_at <= m.now) AS ready, count(*) FILTER (WHERE j.visible_at > m.now AND j.delivery IS NOT NULL) AS leased,
               count(*) FILTER (WHERE j.visible_at > m.now AND j.delivery IS NULL
                                  AND EXISTS (SELECT FROM jobs.workflow_step o WHERE o.job = j.id AND o.result IS NULL AND o.kind <> 'step')) AS suspended,
               m.now - min(j.visible_at) FILTER (WHERE j.visible_at <= m.now) AS oldest_ready, min(j.stream_position) AS first_open
        FROM jobs.job j WHERE j.queue = q.name AND j.stream_group = coalesce(g.name, '') AND j.finished_at IS NULL
    ) open WHERE q.remote_app IS NULL AND q.stream = (g.name IS NOT NULL) AND (queue_name IS NULL OR q.name = queue_name)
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
    'streams', (
        SELECT coalesce(json_agg(counts ORDER BY counts.name), '[]') FROM (
            SELECT q.name, q.paused, q.retired, s.next_position, s.partition_size,
                (SELECT count(*) FROM jobs.stream_buffer b WHERE b.stream = q.name) AS pending
            FROM jobs.stream s JOIN jobs.queue q ON q.name = s.name WHERE queue_name IS NULL OR q.name = queue_name
        ) counts
    ),
    'consumer_groups', (
        SELECT coalesce(json_agg(counts ORDER BY counts.stream, counts.name), '[]') FROM (
            SELECT h.queue AS stream, h.stream_group AS name, h.paused, h.position, h.first_open AS oldest_unfinished, h.dropped_records AS dropped, h.leased, h.dead,
                   h.position - coalesce(h.first_open, h.position) >= s.partition_size AS blocked,
                   h.waiting + greatest(s.next_position + (SELECT count(*) FROM jobs.stream_buffer b WHERE b.stream = s.name) - h.position, 0) AS lag
            FROM held h JOIN jobs.stream s ON s.name = h.queue WHERE h.stream_group IS NOT NULL
        ) counts
    ),
    'draining_workers', (
        SELECT coalesce(json_agg(json_build_object(
            'id', w.id, 'process', w.process, 'queue', w.queue, 'group', w.stream_group, 'version', w.version, 'handling', w.handling, 'settling', w.settling,
            'leasing', w.leasing, 'cancellations', w.cancellations,
            'handling_remaining', greatest(0, trunc(1000000 * extract(epoch FROM w.handling_until - m.now))) || 'us',
            'shutdown_remaining', trunc(1000000 * extract(epoch FROM w.shutdown_until - m.now)) || 'us'
        ) ORDER BY w.shutdown_until, w.id), '[]')
        FROM moment m CROSS JOIN jobs.draining_worker w WHERE w.shutdown_until > m.now AND (queue_name IS NULL OR w.queue = queue_name)
    ),
    'outboxes', (
        SELECT coalesce(json_agg(counts ORDER BY counts.queue), '[]') FROM (
            SELECT q.name AS queue, sent.pending, (SELECT count(*) FROM jobs.outbox o WHERE o.queue = q.name AND o.conflicted_at IS NOT NULL) AS conflicts,
                   trunc(1000000 * extract(epoch FROM statement_timestamp() - sent.oldest)) || 'us' AS oldest_pending
            FROM jobs.queue q CROSS JOIN LATERAL (
                SELECT count(*) AS pending, min(least(o.sent_at, statement_timestamp())) AS oldest FROM jobs.outbox o WHERE o.queue = q.name AND o.acknowledged_at IS NULL AND o.conflicted_at IS NULL
            ) sent WHERE q.remote_app IS NOT NULL AND (queue_name IS NULL OR q.name = queue_name)
        ) counts
    )
)
$$;
