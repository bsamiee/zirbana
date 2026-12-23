create or replace function jobs.append_records(stream text) returns int language plpgsql as $$
declare
    target jobs.stream;
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    spent bigint := 0;
    taken uuid[] := '{}';
    bound bigint;
    tail bigint;
    horizon bigint;
    part text;
    entry record;
    given int;
begin
    perform jobs.require_local_queue(append_records.stream, true);
    select * into target from jobs.stream h where h.name = append_records.stream for update;
    select coalesce(max(p.end_position), target.next_position),
           coalesce(min(p.end_position) filter (where p.end_position > target.next_position), target.next_position + target.partition_size) + 2 * target.partition_size into tail, horizon
        from jobs.stream_partition p where p.stream = append_records.stream;
    while tail < horizon loop
        bound := tail + target.partition_size;
        part := format('stream_record_%s_%s', target.number, tail);
        execute format('create table jobs.%I (like jobs.stream_record including defaults including constraints)', part);
        execute format('alter table jobs.stream_record attach partition jobs.%I for values from (%L, %s) to (%L, %s)', part, append_records.stream, tail, append_records.stream, bound);
        insert into jobs.stream_partition (stream, first_position, end_position, relation) values (append_records.stream, tail, bound, format('jobs.%I', part)::regclass);
        tail := bound;
    end loop;
    for entry in select i.id, octet_length(i.payload::text)::bigint + octet_length(i.headers::text) + pg_column_size(i.id) + pg_column_size(i.sent_at) as size
                 from jobs.stream_buffer i where i.stream = append_records.stream order by i.sent_at, i.id loop
        exit when cardinality(taken) = tail - target.next_position or (spent > 0 and spent + entry.size > budget);
        taken := taken || entry.id;
        spent := spent + entry.size;
    end loop;
    with gone as (delete from jobs.stream_buffer i where i.id = any(taken) returning i.id, i.sent_at, i.payload, i.headers)
    insert into jobs.stream_record (stream, position, id, sent_at, payload, headers)
        select append_records.stream, target.next_position + row_number() over (order by g.sent_at, g.id) - 1, g.id, g.sent_at, g.payload, g.headers from gone g;
    get diagnostics given = row_count;
    update jobs.stream h set next_position = h.next_position + given where h.name = append_records.stream;
    if given > 0 then
        perform jobs.notify_workers(append_records.stream);
    end if;
    return given;
end $$;

create or replace function jobs.resolve_position(stream text, from_start boolean, at_position bigint) returns bigint language sql stable as $$
    select coalesce(case when resolve_position.at_position is not null then greatest(resolve_position.at_position, 0) end,
                    case when resolve_position.from_start then (select min(l.position) from jobs.stream_record l where l.stream = resolve_position.stream) end, h.next_position)
    from jobs.stream h where h.name = resolve_position.stream
$$;

create or replace function jobs.acquire_group(stream text, group_name text, from_start boolean, lease interval, at_position bigint default null) returns uuid language plpgsql as $$
declare
    taken uuid := uuidv7();
begin
    perform jobs.require_local_queue(acquire_group.stream, true);
    insert into jobs.consumer_group (stream, name, position)
        values (acquire_group.stream, acquire_group.group_name, jobs.resolve_position(acquire_group.stream, acquire_group.from_start, acquire_group.at_position))
        on conflict do nothing;
    update jobs.consumer_group r set token = taken, leased_until = clock_timestamp() + acquire_group.lease
        where r.stream = acquire_group.stream and r.name = acquire_group.group_name and (r.token is null or r.leased_until <= clock_timestamp());
    return case when found then taken end;
end $$;

create or replace function jobs.seek(stream text, group_name text, from_start boolean, at_position bigint) returns boolean language plpgsql as $$
begin
    perform jobs.require_local_queue(seek.stream, true);
    update jobs.consumer_group r set position = jobs.resolve_position(seek.stream, seek.from_start, seek.at_position),
                               delivered_through = null, token = null, leased_until = null, attempt = 0, retry_at = null, retried_delivery = null
        where r.stream = seek.stream and r.name = seek.group_name and (r.leased_until is null or r.leased_until <= clock_timestamp());
    return found;
end $$;

