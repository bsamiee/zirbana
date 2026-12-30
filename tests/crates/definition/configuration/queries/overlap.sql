SELECT
    $1::bigint [] AS grid,
    $2::timestamptz AS at,
    $3 && ARRAY[3] AS has_three,
    round($4::numeric) AS rounded,
    $5::int8range AS span
