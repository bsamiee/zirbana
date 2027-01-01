-- --- [TYPES] ---------------------------------------------------------------------------

create type jobs.history as enum ('keep', 'discard');

-- --- [OPERATIONS] ----------------------------------------------------------------------

create function jobs.fork(history jobs.history) returns json language plpgsql as $$
declare
    counts json;
begin
    perform pg_advisory_xact_lock(jobs.lock_id('append', h.stream)) from jobs.stream h;
    perform from jobs.queue q order by q.name for update;
    while history = 'keep' and (select sum(jobs.append_records(h.stream)) from jobs.stream h) > 0 loop
    end loop;
    select coalesce(json_objectagg(q.queue: q.counts), '{}') into counts from (
        select k.queue, json_objectagg(k.kind: k.amount) as counts from (
            select c.queue, l.kind, sum(c.amount) as amount from jobs.contents c join (values
                ('unfinished'::jobs.content, 'jobs'), ('dead_letters', 'dead_letters'), ('undelivered', 'messages'), ('conflicts', 'messages'),
                ('finished', 'jobs'), ('acknowledged', 'messages'), ('records', 'records')
            ) l (content, kind) on l.content = c.kind and (history = 'discard' or l.content not in ('finished', 'acknowledged', 'records'))
            group by c.queue, l.kind
            union all select h.stream, 'records', h.next_position - greatest(t.position, min(g.position))
                from jobs.stream h join jobs.stream_start t using (stream) join jobs.consumer_group g on g.stream = h.stream
                where history = 'keep' group by h.stream, t.stream having h.next_position > greatest(t.position, min(g.position))) k group by k.queue) q;
    with ended as (delete from jobs.job j where history = 'keep' and (j.finished_at is null or jobs.is_dead(j)) returning j.id)
    delete from jobs.key_claim c using ended e where c.job = e.id;
    truncate jobs.signal, jobs.outbox, jobs.inbox, jobs.inbox_position, jobs.stream_buffer, jobs.worker, jobs.draining_origin;
    if history = 'discard' then
        truncate jobs.job, jobs.workflow_step, jobs.key_claim, jobs.stream_record;
        update jobs.stream_start t set position = h.next_position, stored_at = default from jobs.stream h where h.stream = t.stream;
        perform pg_clear_attribute_stats(s.schemaname, s.tablename, s.attname, s.inherited) from pg_stats s join pg_class c on c.oid = s.tableid
            where c.relnamespace = (select j.relnamespace from pg_class j where j.oid = 'jobs.job'::regclass);
    end if;
    update jobs.queue q set stage = case when q.stage >= 'frozen' then 'serving' else 'sending' end::jobs.stage, destination = null, peer = null, recoverable_since = null, route = default,
                            former = default, visible_from = default, buffered_from = default, pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default;
    update jobs.stream set generation = default;
    update jobs.consumer_group g set (position, unfinished_from, dropped_records) = (select p.at, p.at, 0 from greatest(g.position, h.next_position) p (at))
        from jobs.stream h where h.stream = g.stream;
    truncate jobs.installation;
    insert into jobs.installation (schedules_from) values ('infinity');
    perform jobs.notify_workers('');
    return counts;
end $$;
