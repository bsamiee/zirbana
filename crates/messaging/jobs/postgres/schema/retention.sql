create or replace function jobs.advance_visibility_floor() returns boolean language plpgsql as $$
declare
    held record;
    writers text[];
    is_held boolean;
begin
    select r.at < i.clock_read_at as is_set_back, greatest(i.clock_read_at, r.at) as clock_read_at, i.clock_offset + greatest(i.clock_read_at - r.at, '0') as clock_offset,
           i.floor_sampled_at, i.floor_writers
        into held from jobs.installation i cross join lateral (select clock_timestamp() + i.clock_offset as at) r;
    select coalesce(array_agg(distinct l.id) filter (where l.is_writing or held.is_set_back), '{}'),
           not held.is_set_back and (current_setting('transaction_isolation') <> 'read committed' or coalesce(bool_or(l.id = any(held.floor_writers)), false))
        into writers, is_held
        from (select l.virtualtransaction as id, (l.relation, l.database, l.mode) = ('jobs.job'::regclass, d.oid, 'RowExclusiveLock') as is_writing
              from pg_locks l join pg_database d on d.datname = current_database()) l;
    update jobs.queue set visible_from = '-infinity' where held.is_set_back;
    update jobs.queue q set visible_from = floor.at
        from jobs.queue f cross join lateral (
            select least(held.floor_sampled_at, min(w.visible_at)) as at, min(w.visible_at) is not null as is_waiting
            from (select '' as name union all select g.name from jobs.consumer_group g where g.stream = f.name) reader left join lateral (
                select j.visible_at from jobs.job j where j.queue = f.name and j.stream_group = reader.name and j.finished_at is null and j.visible_at >= f.visible_from order by j.visible_at limit 1
            ) w on true
        ) floor
        where not is_held and not held.is_set_back and held.floor_sampled_at is not null and f.remote_app is null and q.name = f.name and q.visible_from < floor.at
          and (floor.is_waiting or exists (select from jobs.job j where j.queue = f.name and j.outcome < 'failed' and j.finished_at > f.visible_from - held.clock_offset)
                                or exists (select from jobs.job j where j.queue = f.name and j.outcome >= 'failed' and j.finished_at > f.visible_from - held.clock_offset));
    update jobs.installation i set clock_offset = held.clock_offset, clock_read_at = held.clock_read_at,
                                   floor_sampled_at = case when is_held then i.floor_sampled_at when not held.is_set_back then held.clock_read_at end,
                                   floor_writers = case when is_held then i.floor_writers else writers end;
    return not is_held and not held.is_set_back and held.floor_sampled_at is not null;
end $$;

create or replace function jobs.delete_expired(out deleted_jobs int, out deleted_signals int, out deleted_messages int, out deleted_records int) language plpgsql as $$
declare
    clock timestamptz := jobs.now();
    expired record;
