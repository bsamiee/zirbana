create or replace function jobs.is_left_out(original jobs.job, history jobs.history) returns boolean language sql immutable as $$
    select is_left_out.history = 'discard' or original.finished_at is null or jobs.is_dead(original)
$$;

create or replace function jobs.fork(history jobs.history) returns json language plpgsql as $$
declare
    counts json;
begin
    perform from jobs.queue q order by q.name for update;
    while fork.history = 'keep' and (select sum(jobs.append_records(s.name)) from jobs.stream s) > 0 loop
    end loop;
    with contents (queue, kind) as (
        select j.queue, case when jobs.is_dead(j) then 'dead_letters' else 'jobs' end from jobs.job j where jobs.is_left_out(j, fork.history)
        union all select o.queue, 'messages' from jobs.outbox o where fork.history = 'discard' or o.acknowledged_at is null
        union all select r.stream, 'records' from jobs.stream_record r
            where fork.history = 'discard' or r.position >= (select min(g.position) from jobs.consumer_group g where g.stream = r.stream)
        union all select b.stream, 'records' from jobs.stream_buffer b
    )
    select coalesce(json_object_agg(q.queue, q.counts), '{}') into counts from (
        select k.queue, json_object_agg(k.kind, k.count) as counts from (select c.queue, c.kind, count(*) from contents c group by c.queue, c.kind) k group by k.queue) q;
    with ended as (delete from jobs.job j where fork.history = 'keep' and jobs.is_left_out(j, fork.history) returning j.id)
    delete from jobs.key_claim c using ended e where c.job = e.id;
    truncate jobs.signal, jobs.outbox, jobs.inbox, jobs.inbox_position, jobs.stream_buffer, jobs.worker, jobs.draining_origin;
    if fork.history = 'discard' then
        truncate jobs.job, jobs.workflow_step, jobs.key_claim, jobs.stream_record;
        update jobs.stream_start t set position = s.next_position, stored_at = default, bytes = s.stored_bytes from jobs.stream s where s.name = t.stream;
        perform pg_clear_attribute_stats(s.schemaname, s.tablename, s.attname, s.inherited) from pg_stats s join pg_class c on c.oid = s.tableid
            where c.relnamespace = (select j.relnamespace from pg_class j where j.oid = 'jobs.job'::regclass);
    end if;
    update jobs.queue q set stage = case when q.stage >= 'frozen' then 'serving' else 'sending' end::jobs.stage, destination = null, peer = null, recoverable_since = null, route = default, former = default,
                            visible_from = default, buffered_from = default, pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default;
    update jobs.stream set generation = default;
    update jobs.consumer_group g set position = greatest(g.position, s.next_position), unfinished_from = greatest(g.position, s.next_position), dropped_records = default
        from jobs.stream s where s.name = g.stream;
    update jobs.installation set origin = default, recoverable_since = default, schedules_from = 'infinity', clock_offset = default, clock_read_at = default,
                                 floor_sampled_at = default, floor_writers = default;
    perform jobs.notify_workers('');
    return counts;
end $$;
