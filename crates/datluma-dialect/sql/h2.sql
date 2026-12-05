-- H2 2.x metadata queries (INFORMATION_SCHEMA, rewritten in 2.0 to follow the SQL standard; 1.4 is not supported).
-- Names are stored as written after folding (upper case by default). Indexes created for constraints have
-- IS_GENERATED = TRUE and are not listed as indexes.

-- [variant_probe]
SELECT SETTING_VALUE AS mode
FROM INFORMATION_SCHEMA.SETTINGS
WHERE SETTING_NAME = 'MODE'

-- [schemas]
SELECT s.SCHEMA_NAME AS name,
       CASE WHEN s.SCHEMA_NAME = 'INFORMATION_SCHEMA' THEN 'Y' ELSE 'N' END AS is_system
FROM INFORMATION_SCHEMA.SCHEMATA s
ORDER BY 2, 1

-- [tables]
SELECT t.TABLE_NAME AS name,
       t.REMARKS AS "comment",
       CAST(NULL AS VARCHAR(1)) AS partition
FROM INFORMATION_SCHEMA.TABLES t
WHERE t.TABLE_SCHEMA = {{ bind("schema") }}
  AND t.TABLE_TYPE IN ('BASE TABLE', 'GLOBAL TEMPORARY', 'LOCAL TEMPORARY')
{% if table %}
  AND t.TABLE_NAME = {{ bind("table") }}
{% endif %}
{% if filter %}
  AND (UPPER(t.TABLE_NAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!' OR UPPER(t.REMARKS) LIKE UPPER({{ bind("filter") }}) ESCAPE '!')
{% endif %}
ORDER BY t.TABLE_NAME

-- [views]
SELECT t.TABLE_NAME AS name,
       t.REMARKS AS "comment"
FROM INFORMATION_SCHEMA.TABLES t
WHERE t.TABLE_SCHEMA = {{ bind("schema") }}
  AND t.TABLE_TYPE = 'VIEW'
{% if filter %}
  AND (UPPER(t.TABLE_NAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!' OR UPPER(t.REMARKS) LIKE UPPER({{ bind("filter") }}) ESCAPE '!')
{% endif %}
ORDER BY t.TABLE_NAME

-- [sequences]
-- Identity columns have their own sequences that are not listed here.
SELECT s.SEQUENCE_NAME AS name,
       CAST(s.START_VALUE AS VARCHAR(40)) AS start_value,
       CAST(s.INCREMENT AS VARCHAR(40)) AS "increment",
       CAST(s.MINIMUM_VALUE AS VARCHAR(40)) AS min_value,
       CAST(s.MAXIMUM_VALUE AS VARCHAR(40)) AS max_value,
       s.CYCLE_OPTION AS cycle,
       s.CACHE AS cache
FROM INFORMATION_SCHEMA.SEQUENCES s
WHERE s.SEQUENCE_SCHEMA = {{ bind("schema") }}
{% if filter %}
  AND UPPER(s.SEQUENCE_NAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!'
{% endif %}
ORDER BY s.SEQUENCE_NAME

-- [routines]
-- Functions and procedures are Java methods (CREATE ALIAS) or aggregates; overloads share a name.
SELECT DISTINCT r.ROUTINE_NAME AS name,
       r.ROUTINE_TYPE AS kind,
       CAST(NULL AS VARCHAR(1)) AS "comment"
FROM INFORMATION_SCHEMA.ROUTINES r
WHERE r.ROUTINE_SCHEMA = {{ bind("schema") }}
  AND r.ROUTINE_TYPE IN ('FUNCTION', 'PROCEDURE')
{% if filter %}
  AND UPPER(r.ROUTINE_NAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!'
{% endif %}
ORDER BY 1, 2

-- [synonyms]
SELECT s.SYNONYM_NAME AS name,
       s.SYNONYM_FOR_SCHEMA AS target_schema,
       s.SYNONYM_FOR AS target_name,
       CAST(NULL AS VARCHAR(1)) AS db_link
FROM INFORMATION_SCHEMA.SYNONYMS s
WHERE s.SYNONYM_SCHEMA = {{ bind("schema") }}
{% if filter %}
  AND UPPER(s.SYNONYM_NAME) LIKE UPPER({{ bind("filter") }}) ESCAPE '!'
{% endif %}
ORDER BY s.SYNONYM_NAME

-- [columns]
-- DATA_TYPE is the standard name (CHARACTER VARYING …); written back in the short form H2 also accepts.
-- Default precisions (TIMESTAMP 6, TIME 0, DECFLOAT and unbounded LOBs) are left out. Array element types and
-- enum values live in ELEMENT_TYPES and ENUM_VALUES.
SELECT c.TABLE_NAME AS table_name,
       c.COLUMN_NAME AS name,
       c.ORDINAL_POSITION AS ordinal,
       CASE
         WHEN c.DOMAIN_NAME IS NOT NULL THEN '"' || c.DOMAIN_SCHEMA || '"."' || c.DOMAIN_NAME || '"'
         WHEN c.DATA_TYPE = 'CHARACTER VARYING' THEN 'VARCHAR(' || c.CHARACTER_MAXIMUM_LENGTH || ')'
         WHEN c.DATA_TYPE = 'CHARACTER' THEN 'CHAR(' || c.CHARACTER_MAXIMUM_LENGTH || ')'
         WHEN c.DATA_TYPE = 'VARCHAR_IGNORECASE' THEN 'VARCHAR_IGNORECASE(' || c.CHARACTER_MAXIMUM_LENGTH || ')'
         WHEN c.DATA_TYPE = 'BINARY VARYING' THEN 'VARBINARY(' || c.CHARACTER_MAXIMUM_LENGTH || ')'
         WHEN c.DATA_TYPE = 'BINARY' THEN 'BINARY(' || c.CHARACTER_MAXIMUM_LENGTH || ')'
         WHEN c.DATA_TYPE IN ('CHARACTER LARGE OBJECT', 'BINARY LARGE OBJECT')
           THEN CASE c.DATA_TYPE WHEN 'CHARACTER LARGE OBJECT' THEN 'CLOB' ELSE 'BLOB' END
                || CASE WHEN c.CHARACTER_MAXIMUM_LENGTH < 9223372036854775807 THEN '(' || c.CHARACTER_MAXIMUM_LENGTH || ')' ELSE '' END
         WHEN c.DATA_TYPE IN ('NUMERIC', 'DECIMAL')
           THEN 'NUMERIC(' || c.NUMERIC_PRECISION || ',' || c.NUMERIC_SCALE || ')'
         WHEN c.DATA_TYPE = 'DECFLOAT'
           THEN 'DECFLOAT' || CASE WHEN c.NUMERIC_PRECISION < 100000 THEN '(' || c.NUMERIC_PRECISION || ')' ELSE '' END
         WHEN c.DATA_TYPE = 'FLOAT' THEN 'FLOAT(' || c.NUMERIC_PRECISION || ')'
         WHEN c.DATA_TYPE = 'TIMESTAMP'
           THEN 'TIMESTAMP' || CASE WHEN c.DATETIME_PRECISION <> 6 THEN '(' || c.DATETIME_PRECISION || ')' ELSE '' END
         WHEN c.DATA_TYPE = 'TIMESTAMP WITH TIME ZONE'
           THEN 'TIMESTAMP' || CASE WHEN c.DATETIME_PRECISION <> 6 THEN '(' || c.DATETIME_PRECISION || ')' ELSE '' END || ' WITH TIME ZONE'
         WHEN c.DATA_TYPE = 'TIME'
           THEN 'TIME' || CASE WHEN c.DATETIME_PRECISION <> 0 THEN '(' || c.DATETIME_PRECISION || ')' ELSE '' END
         WHEN c.DATA_TYPE = 'TIME WITH TIME ZONE'
           THEN 'TIME' || CASE WHEN c.DATETIME_PRECISION <> 0 THEN '(' || c.DATETIME_PRECISION || ')' ELSE '' END || ' WITH TIME ZONE'
         WHEN c.DATA_TYPE = 'INTERVAL' THEN 'INTERVAL ' || c.INTERVAL_TYPE
         WHEN c.DATA_TYPE = 'ARRAY'
           THEN COALESCE((SELECT e.DATA_TYPE FROM INFORMATION_SCHEMA.ELEMENT_TYPES e
                          WHERE e.OBJECT_SCHEMA = c.TABLE_SCHEMA AND e.OBJECT_NAME = c.TABLE_NAME
                            AND e.OBJECT_TYPE = 'TABLE' AND e.COLLECTION_TYPE_IDENTIFIER = c.DTD_IDENTIFIER), 'VARCHAR')
                || ' ARRAY' || CASE WHEN c.MAXIMUM_CARDINALITY < 65536 THEN '[' || c.MAXIMUM_CARDINALITY || ']' ELSE '' END
         WHEN c.DATA_TYPE = 'ENUM'
           THEN 'ENUM(' || (SELECT LISTAGG('''' || REPLACE(v.VALUE_NAME, '''', '''''') || '''', ',') WITHIN GROUP (ORDER BY v.VALUE_ORDINAL)
                            FROM INFORMATION_SCHEMA.ENUM_VALUES v
                            WHERE v.OBJECT_SCHEMA = c.TABLE_SCHEMA AND v.OBJECT_NAME = c.TABLE_NAME
                              AND v.OBJECT_TYPE = 'TABLE' AND v.ENUM_IDENTIFIER = c.DTD_IDENTIFIER) || ')'
         ELSE c.DATA_TYPE
       END AS type_text,
       c.IS_NULLABLE AS nullable,
       CASE WHEN c.IS_IDENTITY = 'NO' AND c.IS_GENERATED = 'NEVER' THEN c.COLUMN_DEFAULT END AS default_value,
       c.REMARKS AS "comment",
       c.IS_IDENTITY AS auto_increment,
       c.GENERATION_EXPRESSION AS generated
FROM INFORMATION_SCHEMA.COLUMNS c
WHERE c.TABLE_SCHEMA = {{ bind("schema") }}
{% if table %}
  AND c.TABLE_NAME = {{ bind("table") }}
{% endif %}
ORDER BY c.TABLE_NAME, c.ORDINAL_POSITION

-- [keys]
SELECT k.TABLE_NAME AS table_name,
       k.CONSTRAINT_NAME AS constraint_name,
       CASE k.CONSTRAINT_TYPE WHEN 'PRIMARY KEY' THEN 'P' WHEN 'UNIQUE' THEN 'U' ELSE 'F' END AS constraint_type,
       u.COLUMN_NAME AS column_name,
       u.ORDINAL_POSITION AS position,
       ru.TABLE_SCHEMA AS ref_schema,
       ru.TABLE_NAME AS ref_table,
       ru.COLUMN_NAME AS ref_column,
       r.DELETE_RULE AS on_delete,
       r.UPDATE_RULE AS on_update
FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS k
JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE u
  ON u.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND u.CONSTRAINT_NAME = k.CONSTRAINT_NAME
LEFT JOIN INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS r
  ON r.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND r.CONSTRAINT_NAME = k.CONSTRAINT_NAME
LEFT JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE ru
  ON ru.CONSTRAINT_SCHEMA = r.UNIQUE_CONSTRAINT_SCHEMA AND ru.CONSTRAINT_NAME = r.UNIQUE_CONSTRAINT_NAME
 AND ru.ORDINAL_POSITION = u.POSITION_IN_UNIQUE_CONSTRAINT
WHERE k.TABLE_SCHEMA = {{ bind("schema") }}
  AND k.CONSTRAINT_TYPE IN ('PRIMARY KEY', 'UNIQUE', 'FOREIGN KEY')
{% if table %}
  AND k.TABLE_NAME = {{ bind("table") }}
{% endif %}
ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME, u.ORDINAL_POSITION

-- [checks]
SELECT k.TABLE_NAME AS table_name,
       k.CONSTRAINT_NAME AS constraint_name,
       c.CHECK_CLAUSE AS expression
FROM INFORMATION_SCHEMA.TABLE_CONSTRAINTS k
JOIN INFORMATION_SCHEMA.CHECK_CONSTRAINTS c
  ON c.CONSTRAINT_SCHEMA = k.CONSTRAINT_SCHEMA AND c.CONSTRAINT_NAME = k.CONSTRAINT_NAME
WHERE k.TABLE_SCHEMA = {{ bind("schema") }}
  AND k.CONSTRAINT_TYPE = 'CHECK'
{% if table %}
  AND k.TABLE_NAME = {{ bind("table") }}
{% endif %}
ORDER BY k.TABLE_NAME, k.CONSTRAINT_NAME

-- [indexes]
-- Indexes created for primary keys, unique and foreign keys are marked IS_GENERATED.
SELECT i.TABLE_NAME AS table_name,
       i.INDEX_NAME AS index_name,
       CASE WHEN i.INDEX_TYPE_NAME LIKE 'UNIQUE%' THEN 'Y' ELSE 'N' END AS is_unique,
       CASE WHEN i.INDEX_TYPE_NAME LIKE '%HASH%' THEN 'HASH' WHEN i.INDEX_TYPE_NAME LIKE 'SPATIAL%' THEN 'SPATIAL' END AS method,
       u.COLUMN_NAME AS column_expr,
       u.ORDINAL_POSITION AS position,
       CASE WHEN u.ORDERING_SPECIFICATION = 'DESC' THEN 'Y' ELSE 'N' END AS descending
FROM INFORMATION_SCHEMA.INDEXES i
JOIN INFORMATION_SCHEMA.INDEX_COLUMNS u
  ON u.INDEX_SCHEMA = i.INDEX_SCHEMA AND u.INDEX_NAME = i.INDEX_NAME
WHERE i.TABLE_SCHEMA = {{ bind("schema") }}
  AND i.IS_GENERATED = FALSE
{% if table %}
  AND i.TABLE_NAME = {{ bind("table") }}
{% endif %}
ORDER BY i.TABLE_NAME, i.INDEX_NAME, u.ORDINAL_POSITION

-- [triggers]
-- Triggers are Java classes (CALL "class") or Java source (AS $$ … $$); the source is not in INFORMATION_SCHEMA,
-- so those have no definition.
SELECT t.EVENT_OBJECT_TABLE AS table_name,
       t.TRIGGER_NAME AS name,
       t.ACTION_TIMING AS timing,
       REPLACE(t.EVENT_MANIPULATION, ', ', ',') AS events,
       CASE WHEN t.JAVA_CLASS IS NOT NULL
            THEN 'CREATE TRIGGER "' || REPLACE(t.TRIGGER_NAME, '"', '""') || '" ' || t.ACTION_TIMING || ' '
                 || t.EVENT_MANIPULATION || ' ON "' || REPLACE(t.EVENT_OBJECT_SCHEMA, '"', '""') || '"."'
                 || REPLACE(t.EVENT_OBJECT_TABLE, '"', '""') || '" FOR EACH ' || t.ACTION_ORIENTATION
                 || CASE WHEN t.QUEUE_SIZE <> 1024 THEN ' QUEUE ' || t.QUEUE_SIZE ELSE '' END
                 || CASE WHEN t.NO_WAIT THEN ' NOWAIT' ELSE '' END
                 || ' CALL ''' || REPLACE(t.JAVA_CLASS, '''', '''''') || ''''
       END AS definition
FROM INFORMATION_SCHEMA.TRIGGERS t
WHERE t.EVENT_OBJECT_SCHEMA = {{ bind("schema") }}
{% if table %}
  AND t.EVENT_OBJECT_TABLE = {{ bind("table") }}
{% endif %}
ORDER BY t.EVENT_OBJECT_TABLE, t.TRIGGER_NAME

-- [view_definition]
SELECT v.VIEW_DEFINITION AS definition
FROM INFORMATION_SCHEMA.VIEWS v
WHERE v.TABLE_SCHEMA = {{ bind("schema") }} AND v.TABLE_NAME = {{ bind("name") }}

-- [routine_source]
-- One CREATE ALIAS per overload: the Java source, or the method it points to.
SELECT ROW_NUMBER() OVER (ORDER BY r.SPECIFIC_NAME) AS line,
       'CREATE ALIAS "' || REPLACE(r.ROUTINE_NAME, '"', '""') || '" '
       || CASE WHEN r.ROUTINE_DEFINITION IS NOT NULL THEN 'AS $$' || r.ROUTINE_DEFINITION || '$$'
               ELSE 'FOR ''' || REPLACE(r.EXTERNAL_NAME, '''', '''''') || '''' END
       || ';' || CHAR(10) AS text
FROM INFORMATION_SCHEMA.ROUTINES r
WHERE r.ROUTINE_SCHEMA = {{ bind("schema") }}
  AND r.ROUTINE_NAME = {{ bind("name") }}
{% if kind %}
  AND r.ROUTINE_TYPE = {{ bind("kind") }}
{% endif %}

-- [referencing_keys]
SELECT k.TABLE_SCHEMA AS table_schema,
       k.TABLE_NAME AS table_name,
       k.CONSTRAINT_NAME AS constraint_name,
       u.COLUMN_NAME AS column_name,
       u.ORDINAL_POSITION AS position,
       ru.COLUMN_NAME AS ref_column,
       r.DELETE_RULE AS on_delete,
       r.UPDATE_RULE AS on_update
FROM INFORMATION_SCHEMA.REFERENTIAL_CONSTRAINTS r
JOIN INFORMATION_SCHEMA.TABLE_CONSTRAINTS k
  ON k.CONSTRAINT_SCHEMA = r.CONSTRAINT_SCHEMA AND k.CONSTRAINT_NAME = r.CONSTRAINT_NAME
JOIN INFORMATION_SCHEMA.TABLE_CONSTRAINTS rk
  ON rk.CONSTRAINT_SCHEMA = r.UNIQUE_CONSTRAINT_SCHEMA AND rk.CONSTRAINT_NAME = r.UNIQUE_CONSTRAINT_NAME
JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE u
  ON u.CONSTRAINT_SCHEMA = r.CONSTRAINT_SCHEMA AND u.CONSTRAINT_NAME = r.CONSTRAINT_NAME
JOIN INFORMATION_SCHEMA.KEY_COLUMN_USAGE ru
  ON ru.CONSTRAINT_SCHEMA = r.UNIQUE_CONSTRAINT_SCHEMA AND ru.CONSTRAINT_NAME = r.UNIQUE_CONSTRAINT_NAME
 AND ru.ORDINAL_POSITION = u.POSITION_IN_UNIQUE_CONSTRAINT
WHERE rk.TABLE_SCHEMA = {{ bind("schema") }}
  AND rk.TABLE_NAME = {{ bind("table") }}
  AND NOT (k.TABLE_SCHEMA = rk.TABLE_SCHEMA AND k.TABLE_NAME = rk.TABLE_NAME)
ORDER BY 1, 2, 3, 5

-- [dependent_views]
-- H2 keeps no view dependency list; view definitions are stored with fully qualified, quoted names.
SELECT v.TABLE_SCHEMA AS schema_name,
       v.TABLE_NAME AS name,
       'VIEW' AS kind
FROM INFORMATION_SCHEMA.VIEWS v
WHERE POSITION('"' || REPLACE({{ bind("schema") }}, '"', '""') || '"."' || REPLACE({{ bind("table") }}, '"', '""') || '"' IN v.VIEW_DEFINITION) > 0
ORDER BY 1, 2

-- [grants]
SELECT p.GRANTEE AS grantee,
       p.PRIVILEGE_TYPE AS privilege,
       p.IS_GRANTABLE AS grantable
FROM INFORMATION_SCHEMA.TABLE_PRIVILEGES p
WHERE p.TABLE_SCHEMA = {{ bind("schema") }}
  AND p.TABLE_NAME = {{ bind("table") }}
ORDER BY 1, 2

-- [lint_tables]
SELECT t.TABLE_NAME AS name,
       CAST(NULL AS VARCHAR(1)) AS engine,
       CAST(NULL AS VARCHAR(1)) AS charset,
       t.ROW_COUNT_ESTIMATE AS row_count
FROM INFORMATION_SCHEMA.TABLES t
WHERE t.TABLE_SCHEMA = {{ bind("schema") }}
  AND t.TABLE_TYPE = 'BASE TABLE'

-- [table_storage]
SELECT CAST(NULL AS VARCHAR(1)) AS engine,
       CAST(NULL AS VARCHAR(1)) AS charset,
       CAST(NULL AS VARCHAR(1)) AS collation,
       CAST(NULL AS VARCHAR(1)) AS tablespace,
       t.ROW_COUNT_ESTIMATE AS row_count
FROM INFORMATION_SCHEMA.TABLES t
WHERE t.TABLE_SCHEMA = {{ bind("schema") }}
  AND t.TABLE_NAME = {{ bind("table") }}
