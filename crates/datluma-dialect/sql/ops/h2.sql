-- H2 2.x ops queries (INFORMATION_SCHEMA.SESSIONS, SETTINGS, QUERY_STATISTICS). Users without the ADMIN right only see
-- their own session. Ending a session: CALL ABORT_SESSION(id) — needs ADMIN. Slow SQL is empty until someone runs
-- SET QUERY_STATISTICS TRUE (H2 keeps the statistics in memory only).

-- [sessions]
-- name.zh-CN: 会话列表
-- name.en: Sessions
-- category: session
SELECT s.SESSION_ID AS "session_id", s.USER_NAME AS "username", s.CLIENT_ADDR AS "host",
       s.CLIENT_INFO AS "program", s.SESSION_START AS "connected_at", s.ISOLATION_LEVEL AS "isolation",
       s.SESSION_STATE AS "state", s.CONTAINS_UNCOMMITTED AS "uncommitted",
       'CALL ABORT_SESSION(' || s.SESSION_ID || ')' AS "kill_sql"
FROM INFORMATION_SCHEMA.SESSIONS s
WHERE s.SESSION_ID <> SESSION_ID()
ORDER BY s.SESSION_START

-- [running]
-- name.zh-CN: 正在执行的语句
-- name.en: Running Statements
-- category: session
SELECT s.SESSION_ID AS "session_id", s.USER_NAME AS "username", s.CLIENT_ADDR AS "host",
       DATEDIFF(SECOND, s.EXECUTING_STATEMENT_START, CURRENT_TIMESTAMP) AS "seconds",
       s.SESSION_STATE AS "state", SUBSTRING(s.EXECUTING_STATEMENT, 1, 500) AS "current_sql",
       'CALL ABORT_SESSION(' || s.SESSION_ID || ')' AS "kill_sql"
FROM INFORMATION_SCHEMA.SESSIONS s
WHERE s.SESSION_ID <> SESSION_ID()
  AND s.EXECUTING_STATEMENT IS NOT NULL
ORDER BY s.EXECUTING_STATEMENT_START

-- [locks]
-- name.zh-CN: 锁等待
-- name.en: Lock Waits
-- category: lock
SELECT w.SESSION_ID AS "waiting_session", SUBSTRING(w.EXECUTING_STATEMENT, 1, 200) AS "waiting_sql",
       w.BLOCKER_ID AS "blocking_session", SUBSTRING(b.EXECUTING_STATEMENT, 1, 200) AS "blocking_sql",
       DATEDIFF(SECOND, w.EXECUTING_STATEMENT_START, CURRENT_TIMESTAMP) AS "wait_seconds",
       'CALL ABORT_SESSION(' || w.BLOCKER_ID || ')' AS "kill_sql"
FROM INFORMATION_SCHEMA.SESSIONS w
LEFT JOIN INFORMATION_SCHEMA.SESSIONS b ON b.SESSION_ID = w.BLOCKER_ID
WHERE w.BLOCKER_ID IS NOT NULL
ORDER BY w.EXECUTING_STATEMENT_START

-- [storage]
-- name.zh-CN: 数据库文件
-- name.en: Database File
-- category: storage
SELECT s.SETTING_NAME AS "item", s.SETTING_VALUE AS "value"
FROM INFORMATION_SCHEMA.SETTINGS s
WHERE s.SETTING_NAME IN ('info.FILE_SIZE', 'info.PAGE_SIZE', 'info.PAGE_COUNT', 'info.PAGE_COUNT_LIVE',
                         'info.FILL_RATE', 'info.CHUNKS_FILL_RATE', 'info.CHUNK_COUNT', 'info.CACHE_MAX_SIZE',
                         'info.CACHE_SIZE', 'info.CACHE_HIT_RATIO')
ORDER BY s.SETTING_NAME

-- [largest_tables]
-- name.zh-CN: 占用最大的表
-- name.en: Largest Tables
-- category: storage
SELECT t.TABLE_SCHEMA AS "owner", t.TABLE_NAME AS "table_name", t.ROW_COUNT_ESTIMATE AS "row_count",
       CAST(DISK_SPACE_USED(QUOTE_IDENT(t.TABLE_SCHEMA) || '.' || QUOTE_IDENT(t.TABLE_NAME)) / 1048576.0
            AS NUMERIC(20, 2)) AS "total_mb"
FROM INFORMATION_SCHEMA.TABLES t
WHERE t.TABLE_TYPE = 'BASE TABLE'
  AND t.TABLE_SCHEMA <> 'INFORMATION_SCHEMA'
ORDER BY 4 DESC, 3 DESC
FETCH FIRST 20 ROWS ONLY

-- [slow_sql]
-- name.zh-CN: 慢 SQL
-- name.en: Slow SQL
-- category: sql
SELECT SUBSTRING(q.SQL_STATEMENT, 1, 300) AS "sql_text", q.EXECUTION_COUNT AS "executions",
       CAST(q.AVERAGE_EXECUTION_TIME AS NUMERIC(20, 2)) AS "avg_ms",
       CAST(q.CUMULATIVE_EXECUTION_TIME AS NUMERIC(20, 2)) AS "total_ms",
       CAST(q.MAX_EXECUTION_TIME AS NUMERIC(20, 2)) AS "max_ms", q.CUMULATIVE_ROW_COUNT AS "rows"
FROM INFORMATION_SCHEMA.QUERY_STATISTICS q
ORDER BY q.AVERAGE_EXECUTION_TIME DESC
FETCH FIRST 20 ROWS ONLY