create or replace function jobs.delivery_id(token uuid, "position" bigint, attempt int) returns uuid language sql immutable as $$
    select md5(concat_ws('/', delivery_id.token, delivery_id."position", delivery_id.attempt))::uuid
$$;

create or replace function jobs.lock_group(stream text, group_name text, token uuid) returns jobs.consumer_group language plpgsql as $$
declare
    got jobs.consumer_group;
begin
    select * into got from jobs.consumer_group r where r.stream = lock_group.stream and r.name = lock_group.group_name for update;
    if (found and got.token is not distinct from lock_group.token and got.leased_until > clock_timestamp()) is not true then
        raise exception 'token % of group % no longer holds stream %', lock_group.token, lock_group.group_name, lock_group.stream using errcode = 'JB001';
    end if;
    return got;
end $$;

create or replace function jobs.advance_group(got jobs.consumer_group, "position" bigint, skipped bigint) returns jobs.consumer_group language sql as $$
    update jobs.consumer_group r set position = advance_group."position", attempt = case when advance_group."position" <= coalesce(r.delivered_through, -1) then 1 else 0 end,
                               dropped_records = r.dropped_records + advance_group.skipped, retry_at = null, retried_delivery = null
        where r.stream = (advance_group.got).stream and r.name = (advance_group.got).name
        returning r.*
$$;

create or replace function jobs.commit_through(got jobs.consumer_group, commit_position bigint, commit_delivery uuid) returns jobs.consumer_group language plpgsql as $$
begin
    if commit_through.commit_position is null or commit_through.commit_position <= got.position then
        return got;
    end if;
    if (commit_through.commit_delivery is not distinct from jobs.delivery_id(got.token, commit_through.commit_position - 1, case when commit_through.commit_position - 1 = got.position then got.attempt else 1 end)
        and commit_through.commit_position - 1 <= coalesce(got.delivered_through, -1)) is not true then
        raise exception 'delivery % holds no entry below % of group % on stream %', commit_through.commit_delivery, commit_through.commit_position, got.name, got.stream using errcode = 'JB001';
    end if;
    return jobs.advance_group(got, commit_through.commit_position, 0);
end $$;

create or replace function jobs.fetch_records(stream text, group_name text, token uuid, commit_position bigint, commit_delivery uuid, lease interval, batch_size int)
    returns table ("position" bigint, id uuid, delivery uuid, attempt int, sent_at timestamptz, headers jsonb, payload json) language plpgsql as $$
#variable_conflict use_column
declare
    got jobs.consumer_group := jobs.commit_through(jobs.lock_group(fetch_records.stream, fetch_records.group_name, fetch_records.token), fetch_records.commit_position, fetch_records.commit_delivery);
    low bigint := coalesce((select min(l.position) from jobs.stream_record l where l.stream = fetch_records.stream and l.position >= got.position),
                           (select h.next_position from jobs.stream h where h.name = fetch_records.stream));
    gap bigint := greatest(low - got.position, 0);
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    bound int;
    taken jobs.stream_record[];
begin
    if gap > 0 then
        got := jobs.advance_group(got, got.position + gap, gap);
    end if;
    update jobs.consumer_group r set leased_until = clock_timestamp() + fetch_records.lease where r.stream = fetch_records.stream and r.name = fetch_records.group_name returning * into got;
    if got.retry_at > clock_timestamp() then
        return;
    end if;
    bound := case when got.position <= coalesce(got.delivered_through, -1) then 1 else fetch_records.batch_size end;
    select coalesce(array_agg(w.entry order by (w.entry).position), '{}') into taken
        from (select l as entry, sum(octet_length(l.payload::text)::bigint + octet_length(l.headers::text)
              + 2 * octet_length(l.id::text) + pg_column_size(l.position) + pg_column_size(l.sent_at) + pg_column_size(got.attempt)) over (order by l.position) as spent
              from jobs.stream_record l where l.stream = fetch_records.stream and l.position >= got.position order by l.position limit bound) w
        where w.spent <= budget or (w.entry).position = got.position;
    if cardinality(taken) > 0 and taken[1].position = got.position then
        update jobs.consumer_group r set attempt = r.attempt + 1 where r.stream = fetch_records.stream and r.name = fetch_records.group_name returning * into got;
    end if;
    update jobs.consumer_group r set delivered_through = greatest(coalesce(r.delivered_through, -1), coalesce(taken[cardinality(taken)].position, -1)),
                              retry_at = null
        where r.stream = fetch_records.stream and r.name = fetch_records.group_name;
    return query
    select t.position, md5(t.id::text || '/' || fetch_records.group_name)::uuid,
           jobs.delivery_id(got.token, t.position, case when t.position = got.position then got.attempt else 1 end),
           case when t.position = got.position then got.attempt else 1 end, t.sent_at, t.headers::jsonb, t.payload
    from unnest(taken) t order by t.position;
