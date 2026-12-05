-- PostgreSQL ops queries (M1c3). Also used by KingbaseES, GaussDB and HighGo; openGauss overrides what it
-- names differently (opengauss.sql). A database that still lacks a view shows its own error.
-- slow_sql needs the pg_stat_statements extension. Its time columns were renamed in PostgreSQL 13
-- (mean_time → mean_exec_time …), so they are read by name from to_jsonb(s), which works on both.
-- 拼字符串写 OPERATOR(pg_catalog.||)：人大金仓的 MySQL 模式把 || 当逻辑或，SQL Server 模式没有这个运算符。

-- [sessions]
-- name.zh-CN: 会话列表
-- name.en: Sessions
-- category: session
SELECT a.pid, a.usename AS user, a.client_addr::text AS host, a.datname AS db,
       a.application_name AS application, a.state,
       pg_catalog.round(EXTRACT(EPOCH FROM pg_catalog.now() - a.query_start)) AS seconds,
       LEFT(a.query, 200) AS current_sql,
       'SELECT pg_terminate_backend(' OPERATOR(pg_catalog.||) a.pid OPERATOR(pg_catalog.||) ')' AS kill_sql
FROM pg_stat_activity a
WHERE a.backend_type = 'client backend'
ORDER BY a.query_start NULLS LAST

-- [running]
-- name.zh-CN: 正在执行的语句
-- name.en: Running Statements
-- category: session
SELECT a.pid, a.usename AS user, a.client_addr::text AS host, a.datname AS db,
       pg_catalog.round(EXTRACT(EPOCH FROM pg_catalog.now() - a.query_start)) AS seconds,
       a.wait_event_type, a.wait_event, LEFT(a.query, 500) AS current_sql,
       'SELECT pg_terminate_backend(' OPERATOR(pg_catalog.||) a.pid OPERATOR(pg_catalog.||) ')' AS kill_sql
FROM pg_stat_activity a
WHERE a.backend_type = 'client backend' AND a.state = 'active' AND a.pid <> pg_backend_pid()
ORDER BY a.query_start

-- [locks]
-- name.zh-CN: 锁等待
-- name.en: Lock Waits
-- category: lock
SELECT w.pid AS waiting_pid, LEFT(w.query, 200) AS waiting_sql,
       b.pid AS blocking_pid, LEFT(b.query, 200) AS blocking_sql,
       pg_catalog.round(EXTRACT(EPOCH FROM pg_catalog.now() - w.query_start)) AS wait_seconds,
       'SELECT pg_terminate_backend(' OPERATOR(pg_catalog.||) b.pid OPERATOR(pg_catalog.||) ')' AS kill_sql
FROM pg_stat_activity w
CROSS JOIN LATERAL unnest(pg_blocking_pids(w.pid)) AS bp(pid)
JOIN pg_stat_activity b ON b.pid = bp.pid
ORDER BY wait_seconds DESC

-- [storage]
-- name.zh-CN: 各库大小
-- name.en: Database Sizes
-- category: storage
SELECT d.datname AS db, pg_size_pretty(pg_database_size(d.datname)) AS size,
       pg_catalog.round(pg_database_size(d.datname) / 1048576.0, 2) AS size_mb
FROM pg_database d
WHERE NOT d.datistemplate AND has_database_privilege(d.datname, 'CONNECT')
ORDER BY pg_database_size(d.datname) DESC

-- [largest_tables]
-- name.zh-CN: 占用最大的表
-- name.en: Largest Tables
-- category: storage
SELECT n.nspname AS schema, c.relname AS table_name, c.reltuples::pg_catalog.int8 AS est_rows,
       pg_catalog.round(pg_table_size(c.oid) / 1048576.0, 2) AS data_mb,
       pg_catalog.round(pg_indexes_size(c.oid) / 1048576.0, 2) AS index_mb,
       pg_catalog.round(pg_total_relation_size(c.oid) / 1048576.0, 2) AS total_mb
FROM pg_class c
JOIN pg_namespace n ON n.oid = c.relnamespace
WHERE c.relkind IN ('r', 'p', 'm')
  AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg_toast%'
ORDER BY pg_total_relation_size(c.oid) DESC
LIMIT 20

-- [slow_sql]
-- name.zh-CN: 慢 SQL
-- name.en: Slow SQL
-- category: sql
SELECT LEFT(s.query, 300) AS sql_text, s.calls AS executions,
       pg_catalog.round(t.mean_ms, 2) AS avg_ms, pg_catalog.round(t.max_ms, 2) AS max_ms, pg_catalog.round(t.total_ms, 2) AS total_ms,
       s.rows
FROM pg_stat_statements s
CROSS JOIN LATERAL (SELECT pg_catalog.to_jsonb(s) AS j) x
CROSS JOIN LATERAL (
  SELECT COALESCE(pg_catalog.jsonb_extract_path_text(x.j, 'mean_exec_time'),
                  pg_catalog.jsonb_extract_path_text(x.j, 'mean_time'))::pg_catalog.numeric AS mean_ms,
         COALESCE(pg_catalog.jsonb_extract_path_text(x.j, 'max_exec_time'),
                  pg_catalog.jsonb_extract_path_text(x.j, 'max_time'))::pg_catalog.numeric AS max_ms,
         COALESCE(pg_catalog.jsonb_extract_path_text(x.j, 'total_exec_time'),
                  pg_catalog.jsonb_extract_path_text(x.j, 'total_time'))::pg_catalog.numeric AS total_ms
) t
ORDER BY t.mean_ms DESC
LIMIT 20
