-- IBM Db2 LUW metadata queries (SYSCAT views). Baseline: Db2 11.5; tested on 12.1.
-- Names in SYSCAT are VARCHAR (no padding); a few flag columns are CHAR(1).
-- Expression-based indexes create a hidden statistics view `<index>_V` (TABLES.PROPERTY position 13 = 'Y'):
-- it is skipped everywhere. Generated-column checks (CHECKS.TYPE = 'S') and identity sequences (SEQTYPE = 'I')
-- are skipped too.

-- [schemas]
SELECT TRIM(s.SCHEMANAME) AS name,
       -- SYS 开头的名字是 Db2 保留的；OWNERTYPE 不可靠（11.5 建库时实例用户的 schema 也记为系统所有）
       CASE WHEN s.SCHEMANAME LIKE 'SYS%' OR s.SCHEMANAME IN ('NULLID', 'SQLJ') THEN 'Y' ELSE 'N' END AS is_system
FROM SYSCAT.SCHEMATA s
ORDER BY 2, 1

-- [tables]
SELECT t.TABNAME AS name,
       t.REMARKS AS "comment",
       (SELECT 'RANGE (' || LISTAGG(CAST(e.DATAPARTITIONEXPRESSION AS VARCHAR(2000)), ', ') WITHIN GROUP (ORDER BY e.DATAPARTITIONKEYSEQ) || ')'
        FROM SYSCAT.DATAPARTITIONEXPRESSION e
        WHERE e.TABSCHEMA = t.TABSCHEMA AND e.TABNAME = t.TABNAME) AS partition
