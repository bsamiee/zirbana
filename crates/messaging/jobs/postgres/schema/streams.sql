create or replace function zirbana.partition_high(relation regclass) returns bigint language sql stable as $$
    select substring(pg_get_expr(c.relpartbound, c.oid) from ', ['']?([0-9]+)['']?[)]$')::bigint
    from pg_class c where c.oid = partition_high.relation
$$;

create or replace function zirbana.append(stream text) returns int language plpgsql as $$
declare
    head zirbana.head;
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
    perform zirbana.here(append.stream, true);
    select * into head from zirbana.head h where h.stream = append.stream for update;
    select coalesce(max(p.high), head.next),
           coalesce(min(p.high) filter (where p.high > head.next), head.next + head.width) + 2 * head.width into tail, horizon
        from zirbana.partition p where p.stream = append.stream;
    while tail < horizon loop
        bound := tail + head.width;
        part := format('log_%s_%s_range', head.number, tail);
        execute format('create table zirbana.%I (like zirbana.log including defaults including constraints)', part);
        execute format('alter table zirbana.log attach partition zirbana.%I for values from (%L, %s) to (%L, %s)', part, append.stream, tail, append.stream, bound);
        insert into zirbana.partition (stream, low, high, relation) values (append.stream, tail, bound, format('zirbana.%I', part)::regclass);
        tail := bound;
    end loop;
    for entry in select i.id, octet_length(i.payload::text)::bigint + octet_length(i.headers::text) + pg_column_size(i.id) + pg_column_size(i.at) as size
                 from zirbana.intake i where i.stream = append.stream order by i.at, i.id loop
        exit when cardinality(taken) = tail - head.next or (spent > 0 and spent + entry.size > budget);
        taken := taken || entry.id;
        spent := spent + entry.size;
    end loop;
    with gone as (delete from zirbana.intake i where i.id = any(taken) returning i.id, i.at, i.payload, i.headers)
    insert into zirbana.log (stream, position, id, at, payload, headers)
        select append.stream, head.next + row_number() over (order by g.at, g.id) - 1, g.id, g.at, g.payload, g.headers from gone g;
    get diagnostics given = row_count;
    update zirbana.head h set next = h.next + given where h.stream = append.stream;
    if given > 0 then
        perform zirbana.notify();
    end if;
    return given;
end $$;

create or replace function zirbana.position(stream text, from_start boolean, at_position bigint) returns bigint language sql stable as $$
    select coalesce(case when position.at_position is not null then greatest(position.at_position, 0) end,
                    case when position.from_start then (select min(l.position) from zirbana.log l where l.stream = position.stream) end, h.next)
    from zirbana.head h where h.stream = position.stream
$$;

create or replace function zirbana.claim(stream text, "group" text, from_start boolean, lease interval, at_position bigint default null) returns uuid language plpgsql as $$
declare
    taken uuid := uuidv7();
begin
    perform zirbana.here(claim.stream, true);
    insert into zirbana.reader (stream, "group", position)
        values (claim.stream, claim."group", zirbana.position(claim.stream, claim.from_start, claim.at_position))
        on conflict do nothing;
    update zirbana.reader r set token = taken, until = clock_timestamp() + claim.lease
        where r.stream = claim.stream and r."group" = claim."group" and (r.token is null or r.until <= clock_timestamp());
    return case when found then taken end;
end $$;

create or replace function zirbana.seek(stream text, "group" text, from_start boolean, at_position bigint) returns boolean language plpgsql as $$
begin
    perform zirbana.here(seek.stream, true);
    update zirbana.reader r set position = zirbana.position(seek.stream, seek.from_start, seek.at_position),
                               reach = null, token = null, until = null, attempt = 0, retry_at = null, retried = null
        where r.stream = seek.stream and r."group" = seek."group" and (r.until is null or r.until <= clock_timestamp());
    return found;
end $$;

