-- IBM Db2 LUW ops queries. They read the MON_GET_* table functions and SYSIBMADM views: users need the
-- SYSMON authority (or EXECUTE on these functions), otherwise the database's own error is shown.
-- Ending a session: CALL SYSPROC.ADMIN_CMD('FORCE APPLICATION (handle)') — needs SYSADM, SYSCTRL or SYSMAINT.

-- [sessions]
-- name.zh-CN: 会话列表
-- name.en: Sessions
-- category: session
SELECT c.APPLICATION_HANDLE AS "handle", c.SESSION_AUTH_ID AS "username", c.CLIENT_HOSTNAME AS "host",
       c.APPLICATION_NAME AS "program", c.CONNECTION_START_TIME AS "connected_at",
       c.NUM_LOCKS_HELD AS "locks_held", c.ROWS_READ AS "rows_read",
       'CALL SYSPROC.ADMIN_CMD(''FORCE APPLICATION (' || VARCHAR(c.APPLICATION_HANDLE) || ')'')' AS "kill_sql"
FROM TABLE(MON_GET_CONNECTION(CAST(NULL AS BIGINT), -2)) c
WHERE c.APPLICATION_HANDLE <> MON_GET_APPLICATION_HANDLE()
ORDER BY c.CONNECTION_START_TIME

-- [running]
-- name.zh-CN: 正在执行的语句
-- name.en: Running Statements
-- category: session
SELECT a.APPLICATION_HANDLE AS "handle", c.SESSION_AUTH_ID AS "username", c.CLIENT_HOSTNAME AS "host",
       TIMESTAMPDIFF(2, CHAR(CURRENT TIMESTAMP - a.LOCAL_START_TIME)) AS "seconds",
       a.ACTIVITY_STATE AS "state", SUBSTR(a.STMT_TEXT, 1, 500) AS "current_sql",
       'CALL SYSPROC.ADMIN_CMD(''FORCE APPLICATION (' || VARCHAR(a.APPLICATION_HANDLE) || ')'')' AS "kill_sql"
FROM TABLE(MON_GET_ACTIVITY(CAST(NULL AS BIGINT), -2)) a
LEFT JOIN TABLE(MON_GET_CONNECTION(CAST(NULL AS BIGINT), -2)) c
       ON c.APPLICATION_HANDLE = a.APPLICATION_HANDLE AND c.MEMBER = a.MEMBER
WHERE a.APPLICATION_HANDLE <> MON_GET_APPLICATION_HANDLE()
ORDER BY a.LOCAL_START_TIME

-- [locks]
-- name.zh-CN: 锁等待
-- name.en: Lock Waits
-- category: lock
SELECT w.REQ_APPLICATION_HANDLE AS "waiting_handle", SUBSTR(w.REQ_STMT_TEXT, 1, 200) AS "waiting_sql",
       w.HLD_APPLICATION_HANDLE AS "blocking_handle", SUBSTR(w.HLD_CURRENT_STMT_TEXT, 1, 200) AS "blocking_sql",
       TRIM(w.TABSCHEMA) || '.' || w.TABNAME AS "locked_object", w.LOCK_MODE AS "lock_mode",
       w.LOCK_WAIT_ELAPSED_TIME AS "wait_seconds",
       'CALL SYSPROC.ADMIN_CMD(''FORCE APPLICATION (' || VARCHAR(w.HLD_APPLICATION_HANDLE) || ')'')' AS "kill_sql"
FROM SYSIBMADM.MON_LOCKWAITS w
ORDER BY w.LOCK_WAIT_ELAPSED_TIME DESC

-- [storage]
-- name.zh-CN: 表空间使用
-- name.en: Tablespace Usage
-- category: storage
SELECT t.TBSP_NAME AS "tablespace", t.TBSP_TYPE AS "type",
       DECIMAL(t.TBSP_TOTAL_SIZE_KB / 1024.0, 31, 2) AS "total_mb",
       DECIMAL(t.TBSP_USED_SIZE_KB / 1024.0, 31, 2) AS "used_mb",
       t.TBSP_UTILIZATION_PERCENT AS "used_pct",
       CASE WHEN t.TBSP_MAX_SIZE > 0 THEN DECIMAL(t.TBSP_MAX_SIZE / 1048576.0, 31, 2) END AS "max_mb"
FROM SYSIBMADM.TBSP_UTILIZATION t
ORDER BY t.TBSP_UTILIZATION_PERCENT DESC

-- [largest_tables]
-- name.zh-CN: 占用最大的表
-- name.en: Largest Tables
-- category: storage
SELECT TRIM(i.TABSCHEMA) AS "owner", i.TABNAME AS "table_name",
       DECIMAL((i.DATA_OBJECT_P_SIZE + i.LONG_OBJECT_P_SIZE + i.LOB_OBJECT_P_SIZE + i.XML_OBJECT_P_SIZE) / 1024.0, 31, 2) AS "data_mb",
       DECIMAL(i.INDEX_OBJECT_P_SIZE / 1024.0, 31, 2) AS "index_mb",
       DECIMAL((i.DATA_OBJECT_P_SIZE + i.LONG_OBJECT_P_SIZE + i.LOB_OBJECT_P_SIZE + i.XML_OBJECT_P_SIZE
                + i.INDEX_OBJECT_P_SIZE) / 1024.0, 31, 2) AS "total_mb"
FROM SYSIBMADM.ADMINTABINFO i
WHERE i.TABSCHEMA NOT LIKE 'SYS%'
ORDER BY 5 DESC
FETCH FIRST 20 ROWS ONLY

-- [slow_sql]
-- name.zh-CN: 慢 SQL
-- name.en: Slow SQL
-- category: sql
SELECT SUBSTR(s.STMT_TEXT, 1, 300) AS "sql_text", s.NUM_EXECUTIONS AS "executions",
       DECIMAL(s.STMT_EXEC_TIME * 1.0 / s.NUM_EXECUTIONS, 31, 2) AS "avg_ms",
       s.STMT_EXEC_TIME AS "total_ms", s.ROWS_READ AS "rows_read", s.LAST_METRICS_UPDATE AS "last_seen"
FROM TABLE(MON_GET_PKG_CACHE_STMT(NULL, NULL, NULL, -2)) s
WHERE s.NUM_EXECUTIONS > 0
ORDER BY s.STMT_EXEC_TIME * 1.0 / s.NUM_EXECUTIONS DESC
FETCH FIRST 20 ROWS ONLY