end $$;

create or replace function jobs.renew_group(stream text, group_name text, token uuid, lease interval, commit_position bigint, commit_delivery uuid) returns jobs.lease_status language plpgsql as $$
declare
    got jobs.consumer_group;
begin
    got := jobs.commit_through(jobs.lock_group(renew_group.stream, renew_group.group_name, renew_group.token), renew_group.commit_position, renew_group.commit_delivery);
    update jobs.consumer_group r set token = case when renew_group.lease > '0' then r.token end, leased_until = case when renew_group.lease > '0' then clock_timestamp() + renew_group.lease end
        where r.stream = renew_group.stream and r.name = renew_group.group_name;
    return 'applied';
exception when sqlstate 'JB001' then
    return 'lost';
end $$;

create or replace function jobs.settle_record(stream text, group_name text, token uuid, commit_position bigint, commit_delivery uuid, "position" bigint, delivery uuid, disposition text, delay interval) returns jobs.lease_status
    language plpgsql as $$
declare
    subject uuid := md5(jsonb_build_array(settle_record.stream, settle_record.group_name, settle_record."position")::text)::uuid;
    receipt jobs.attempt_result;
    got jobs.consumer_group;
    logged jobs.stream_record;
begin
    perform from jobs.consumer_group r where r.stream = settle_record.stream and r.name = settle_record.group_name for update;
    select * into receipt from jobs.attempt_result s where s.job = subject and s.delivery = settle_record.delivery;
    if found then
        return case when (receipt.disposition, receipt.delay) is not distinct from (settle_record.disposition, settle_record.delay) then 'applied' else 'lost' end;
    end if;
    got := jobs.commit_through(jobs.lock_group(settle_record.stream, settle_record.group_name, settle_record.token), settle_record.commit_position, settle_record.commit_delivery);
    if (got.position = settle_record."position" and got.position <= got.delivered_through
        and settle_record.delivery = jobs.delivery_id(got.token, got.position, got.attempt)) is not true then
        raise exception 'delivery % holds no entry % of group % on stream %', settle_record.delivery, settle_record."position", settle_record.group_name, settle_record.stream using errcode = 'JB001';
    end if;
    case settle_record.disposition
        when 'done' then perform jobs.advance_group(got, got.position + 1, 0);
        when 'retry' then
            update jobs.consumer_group r set retry_at = clock_timestamp() + settle_record.delay, retried_delivery = settle_record.delivery
                where r.stream = settle_record.stream and r.name = settle_record.group_name;
        else
            select * into logged from jobs.stream_record l where l.stream = settle_record.stream and l.position = settle_record."position";
            if found then
                insert into jobs.job (id, queue, message, headers, state, attempt, visible_at, enqueued_at, finished_at, dead_cause, stream_group, stream_position)
                    values (md5(logged.id::text || '/' || settle_record.group_name)::uuid, settle_record.stream, logged.payload, logged.headers,
                            'dead', got.attempt, jobs.visible_after(null), logged.sent_at, clock_timestamp(), settle_record.disposition::jobs.dead_letter_cause,
                            settle_record.group_name, settle_record."position")
                    on conflict do nothing;
            end if;
            perform jobs.advance_group(got, got.position + 1, case when logged.id is null then 1 else 0 end);
    end case;
    insert into jobs.attempt_result (job, delivery, disposition, delay) values (subject, settle_record.delivery, settle_record.disposition, settle_record.delay);
    return 'applied';
exception when sqlstate 'JB001' then
    return 'lost';
end $$;