FROM SYSCAT.TABLES t
WHERE t.TABSCHEMA = {{ bind("schema") }}
  AND t.TYPE = 'T'
{% if table %}
  AND t.TABNAME = {{ bind("table") }}
{% endif %}
{% if filter %}
  AND (UPPER(t.TABNAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!' OR UPPER(t.REMARKS) LIKE UPPER({{ bind("filter") }}) ESCAPE '!')
{% endif %}
ORDER BY t.TABNAME

-- [views]
SELECT t.TABNAME AS name,
       t.REMARKS AS "comment"
FROM SYSCAT.TABLES t
WHERE t.TABSCHEMA = {{ bind("schema") }}
  AND t.TYPE = 'V'
  AND SUBSTR(t.PROPERTY, 13, 1) <> 'Y'
{% if filter %}
  AND (UPPER(t.TABNAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!' OR UPPER(t.REMARKS) LIKE UPPER({{ bind("filter") }}) ESCAPE '!')
{% endif %}
ORDER BY t.TABNAME

-- [sequences]
SELECT s.SEQNAME AS name,
       VARCHAR(BIGINT(s.START)) AS start_value,
       VARCHAR(BIGINT(s.INCREMENT)) AS "increment",
       VARCHAR(s.MINVALUE) AS min_value,
       VARCHAR(s.MAXVALUE) AS max_value,
       s.CYCLE AS cycle,
       s.CACHE AS cache
FROM SYSCAT.SEQUENCES s
WHERE s.SEQSCHEMA = {{ bind("schema") }}
  AND s.SEQTYPE = 'S'
{% if filter %}
  AND UPPER(s.SEQNAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!'
{% endif %}
ORDER BY s.SEQNAME

-- [routines]
SELECT DISTINCT r.ROUTINENAME AS name,
       CASE r.ROUTINETYPE WHEN 'P' THEN 'PROCEDURE' ELSE 'FUNCTION' END AS kind,
       CAST(NULL AS VARCHAR(1)) AS "comment"
FROM SYSCAT.ROUTINES r
WHERE r.ROUTINESCHEMA = {{ bind("schema") }}
  AND r.ROUTINETYPE IN ('P', 'F')
  AND r.ORIGIN IN ('Q', 'E', 'U')
{% if filter %}
  AND UPPER(r.ROUTINENAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!'
{% endif %}
ORDER BY 1, 2

-- [synonyms]
SELECT t.TABNAME AS name,
       t.BASE_TABSCHEMA AS target_schema,
       t.BASE_TABNAME AS target_name,
       CAST(NULL AS VARCHAR(1)) AS db_link
FROM SYSCAT.TABLES t
WHERE t.TABSCHEMA = {{ bind("schema") }}
  AND t.TYPE = 'A'
{% if filter %}
  AND UPPER(t.TABNAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!'
{% endif %}
ORDER BY t.TABNAME

-- [columns]
-- Character lengths: TYPESTRINGUNITS is SYSTEM (bytes, LENGTH) or CODEUNITS16/32 (STRINGUNITSLENGTH).
-- CHAR/VARCHAR with CODEPAGE 0 is FOR BIT DATA. LOB lengths are in bytes. DECFLOAT LENGTH 8 = DECFLOAT(16).
SELECT c.TABNAME AS table_name,
       c.COLNAME AS name,
       c.COLNO + 1 AS ordinal,
       CASE
         WHEN c.TYPESCHEMA <> 'SYSIBM' THEN TRIM(c.TYPESCHEMA) || '.' || c.TYPENAME
         WHEN c.TYPENAME IN ('CHARACTER', 'VARCHAR', 'GRAPHIC', 'VARGRAPHIC')
           THEN CASE c.TYPENAME WHEN 'CHARACTER' THEN 'CHAR' ELSE c.TYPENAME END || '('
                || CASE WHEN c.TYPESTRINGUNITS IN ('CODEUNITS16', 'CODEUNITS32')
                        THEN VARCHAR(c.STRINGUNITSLENGTH) || ' ' || TRIM(c.TYPESTRINGUNITS)
                        ELSE VARCHAR(c.LENGTH) END
                || ')' || CASE WHEN c.CODEPAGE = 0 AND c.TYPENAME IN ('CHARACTER', 'VARCHAR') THEN ' FOR BIT DATA' ELSE '' END
         WHEN c.TYPENAME IN ('DECIMAL', 'NUMERIC') THEN 'DECIMAL(' || VARCHAR(c.LENGTH) || ',' || VARCHAR(c.SCALE) || ')'
         WHEN c.TYPENAME = 'DECFLOAT' THEN CASE WHEN c.LENGTH = 8 THEN 'DECFLOAT(16)' ELSE 'DECFLOAT(34)' END
         WHEN c.TYPENAME = 'TIMESTAMP' THEN 'TIMESTAMP(' || VARCHAR(c.SCALE) || ')'
         WHEN c.TYPENAME IN ('BINARY', 'VARBINARY') THEN c.TYPENAME || '(' || VARCHAR(c.LENGTH) || ')'
         WHEN c.TYPENAME IN ('CLOB', 'BLOB', 'DBCLOB')
           THEN c.TYPENAME || '(' || CASE WHEN c.LENGTH >= 2147483647 THEN '2G'
                                          WHEN MOD(c.LENGTH, 1073741824) = 0 THEN VARCHAR(c.LENGTH / 1073741824) || 'G'
                                          WHEN MOD(c.LENGTH, 1048576) = 0 THEN VARCHAR(c.LENGTH / 1048576) || 'M'
                                          WHEN MOD(c.LENGTH, 1024) = 0 THEN VARCHAR(c.LENGTH / 1024) || 'K'
                                          ELSE VARCHAR(c.LENGTH) END || ')'
         ELSE c.TYPENAME
       END AS type_text,
       c.NULLS AS nullable,
       CASE WHEN c.IDENTITY = 'N' AND c.GENERATED = ' ' THEN c.DEFAULT END AS default_value,
       c.REMARKS AS "comment",
       c.IDENTITY AS auto_increment,
       CASE WHEN c.IDENTITY = 'N' AND c.GENERATED <> ' ' AND c.TEXT IS NOT NULL
            THEN CASE WHEN UPPER(VARCHAR(c.TEXT, 32672)) LIKE 'AS (%)'
                      THEN SUBSTR(VARCHAR(c.TEXT, 32672), 5, LENGTH(VARCHAR(c.TEXT, 32672)) - 5)
                      ELSE VARCHAR(c.TEXT, 32672) END
       END AS generated
FROM SYSCAT.COLUMNS c
JOIN SYSCAT.TABLES t ON t.TABSCHEMA = c.TABSCHEMA AND t.TABNAME = c.TABNAME
WHERE c.TABSCHEMA = {{ bind("schema") }}
  AND t.TYPE IN ('T', 'V')
  AND SUBSTR(t.PROPERTY, 13, 1) <> 'Y'
{% if table %}
  AND c.TABNAME = {{ bind("table") }}
{% endif %}
ORDER BY c.TABNAME, c.COLNO

-- [keys]
SELECT k.TABNAME AS table_name,
       k.CONSTNAME AS constraint_name,
       k.TYPE AS constraint_type,
       u.COLNAME AS column_name,
       u.COLSEQ AS position,
       CASE WHEN k.TYPE = 'F' THEN TRIM(r.REFTABSCHEMA) END AS ref_schema,
       r.REFTABNAME AS ref_table,
       ru.COLNAME AS ref_column,
       CASE r.DELETERULE WHEN 'C' THEN 'CASCADE' WHEN 'N' THEN 'SET NULL' WHEN 'R' THEN 'RESTRICT' WHEN 'A' THEN 'NO ACTION' END AS on_delete,
       CASE r.UPDATERULE WHEN 'R' THEN 'RESTRICT' WHEN 'A' THEN 'NO ACTION' END AS on_update
FROM SYSCAT.TABCONST k
JOIN SYSCAT.KEYCOLUSE u ON u.TABSCHEMA = k.TABSCHEMA AND u.TABNAME = k.TABNAME AND u.CONSTNAME = k.CONSTNAME
LEFT JOIN SYSCAT.REFERENCES r ON k.TYPE = 'F' AND r.TABSCHEMA = k.TABSCHEMA AND r.TABNAME = k.TABNAME AND r.CONSTNAME = k.CONSTNAME
LEFT JOIN SYSCAT.KEYCOLUSE ru ON ru.TABSCHEMA = r.REFTABSCHEMA AND ru.TABNAME = r.REFTABNAME AND ru.CONSTNAME = r.REFKEYNAME AND ru.COLSEQ = u.COLSEQ
WHERE k.TABSCHEMA = {{ bind("schema") }}
  AND k.TYPE IN ('P', 'U', 'F')
{% if table %}
  AND k.TABNAME = {{ bind("table") }}
{% endif %}
ORDER BY k.TABNAME, k.CONSTNAME, u.COLSEQ

-- [checks]
SELECT c.TABNAME AS table_name,
       c.CONSTNAME AS constraint_name,
       c.TEXT AS expression
FROM SYSCAT.CHECKS c
WHERE c.TABSCHEMA = {{ bind("schema") }}
  AND c.TYPE = 'C'
{% if table %}
  AND c.TABNAME = {{ bind("table") }}
{% endif %}
ORDER BY c.TABNAME, c.CONSTNAME

-- [indexes]
-- Indexes that back a primary key or unique constraint (CONSTDEP) belong to the constraint. INCLUDE columns
-- (COLORDER 'I') are not key columns. Expression keys have VIRTUAL 'S' and the expression in TEXT.
SELECT i.TABNAME AS table_name,
       i.INDNAME AS index_name,
       CASE WHEN i.UNIQUERULE = 'D' THEN 'N' ELSE 'Y' END AS is_unique,
       CASE WHEN i.INDEXTYPE = 'CLUS' THEN 'CLUSTER' WHEN i.NULLKEYS = 'N' THEN 'EXCLUDE NULL KEYS' END AS method,
       CASE WHEN u.VIRTUAL = 'S' THEN VARCHAR(u.TEXT, 2000) ELSE u.COLNAME END AS column_expr,
       u.COLSEQ AS position,
       CASE WHEN u.COLORDER = 'D' THEN 'Y' ELSE 'N' END AS descending
FROM SYSCAT.INDEXES i
JOIN SYSCAT.INDEXCOLUSE u ON u.INDSCHEMA = i.INDSCHEMA AND u.INDNAME = i.INDNAME
WHERE i.TABSCHEMA = {{ bind("schema") }}
  AND i.INDEXTYPE IN ('REG', 'CLUS')
  AND u.COLORDER IN ('A', 'D')
  AND NOT EXISTS (SELECT 1 FROM SYSCAT.CONSTDEP d
                  WHERE d.TABSCHEMA = i.TABSCHEMA AND d.TABNAME = i.TABNAME AND d.BTYPE = 'I'
                    AND d.BSCHEMA = i.INDSCHEMA AND d.BNAME = i.INDNAME)
{% if table %}
  AND i.TABNAME = {{ bind("table") }}
{% endif %}
ORDER BY i.TABNAME, i.INDNAME, u.COLSEQ

-- [triggers]
SELECT t.TABNAME AS table_name,
       t.TRIGNAME AS name,
       CASE t.TRIGTIME WHEN 'B' THEN 'BEFORE' WHEN 'A' THEN 'AFTER' WHEN 'I' THEN 'INSTEAD OF' END AS timing,
       SUBSTR(CASE WHEN t.EVENTINSERT = 'Y' THEN ',INSERT' ELSE '' END
              || CASE WHEN t.EVENTUPDATE = 'Y' THEN ',UPDATE' ELSE '' END
              || CASE WHEN t.EVENTDELETE = 'Y' THEN ',DELETE' ELSE '' END, 2) AS events,
       t.TEXT AS definition
FROM SYSCAT.TRIGGERS t
WHERE t.TABSCHEMA = {{ bind("schema") }}
  AND t.VALID <> 'X'
{% if table %}
  AND t.TABNAME = {{ bind("table") }}
{% endif %}
ORDER BY t.TABNAME, t.TRIGNAME

-- [trigger_ddl]
-- TEXT is the CREATE TRIGGER statement as written; it may name the table without a schema, so run it with the
-- table's schema as the current schema.
SELECT t.TRIGNAME AS name,
       t.TEXT AS head,
       CAST('' AS VARCHAR(1)) AS body
FROM SYSCAT.TRIGGERS t
WHERE t.TABSCHEMA = {{ bind("schema") }}
  AND t.TABNAME = {{ bind("table") }}
  AND t.VALID <> 'X'
ORDER BY t.TRIGNAME

-- [view_definition]
-- TEXT is the whole CREATE VIEW statement; keep only the query after `AS`.
SELECT REGEXP_REPLACE(v.TEXT, '^\s*CREATE\s+(OR\s+REPLACE\s+)?VIEW\s+.*?\s+AS\s+', '', 1, 1, 'is') AS definition
FROM SYSCAT.VIEWS v
WHERE v.VIEWSCHEMA = {{ bind("schema") }} AND v.VIEWNAME = {{ bind("name") }}

-- [routine_source]
-- TEXT is the CREATE statement of an SQL routine (NULL for external routines). Overloads come one after another.
SELECT ROW_NUMBER() OVER (ORDER BY r.SPECIFICNAME) AS line,
       r.TEXT || CHR(10) AS text
FROM SYSCAT.ROUTINES r
WHERE r.ROUTINESCHEMA = {{ bind("schema") }}
  AND r.ROUTINENAME = {{ bind("name") }}
  AND r.ROUTINETYPE = SUBSTR({{ bind("kind") }}, 1, 1)
  AND r.TEXT IS NOT NULL

-- [referencing_keys]
SELECT TRIM(r.TABSCHEMA) AS table_schema,
       r.TABNAME AS table_name,
       r.CONSTNAME AS constraint_name,
       u.COLNAME AS column_name,
       u.COLSEQ AS position,
       ru.COLNAME AS ref_column,
       CASE r.DELETERULE WHEN 'C' THEN 'CASCADE' WHEN 'N' THEN 'SET NULL' WHEN 'R' THEN 'RESTRICT' WHEN 'A' THEN 'NO ACTION' END AS on_delete,
       CASE r.UPDATERULE WHEN 'R' THEN 'RESTRICT' WHEN 'A' THEN 'NO ACTION' END AS on_update
FROM SYSCAT.REFERENCES r
JOIN SYSCAT.KEYCOLUSE u ON u.TABSCHEMA = r.TABSCHEMA AND u.TABNAME = r.TABNAME AND u.CONSTNAME = r.CONSTNAME
JOIN SYSCAT.KEYCOLUSE ru ON ru.TABSCHEMA = r.REFTABSCHEMA AND ru.TABNAME = r.REFTABNAME AND ru.CONSTNAME = r.REFKEYNAME AND ru.COLSEQ = u.COLSEQ
WHERE r.REFTABSCHEMA = {{ bind("schema") }}
  AND r.REFTABNAME = {{ bind("table") }}
  AND NOT (r.TABSCHEMA = r.REFTABSCHEMA AND r.TABNAME = r.REFTABNAME)
ORDER BY 1, 2, 3, 5

-- [dependent_views]
SELECT TRIM(d.TABSCHEMA) AS schema_name,
       d.TABNAME AS name,
       CASE d.DTYPE WHEN 'S' THEN 'MATERIALIZED VIEW' ELSE 'VIEW' END AS kind
FROM SYSCAT.TABDEP d
JOIN SYSCAT.TABLES t ON t.TABSCHEMA = d.TABSCHEMA AND t.TABNAME = d.TABNAME
WHERE d.BSCHEMA = {{ bind("schema") }}
  AND d.BNAME = {{ bind("table") }}
  AND d.BTYPE = 'T'
  AND d.DTYPE IN ('V', 'S')
  AND SUBSTR(t.PROPERTY, 13, 1) <> 'Y'
ORDER BY 1, 2

-- [grants]
SELECT TRIM(a.GRANTEE) AS grantee,
       p.privilege AS privilege,
       CASE WHEN p.flag = 'G' THEN 'Y' ELSE 'N' END AS grantable
FROM SYSCAT.TABAUTH a,
     LATERAL (VALUES ('CONTROL', a.CONTROLAUTH), ('ALTER', a.ALTERAUTH), ('DELETE', a.DELETEAUTH),
                     ('INDEX', a.INDEXAUTH), ('INSERT', a.INSERTAUTH), ('REFERENCES', a.REFAUTH),
                     ('SELECT', a.SELECTAUTH), ('UPDATE', a.UPDATEAUTH)) AS p (privilege, flag)
WHERE a.TABSCHEMA = {{ bind("schema") }}
  AND a.TABNAME = {{ bind("table") }}
  AND p.flag IN ('Y', 'G')
ORDER BY 1, 2

-- [lint_tables]
SELECT t.TABNAME AS name,
       CAST(NULL AS VARCHAR(1)) AS engine,
       CAST(NULL AS VARCHAR(1)) AS charset,
       CASE WHEN t.CARD >= 0 THEN t.CARD END AS row_count
FROM SYSCAT.TABLES t
WHERE t.TABSCHEMA = {{ bind("schema") }}
  AND t.TYPE = 'T'

-- [table_storage]
SELECT CAST(NULL AS VARCHAR(1)) AS engine,
       CAST(NULL AS VARCHAR(1)) AS charset,
       CAST(NULL AS VARCHAR(1)) AS collation,
       t.TBSPACE AS tablespace,
       CASE WHEN t.CARD >= 0 THEN t.CARD END AS row_count
FROM SYSCAT.TABLES t
WHERE t.TABSCHEMA = {{ bind("schema") }}
  AND t.TABNAME = {{ bind("table") }}