create or replace function zirbana.delivery(token uuid, "position" bigint, attempt int) returns uuid language sql immutable as $$
    select md5(concat_ws('/', delivery.token, delivery."position", delivery.attempt))::uuid
$$;

create or replace function zirbana.held(stream text, "group" text, token uuid) returns zirbana.reader language plpgsql as $$
declare
    got zirbana.reader;
begin
    select * into got from zirbana.reader r where r.stream = held.stream and r."group" = held."group" for update;
    if (found and got.token is not distinct from held.token and got.until > clock_timestamp()) is not true then
        raise exception 'token % of group % no longer holds stream %', held.token, held."group", held.stream using errcode = 'ZW001';
    end if;
    return got;
end $$;

create or replace function zirbana.advance(got zirbana.reader, "position" bigint, skipped bigint) returns zirbana.reader language sql as $$
    update zirbana.reader r set position = advance."position", attempt = case when advance."position" <= coalesce(r.reach, -1) then 1 else 0 end,
                               dropped = r.dropped + advance.skipped, retry_at = null, retried = null
        where r.stream = (advance.got).stream and r."group" = (advance.got)."group"
        returning r.*
$$;

create or replace function zirbana.completed(got zirbana.reader, want bigint, done uuid) returns zirbana.reader language plpgsql as $$
begin
    if completed.want is null or completed.want <= got.position then
        return got;
    end if;
    if (completed.done is not distinct from zirbana.delivery(got.token, completed.want - 1, case when completed.want - 1 = got.position then got.attempt else 1 end)
        and completed.want - 1 <= coalesce(got.reach, -1)) is not true then
        raise exception 'delivery % holds no entry below % of group % on stream %', completed.done, completed.want, got."group", got.stream using errcode = 'ZW001';
    end if;
    return zirbana.advance(got, completed.want, 0);
end $$;

create or replace function zirbana.hand(stream text, "group" text, token uuid, want bigint, done uuid, "from" bigint, lease interval, size int)
    returns table ("position" bigint, id uuid, delivery uuid, attempt int, at timestamptz, headers jsonb, payload json) language plpgsql as $$
#variable_conflict use_column
declare
    got zirbana.reader := zirbana.completed(zirbana.held(hand.stream, hand."group", hand.token), hand.want, hand.done);
    low bigint := coalesce((select min(l.position) from zirbana.log l where l.stream = hand.stream and l.position >= got.position),
                           (select h.next from zirbana.head h where h.stream = hand.stream));
    gap bigint := greatest(low - got.position, 0);
    budget bigint := pg_size_bytes(current_setting('work_mem'));
    start bigint;
    bound int;
    taken zirbana.log[];
begin
    if gap > 0 then
        got := zirbana.advance(got, got.position + gap, gap);
    end if;
    update zirbana.reader r set until = clock_timestamp() + hand.lease where r.stream = hand.stream and r."group" = hand."group" returning * into got;
    if got.retry_at > clock_timestamp() then
        return;
    end if;
    start := greatest(coalesce(hand."from", got.position), got.position);
    bound := case when start <= coalesce(got.reach, -1) then 1 else hand.size end;
    select coalesce(array_agg(w.entry order by (w.entry).position), '{}') into taken
        from (select l as entry, sum(octet_length(l.payload::text)::bigint + octet_length(l.headers::text)
              + 2 * octet_length(l.id::text) + pg_column_size(l.position) + pg_column_size(l.at) + pg_column_size(got.attempt)) over (order by l.position) as spent
              from zirbana.log l where l.stream = hand.stream and l.position >= start order by l.position limit bound) w
        where w.spent <= budget or (w.entry).position = start;
    if cardinality(taken) > 0 and taken[1].position = got.position then
        update zirbana.reader r set attempt = r.attempt + 1 where r.stream = hand.stream and r."group" = hand."group" returning * into got;
    end if;
    update zirbana.reader r set reach = greatest(coalesce(r.reach, -1), coalesce(taken[cardinality(taken)].position, -1)),
                              retry_at = null
        where r.stream = hand.stream and r."group" = hand."group";
    return query
    select t.position, md5(t.id::text || '/' || hand."group")::uuid,
           zirbana.delivery(got.token, t.position, case when t.position = got.position then got.attempt else 1 end),
           case when t.position = got.position then got.attempt else 1 end, t.at, t.headers::jsonb, t.payload
    from unnest(taken) t order by t.position;
