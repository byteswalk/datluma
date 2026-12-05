-- TiDB：没有 mysql.procs_priv。全局权限取 information_schema；库、表、列级取 mysql 系统表——
-- 7.5 的 SCHEMA_PRIVILEGES、TABLE_PRIVILEGES、COLUMN_PRIVILEGES 是空的（8.5 有数据），系统表各版本都有。

-- [caps]

-- [grants_of]
SELECT p.GRANTEE AS grantee, 'global' AS grant_scope, NULL AS db_name, NULL AS schema_name, NULL AS object_kind,
       NULL AS object_name, NULL AS column_name, p.PRIVILEGE_TYPE AS privilege, 'grant' AS effect,
       p.IS_GRANTABLE AS grantable, NULL AS grantor
FROM information_schema.USER_PRIVILEGES p
WHERE p.GRANTEE = {{ bind("name") }} AND p.PRIVILEGE_TYPE <> 'USAGE'
UNION ALL
SELECT CONCAT('''', d.User, '''@''', d.Host, ''''), 'schema', NULL, d.Db, NULL, NULL, NULL, k.p, 'grant',
       CASE WHEN d.Grant_priv = 'Y' THEN 'YES' ELSE 'NO' END, NULL
FROM mysql.db d
JOIN (SELECT 'SELECT' AS p UNION ALL SELECT 'INSERT' AS p UNION ALL SELECT 'UPDATE' AS p UNION ALL SELECT 'DELETE' AS p UNION ALL SELECT 'CREATE' AS p UNION ALL SELECT 'DROP' AS p UNION ALL SELECT 'REFERENCES' AS p UNION ALL SELECT 'INDEX' AS p UNION ALL SELECT 'ALTER' AS p UNION ALL SELECT 'CREATE TEMPORARY TABLES' AS p UNION ALL SELECT 'LOCK TABLES' AS p UNION ALL SELECT 'CREATE VIEW' AS p UNION ALL SELECT 'SHOW VIEW' AS p UNION ALL SELECT 'CREATE ROUTINE' AS p UNION ALL SELECT 'ALTER ROUTINE' AS p UNION ALL SELECT 'EXECUTE' AS p UNION ALL SELECT 'EVENT' AS p UNION ALL SELECT 'TRIGGER' AS p) k ON CASE k.p WHEN 'SELECT' THEN d.Select_priv WHEN 'INSERT' THEN d.Insert_priv WHEN 'UPDATE' THEN d.Update_priv WHEN 'DELETE' THEN d.Delete_priv WHEN 'CREATE' THEN d.Create_priv WHEN 'DROP' THEN d.Drop_priv WHEN 'REFERENCES' THEN d.References_priv WHEN 'INDEX' THEN d.Index_priv WHEN 'ALTER' THEN d.Alter_priv WHEN 'CREATE TEMPORARY TABLES' THEN d.Create_tmp_table_priv WHEN 'LOCK TABLES' THEN d.Lock_tables_priv WHEN 'CREATE VIEW' THEN d.Create_view_priv WHEN 'SHOW VIEW' THEN d.Show_view_priv WHEN 'CREATE ROUTINE' THEN d.Create_routine_priv WHEN 'ALTER ROUTINE' THEN d.Alter_routine_priv WHEN 'EXECUTE' THEN d.Execute_priv WHEN 'EVENT' THEN d.Event_priv WHEN 'TRIGGER' THEN d.Trigger_priv END = 'Y'
WHERE CONCAT('''', d.User, '''@''', d.Host, '''') = {{ bind("name") }}
UNION ALL
SELECT CONCAT('''', t.User, '''@''', t.Host, ''''), 'object', NULL, t.Db, 'table', t.Table_name, NULL, UPPER(k.p), 'grant',
       CASE WHEN FIND_IN_SET('grant', LOWER(t.Table_priv)) > 0 THEN 'YES' ELSE 'NO' END, NULL
FROM mysql.tables_priv t
JOIN (SELECT 'Select' AS p UNION ALL SELECT 'Insert' AS p UNION ALL SELECT 'Update' AS p UNION ALL SELECT 'Delete' AS p UNION ALL SELECT 'Create' AS p UNION ALL SELECT 'Drop' AS p UNION ALL SELECT 'References' AS p UNION ALL SELECT 'Index' AS p UNION ALL SELECT 'Alter' AS p UNION ALL SELECT 'Create View' AS p UNION ALL SELECT 'Show view' AS p UNION ALL SELECT 'Trigger' AS p) k ON FIND_IN_SET(LOWER(k.p), LOWER(t.Table_priv)) > 0
WHERE CONCAT('''', t.User, '''@''', t.Host, '''') = {{ bind("name") }}
UNION ALL
SELECT CONCAT('''', c.User, '''@''', c.Host, ''''), 'column', NULL, c.Db, 'table', c.Table_name, c.Column_name, UPPER(k.p), 'grant', 'NO', NULL
FROM mysql.columns_priv c
JOIN (SELECT 'Select' AS p UNION ALL SELECT 'Insert' AS p UNION ALL SELECT 'Update' AS p UNION ALL SELECT 'References' AS p) k ON FIND_IN_SET(LOWER(k.p), LOWER(c.Column_priv)) > 0
WHERE CONCAT('''', c.User, '''@''', c.Host, '''') = {{ bind("name") }}

-- [grants_on]
SELECT p.GRANTEE AS grantee, 'global' AS grant_scope, NULL AS db_name, NULL AS schema_name, NULL AS object_kind,
       NULL AS object_name, NULL AS column_name, p.PRIVILEGE_TYPE AS privilege, 'grant' AS effect,
       p.IS_GRANTABLE AS grantable, NULL AS grantor
FROM information_schema.USER_PRIVILEGES p
WHERE p.PRIVILEGE_TYPE IN ('SELECT', 'INSERT', 'UPDATE', 'DELETE', 'ALTER', 'DROP', 'INDEX', 'REFERENCES', 'TRIGGER')
UNION ALL
SELECT CONCAT('''', d.User, '''@''', d.Host, ''''), 'schema', NULL, d.Db, NULL, NULL, NULL, k.p, 'grant',
       CASE WHEN d.Grant_priv = 'Y' THEN 'YES' ELSE 'NO' END, NULL
FROM mysql.db d
JOIN (SELECT 'SELECT' AS p UNION ALL SELECT 'INSERT' AS p UNION ALL SELECT 'UPDATE' AS p UNION ALL SELECT 'DELETE' AS p UNION ALL SELECT 'ALTER' AS p UNION ALL SELECT 'DROP' AS p UNION ALL SELECT 'INDEX' AS p UNION ALL SELECT 'REFERENCES' AS p UNION ALL SELECT 'TRIGGER' AS p) k ON CASE k.p WHEN 'SELECT' THEN d.Select_priv WHEN 'INSERT' THEN d.Insert_priv WHEN 'UPDATE' THEN d.Update_priv WHEN 'DELETE' THEN d.Delete_priv WHEN 'ALTER' THEN d.Alter_priv WHEN 'DROP' THEN d.Drop_priv WHEN 'INDEX' THEN d.Index_priv WHEN 'REFERENCES' THEN d.References_priv WHEN 'TRIGGER' THEN d.Trigger_priv END = 'Y'
WHERE {{ bind("schema") }} LIKE d.Db
UNION ALL
SELECT CONCAT('''', t.User, '''@''', t.Host, ''''), 'object', NULL, t.Db, 'table', t.Table_name, NULL, UPPER(k.p), 'grant',
       CASE WHEN FIND_IN_SET('grant', LOWER(t.Table_priv)) > 0 THEN 'YES' ELSE 'NO' END, NULL
FROM mysql.tables_priv t
JOIN (SELECT 'Select' AS p UNION ALL SELECT 'Insert' AS p UNION ALL SELECT 'Update' AS p UNION ALL SELECT 'Delete' AS p UNION ALL SELECT 'Create' AS p UNION ALL SELECT 'Drop' AS p UNION ALL SELECT 'References' AS p UNION ALL SELECT 'Index' AS p UNION ALL SELECT 'Alter' AS p UNION ALL SELECT 'Create View' AS p UNION ALL SELECT 'Show view' AS p UNION ALL SELECT 'Trigger' AS p) k ON FIND_IN_SET(LOWER(k.p), LOWER(t.Table_priv)) > 0
WHERE t.Db = {{ bind("schema") }} AND t.Table_name = {{ bind("table") }}
UNION ALL
SELECT CONCAT('''', c.User, '''@''', c.Host, ''''), 'column', NULL, c.Db, 'table', c.Table_name, c.Column_name, UPPER(k.p), 'grant', 'NO', NULL
FROM mysql.columns_priv c
JOIN (SELECT 'Select' AS p UNION ALL SELECT 'Insert' AS p UNION ALL SELECT 'Update' AS p UNION ALL SELECT 'References' AS p) k ON FIND_IN_SET(LOWER(k.p), LOWER(c.Column_priv)) > 0
WHERE c.Db = {{ bind("schema") }} AND c.Table_name = {{ bind("table") }}
