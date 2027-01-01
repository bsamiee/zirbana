-- --- [TYPES] ---------------------------------------------------------------------------

create table if not exists retention (
    subject text primary key,
    age integer not null,
    bytes integer,
    backlog integer,
    used integer not null default 0
) strict, without rowid;

create table if not exists checkpoint (
    source text primary key,
    position any not null
) strict, without rowid;
