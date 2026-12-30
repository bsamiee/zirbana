create or replace function jobs.is_left_out(original jobs.job, history jobs.history) returns boolean language sql immutable as $$
    select is_left_out.history = 'discard' or original.finished_at is null or jobs.is_dead(original)
$$;

create or replace function jobs.left_out(history jobs.history) returns json language sql stable as $$
    with contents (queue, kind) as (
        select j.queue, case when jobs.is_dead(j) then 'dead_letters' else 'jobs' end from jobs.job j where jobs.is_left_out(j, left_out.history)
        union all select o.queue, 'messages' from jobs.outbox o where left_out.history = 'discard' or o.acknowledged_at is null
        union all select r.stream, 'records' from jobs.stream_record r
            where left_out.history = 'discard' or r.position >= (select min(g.position) from jobs.consumer_group g where g.stream = r.stream)
        union all select b.stream, 'records' from jobs.stream_buffer b
    )
    select coalesce(json_object_agg(q.queue, q.counts), '{}') from (
        select k.queue, json_object_agg(k.kind, k.count) as counts from (select c.queue, c.kind, count(*) from contents c group by c.queue, c.kind) k group by k.queue) q
$$;

create or replace function jobs.erase_history() returns void language plpgsql as $$
begin
    truncate jobs.job, jobs.workflow_step, jobs.key_claim;
    perform jobs.drop_partitions(array(select p.relation from jobs.stream_partition p));
    perform pg_clear_attribute_stats(s.schemaname, s.tablename, s.attname, s.inherited) from pg_stats s join pg_class c on c.oid = s.tableid
        where c.relnamespace = (select j.relnamespace from pg_class j where j.oid = 'jobs.job'::regclass);
end $$;

create or replace function jobs.fork(history jobs.history) returns json language plpgsql as $$
declare
    counts json;
begin
    perform from jobs.queue q order by q.name for update;
    while fork.history = 'keep' and (select sum(jobs.append_records(s.name)) from jobs.stream s) > 0 loop
    end loop;
    counts := jobs.left_out(fork.history);
    with ended as (delete from jobs.job j where fork.history = 'keep' and jobs.is_left_out(j, fork.history) returning j.id)
    delete from jobs.key_claim c using ended e where c.job = e.id;
    truncate jobs.signal, jobs.outbox, jobs.inbox, jobs.inbox_position, jobs.stream_buffer, jobs.worker, jobs.draining_origin;
    perform jobs.erase_history() where fork.history = 'discard';
    update jobs.queue q set stored = q.stored or q.receiver = q.moving is true, destination = null, receiver = null, recoverable_since = null, moving = null, route = default, former = default,
                            visible_from = default, pruned_through = default, receipts_pruned_through = default, pruned_accepted_position = default;
    update jobs.stream set generation = default;
    update jobs.consumer_group g set position = greatest(g.position, s.next_position), unfinished_from = greatest(g.position, s.next_position), dropped_records = default
        from jobs.stream s where s.name = g.stream;
    update jobs.installation set origin = default, recoverable_since = default, schedules_from = 'infinity', clock_offset = default, clock_read_at = default,
                                 floor_sampled_at = default, floor_writers = default;
    perform jobs.notify_workers('');
    return counts;
end $$;