end $$;

create or replace function zirbana.renew(stream text, "group" text, token uuid, lease interval, want bigint, done uuid) returns zirbana.status language plpgsql as $$
declare
    got zirbana.reader;
begin
    got := zirbana.completed(zirbana.held(renew.stream, renew."group", renew.token), renew.want, renew.done);
    update zirbana.reader r set token = case when renew.lease > '0' then r.token end, until = case when renew.lease > '0' then clock_timestamp() + renew.lease end
        where r.stream = renew.stream and r."group" = renew."group";
    return 'applied';
exception when sqlstate 'ZW001' then
    return 'lost';
end $$;

create or replace function zirbana.settle_entry(stream text, "group" text, token uuid, want bigint, done uuid, "position" bigint, delivery uuid, next text, delay interval) returns zirbana.status
    language plpgsql as $$
declare
    subject uuid := md5(jsonb_build_array(settle_entry.stream, settle_entry."group", settle_entry."position")::text)::uuid;
    receipt zirbana.settlement;
    got zirbana.reader;
    logged zirbana.log;
begin
    perform from zirbana.reader r where r.stream = settle_entry.stream and r."group" = settle_entry."group" for update;
    select * into receipt from zirbana.settlement s where s.job = subject and s.delivery = settle_entry.delivery;
    if found then
        return case when (receipt.next, receipt.delay) is not distinct from (settle_entry.next, settle_entry.delay) then 'applied' else 'lost' end;
    end if;
    got := zirbana.completed(zirbana.held(settle_entry.stream, settle_entry."group", settle_entry.token), settle_entry.want, settle_entry.done);
    if (got.position = settle_entry."position" and got.position <= got.reach
        and settle_entry.delivery = zirbana.delivery(got.token, got.position, got.attempt)) is not true then
        raise exception 'delivery % holds no entry % of group % on stream %', settle_entry.delivery, settle_entry."position", settle_entry."group", settle_entry.stream using errcode = 'ZW001';
    end if;
    case settle_entry.next
        when 'done' then perform zirbana.advance(got, got.position + 1, 0);
        when 'retry' then
            update zirbana.reader r set retry_at = clock_timestamp() + settle_entry.delay, retried = settle_entry.delivery
                where r.stream = settle_entry.stream and r."group" = settle_entry."group";
        else
            select * into logged from zirbana.log l where l.stream = settle_entry.stream and l.position = settle_entry."position";
            if found then
                insert into zirbana.job (id, queue, message, headers, state, attempt, visible_at, enqueued_at, finished_at, dead_cause, stream_group, stream_position)
                    values (md5(logged.id::text || '/' || settle_entry."group")::uuid, settle_entry.stream, logged.payload, logged.headers,
                            'dead', got.attempt, zirbana.visible(null), logged.at, clock_timestamp(), settle_entry.next::zirbana.cause,
                            settle_entry."group", settle_entry."position")
                    on conflict do nothing;
            end if;
            perform zirbana.advance(got, got.position + 1, case when logged.id is null then 1 else 0 end);
    end case;
    insert into zirbana.settlement (job, delivery, next, delay) values (subject, settle_entry.delivery, settle_entry.next, settle_entry.delay);
    return 'applied';
exception when sqlstate 'ZW001' then
    return 'lost';
end $$;

create or replace function zirbana.park(stream text, "group" text, token uuid, want bigint, done uuid, "position" bigint, delivery uuid, cause zirbana.cause) returns zirbana.status language sql as $$
    select zirbana.settle_entry(park.stream, park."group", park.token, park.want, park.done, park."position", park.delivery, park.cause::text, null)
$$;
