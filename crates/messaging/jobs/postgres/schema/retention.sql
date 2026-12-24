create or replace function jobs.advance_visibility_floor() returns boolean language plpgsql as $$
declare
    taken timestamptz := clock_timestamp();
    writers text[] := array(select l.virtualtransaction from pg_locks l
                            where l.locktype = 'relation' and l.database = (select d.oid from pg_database d where d.datname = current_database())
                              and l.relation = 'jobs.job'::regclass and l.mode = 'RowExclusiveLock');
    sampled jobs.installation;
begin
    select * into sampled from jobs.installation for update;
    if exists (select from pg_locks l where l.virtualtransaction = any(sampled.floor_writers)) then
        return false;
    end if;
    update jobs.queue q set visible_from = floor.at
        from jobs.queue f cross join lateral (
            select least(sampled.floor_sampled_at, min(w.visible_at)) as at
            from (select '' as name union all select g.name from jobs.consumer_group g where g.stream = f.name) held left join lateral (
                select j.visible_at from jobs.job j where j.queue = f.name and j.stream_group = held.name and j.state = 'waiting' and j.visible_at >= f.visible_from order by j.visible_at limit 1
            ) w on true
        ) floor
        where sampled.floor_sampled_at is not null and f.remote_app is null and q.name = f.name and q.visible_from < floor.at;
    update jobs.installation set floor_sampled_at = taken, floor_writers = writers;
    return sampled.floor_sampled_at is not null;
end $$;

create or replace function jobs.delete_expired(out deleted_jobs int, out deleted_signals int, out deleted_messages int, out deleted_records int) language plpgsql as $$
begin
    with due as (select j.id from jobs.queue q cross join (values ('done'::jobs.job_state), ('dead')) ended (state) cross join lateral (
                     select j.id from jobs.job j where j.queue = q.name and j.state = ended.state and j.finished_at <= statement_timestamp() - q.retention
                     order by j.finished_at, j.id limit 1000 for update skip locked) j),
         gone as (delete from jobs.job j using due d where j.id = d.id returning 1)
    select count(*) into deleted_jobs from gone;
    delete from jobs.attempt_result r using (select a.job, a.delivery from jobs.attempt_result a where a.recorded_at < statement_timestamp() - jobs.recovery_window()
                                             order by a.recorded_at limit 1000 for update skip locked) due
        where (r.job, r.delivery) = (due.job, due.delivery);
    with due as (select s.queue, s.name from jobs.queue q cross join lateral (
                     select s.queue, s.name from jobs.signal s where s.queue = q.name and s.sent_at < statement_timestamp() - q.retention
                       and not exists (select from jobs.workflow_step o join jobs.job j on j.id = o.job
                                       where o.kind = 'wait' and o.result is null and o.name = s.name and j.queue = s.queue and j.state = 'waiting')
                     order by s.sent_at limit 1000 for update skip locked) s),
         gone as (delete from jobs.signal s using due d where s.queue = d.queue and s.name = d.name returning 1)
    select count(*) into deleted_signals from gone;
    with due as (select o.id from jobs.queue q cross join lateral (
                     select o.id from jobs.outbox o where o.queue = q.name and o.acknowledged_at < statement_timestamp() - jobs.recovery_window()
                     order by o.acknowledged_at limit 1000 for update skip locked) o),
         gone as (delete from jobs.outbox o using due d where o.id = d.id returning o.queue, o.position),
         pruned as (update jobs.queue q set pruned_through = greatest(q.pruned_through, g.position) from (select queue, max(position) as position from gone group by queue) g where q.name = g.queue)
    select count(*) into deleted_messages from gone;
    with oldest as (select h.name, l.position, bool_and(l.sent_at < statement_timestamp() - q.retention) over (partition by h.name order by l.position) as expired
                    from jobs.stream h join jobs.queue q on q.name = h.name cross join lateral (
                        select r.position, r.sent_at from jobs.stream_record r
                        where r.stream = h.name and r.position >= coalesce((select max(p.first_position) from jobs.stream_partition p where p.stream = h.name and p.first_position <= h.next_position), 0)
                        order by r.position limit 1000) l),
         gone as (delete from jobs.stream_record r using oldest o where o.expired and r.stream = o.name and r.position = o.position returning 1)
    select count(*) into deleted_records from gone;
end $$;

create or replace function jobs.maintain() returns interval language plpgsql security definer set search_path = pg_catalog, pg_temp set lock_timeout = '1s' as $$
declare
    idle constant interval := '30 seconds';
    most int;
    advances boolean;
    expired text;
begin
    if not pg_try_advisory_xact_lock(hashtextextended('jobs.maintain', 0)) then
        return idle;
    end if;
    select i.floor_sampled_at is null or i.floor_sampled_at < clock_timestamp() - interval '1 second' and exists (select from jobs.attempt_result r where r.recorded_at > i.floor_sampled_at)
        into advances from jobs.installation i;
    if advances then
        perform jobs.advance_visibility_floor();
    end if;
    select greatest(d.deleted_jobs, d.deleted_signals, d.deleted_messages, d.deleted_records) into most from jobs.delete_expired() d;
    most := greatest(most, (select max(jobs.append_records(h.name)) from jobs.stream h where exists (select from jobs.stream_buffer b where b.stream = h.name)));
    begin
        with sized as (select p.*, h.next_position, h.max_bytes, q.retention, sum(pg_total_relation_size(p.relation)) over (partition by p.stream order by p.first_position desc) as newer_bytes
                       from jobs.stream_partition p join jobs.stream h on h.name = p.stream join jobs.queue q on q.name = p.stream),
             gone as (delete from jobs.stream_partition p using sized z
                      where p.relation = z.relation and z.end_position <= z.next_position
                        and (z.newer_bytes > z.max_bytes
                             or (select r.position from jobs.stream_record r where r.stream = z.stream and r.position >= z.first_position and r.position < z.end_position
                                   and r.sent_at >= statement_timestamp() - z.retention order by r.position desc limit 1) is null)
                      returning p.relation)
        select 'drop table ' || string_agg(g.relation::text, ', ') into expired from gone g;
        if expired is not null then
            execute expired;
        end if;
    exception when lock_not_available then
        null;
    end;
    return case when most >= 1000 then interval '0' when advances then interval '1 second' else idle end;
end $$;