begin
    delete from jobs.worker_version v where v.present_until < clock;
    with finished as (select j.id from jobs.queue q cross join lateral (
                          select j.id from jobs.job j where j.queue = q.name and j.outcome < 'failed'
                             and j.finished_at <= statement_timestamp() - case when q.stream then interval '1 minute' else q.retention end
                          order by j.finished_at, j.id limit 1000 for update skip locked) j),
         dead as (select j.id from jobs.queue q cross join lateral (
                      select j.id from jobs.job j where j.queue = q.name and j.outcome >= 'failed' and j.finished_at <= statement_timestamp() - q.retention
                      order by j.finished_at, j.id limit 1000 for update skip locked) j),
         gone as (delete from jobs.job j using (table finished union all table dead) d where j.id = d.id returning 1)
    select count(*) into deleted_jobs from gone;
    with due as (select s.queue, s.name, s.sent_at + q.retention as ends_at, q.retention from jobs.signal s join jobs.queue q on q.name = s.queue
                 where s.expires_at < clock order by s.expires_at limit 1000 for update of s skip locked),
         oldest as (select d.queue, (select min(j.enqueued_at) from jobs.job j where j.queue = d.queue and (j.finished_at is null or j.outcome >= 'failed')) as at from due d group by d.queue),
         judged as (select d.*, coalesce(o.at <= d.ends_at, false) as is_needed from due d join oldest o on o.queue = d.queue),
         kept as (update jobs.signal s set expires_at = clock + d.retention from judged d where d.is_needed and s.queue = d.queue and s.name = d.name),
         gone as (delete from jobs.signal s using judged d where not d.is_needed and s.queue = d.queue and s.name = d.name returning 1)
    select count(*) into deleted_signals from gone;
    with due as (select o.id from jobs.queue q cross join lateral (
                     select o.id from jobs.outbox o where o.queue = q.name and o.acknowledged_at < statement_timestamp() - interval '1 day'
                     order by o.acknowledged_at limit 1000 for update skip locked) o),
         gone as (delete from jobs.outbox o using due d where o.id = d.id returning o.queue, o.position),
         pruned as (update jobs.queue q set pruned_through = greatest(q.pruned_through, g.position) from (select queue, max(position) as position from gone group by queue) g where q.name = g.queue)
    select count(*) into deleted_messages from gone;
    deleted_records := 0;
    for expired in
        select h.name as stream, min(r.position) as first_position, max(r.position) as last_position, count(*) as records
        from jobs.stream h join jobs.queue q on q.name = h.name
             cross join lateral (select max(p.first_position) as first_position from jobs.stream_partition p where p.stream = h.name and p.first_position <= h.next_position) current
             cross join lateral (
                 select a.position from (select r.position, count(*) filter (where r.sent_at >= statement_timestamp() - q.retention) over (order by r.position) as retained
                                         from jobs.stream_record r where r.stream = h.name and r.position >= current.first_position) a
                 where a.retained < 1 limit 1000) r
        group by h.name loop
        delete from jobs.stream_record r where r.stream = expired.stream and r.position between expired.first_position and expired.last_position;
        deleted_records := deleted_records + expired.records;
    end loop;
end $$;

create or replace function jobs.maintain() returns interval language plpgsql security definer set search_path = pg_catalog, pg_temp set lock_timeout = '1s' as $$
declare
    idle constant interval := '30 seconds';
    settled boolean;
    most int;
    appended int;
    expired regclass[];
begin
    if not pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) then
        return idle;
    end if;
    settled := jobs.advance_visibility_floor();
    select greatest(d.deleted_jobs, d.deleted_signals, d.deleted_messages, d.deleted_records) into most from jobs.delete_expired() d;
    appended := (select sum(jobs.append_records(h.name)) from jobs.stream h where exists (select from jobs.stream_buffer b where b.stream = h.name));
    begin
        perform set_config('lock_timeout', '100ms', true);
        expired := array(
            select z.relation
            from (select p.*, h.next_position, h.max_bytes, q.retention,
                         sum(case when h.max_bytes is not null then pg_total_relation_size(p.relation) end) over (partition by p.stream order by p.first_position desc) as newer_bytes
                  from jobs.stream_partition p join jobs.stream h on h.name = p.stream join jobs.queue q on q.name = p.stream) z
            where z.end_position <= z.next_position
              and (z.newer_bytes > z.max_bytes
                   or (select r.position from jobs.stream_record r where r.stream = z.stream and r.position >= z.first_position and r.position < z.end_position
                         and r.sent_at >= statement_timestamp() - z.retention order by r.position desc limit 1) is null));
        perform jobs.drop_partitions(expired);
    exception when lock_not_available then
        null;
    end;
    return case when most >= 1000 or appended > 0 and exists (select from jobs.stream_buffer) then interval '0'
                when not settled or exists (select from jobs.queue q cross join lateral (
                    select from jobs.job j where j.queue = q.name and j.outcome < 'failed' and j.finished_at > statement_timestamp() - idle limit 1) j) then interval '1 second'
                else idle end;
end $$;
