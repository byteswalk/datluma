//! 会话级 SQL：执行计划、读取和切换当前 schema。
//! SQL Server 不能在会话中切换默认架构，会话的"当前 schema"是当前数据库（`USE`），与 MySQL 的库相同。

use crate::{Family, ident};

/// 生成一条语句的执行计划要依次执行的语句。最后一条的结果集就是计划：
/// - MySQL 系、PG 系：`EXPLAIN <语句>`；
/// - 达梦：`EXPLAIN FOR <语句>`，返回计划表的各行（`EXPLAIN <语句>` 经 DPI 执行不返回结果集）；
/// - Oracle：`EXPLAIN PLAN FOR <语句>` 写入计划表，再用 `DBMS_XPLAN.DISPLAY` 读出文本；
/// - SQL Server：`SET SHOWPLAN_ALL ON`（必须单独成批）后执行语句得到估算计划的表格；之后必须执行
///   `explain_cleanup` 的语句恢复，否则会话之后的语句都只返回计划。
///
/// 都不会真正执行语句（不用 `EXPLAIN ANALYZE`）。
pub fn explain(family: Family, sql: &str) -> Vec<String> {
    match family {
        Family::Oracle => vec![
            format!("EXPLAIN PLAN FOR {sql}"),
            "SELECT PLAN_TABLE_OUTPUT FROM TABLE(DBMS_XPLAN.DISPLAY())".to_string(),
        ],
        Family::Dameng => vec![format!("EXPLAIN FOR {sql}")],
        // H2 返回一列 PLAN，是带注释的改写后语句
        Family::MySql | Family::Postgres | Family::H2 => vec![format!("EXPLAIN {sql}")],
        Family::Sqlite => vec![format!("EXPLAIN QUERY PLAN {sql}")],
        // 计划写进执行计划表（EXPLAIN_INSTANCE 等），再读回最近一次的算子
        Family::Db2 => vec![format!("EXPLAIN PLAN FOR {sql}"), DB2_EXPLAIN_READ.to_string()],
        Family::SqlServer => vec!["SET SHOWPLAN_ALL ON".to_string(), sql.to_string()],
        // SET EXPLAIN 写到服务器文件，读不回来；能力声明为不支持，界面不会发起。JDBC 没有通用写法
        Family::Informix | Family::Jdbc => vec![],
    }
}

/// Db2 最近一次 EXPLAIN 的算子，按树的顺序缩进。执行计划表不加模式名：按当前模式找，
/// 和 Db2 写入时按授权 ID 找的默认情况一致。递归部分不能写显式 JOIN … ON（SQL0345N），用逗号连接。
const DB2_EXPLAIN_READ: &str = "WITH i AS (SELECT EXPLAIN_REQUESTER, EXPLAIN_TIME, SOURCE_NAME, SOURCE_SCHEMA, SOURCE_VERSION \
 FROM EXPLAIN_INSTANCE ORDER BY EXPLAIN_TIME DESC FETCH FIRST 1 ROW ONLY), \
 o AS (SELECT o.* FROM EXPLAIN_OPERATOR o JOIN i ON o.EXPLAIN_REQUESTER = i.EXPLAIN_REQUESTER \
 AND o.EXPLAIN_TIME = i.EXPLAIN_TIME AND o.SOURCE_NAME = i.SOURCE_NAME AND o.SOURCE_SCHEMA = i.SOURCE_SCHEMA \
 AND o.SOURCE_VERSION = i.SOURCE_VERSION), \
 s AS (SELECT s.* FROM EXPLAIN_STREAM s JOIN i ON s.EXPLAIN_REQUESTER = i.EXPLAIN_REQUESTER \
 AND s.EXPLAIN_TIME = i.EXPLAIN_TIME AND s.SOURCE_NAME = i.SOURCE_NAME AND s.SOURCE_SCHEMA = i.SOURCE_SCHEMA \
 AND s.SOURCE_VERSION = i.SOURCE_VERSION), \
 t (id, lvl, path) AS (SELECT o.OPERATOR_ID, 0, CAST(RIGHT('00000' || VARCHAR(o.OPERATOR_ID), 5) AS VARCHAR(2000)) \
 FROM o WHERE o.OPERATOR_TYPE = 'RETURN' \
 UNION ALL SELECT s.SOURCE_ID, t.lvl + 1, t.path || '.' || RIGHT('00000' || VARCHAR(s.SOURCE_ID), 5) \
 FROM t, s WHERE s.TARGET_ID = t.id AND s.SOURCE_TYPE = 'O' AND t.lvl < 100) \
 SELECT REPEAT('  ', t.lvl) || TRIM(o.OPERATOR_TYPE) AS OPERATION, \
 (SELECT MAX(TRIM(s.OBJECT_SCHEMA) || '.' || TRIM(s.OBJECT_NAME)) FROM s WHERE s.TARGET_ID = o.OPERATOR_ID \
 AND s.SOURCE_TYPE = 'D') AS OBJECT, \
 o.OPERATOR_ID AS ID, DECIMAL(o.TOTAL_COST, 31, 2) AS TOTAL_COST, DECIMAL(o.IO_COST, 31, 2) AS IO_COST, \
 (SELECT MAX(s.STREAM_COUNT) FROM s WHERE s.SOURCE_ID = o.OPERATOR_ID AND s.SOURCE_TYPE = 'O') AS ROWS \
 FROM t JOIN o ON o.OPERATOR_ID = t.id ORDER BY t.path";

/// 生成执行计划之后无论成败都要执行的语句。
pub fn explain_cleanup(family: Family) -> Option<&'static str> {
    (family == Family::SqlServer).then_some("SET SHOWPLAN_ALL OFF")
}

/// 查询当前 schema 的语句，结果是一行一列；MySQL 没有选库时为 NULL。
pub fn current_schema(family: Family) -> &'static str {
    match family {
        Family::MySql => "SELECT DATABASE()",
        Family::Postgres => "SELECT current_schema()",
        Family::Oracle | Family::Dameng => "SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM DUAL",
        Family::SqlServer => "SELECT DB_NAME()",
        Family::Informix => "SELECT TRIM(DBINFO('dbname')) FROM sysmaster:sysdual",
        // CURRENT SCHEMA 是定长字符，带尾随空格
        Family::Db2 => "SELECT TRIM(CURRENT SCHEMA) FROM SYSIBM.SYSDUMMY1",
        Family::H2 => "SELECT CURRENT_SCHEMA",
        // 没有“当前库”：不带前缀的名字先找 temp，再找 main 和 ATTACH 的库
        Family::Sqlite => "SELECT 'main'",
        // 桥接进程用 Connection.getSchema() 回答
        Family::Jdbc => "--jdbc:current_schema",
    }
}

/// 切换当前 schema 的语句。名字总是加引号，按原样使用（不转大小写）。
pub fn set_schema(family: Family, schema: &str) -> String {
    let name = ident::quote_ident(family, schema);
    match family {
        Family::MySql | Family::SqlServer => format!("USE {name}"),
        Family::Postgres => format!("SET search_path TO {name}"),
        Family::Oracle | Family::Dameng => format!("ALTER SESSION SET CURRENT_SCHEMA = {name}"),
        Family::Db2 | Family::H2 => format!("SET SCHEMA {name}"),
        // 和 SQL Server 一样，会话的"当前 schema"是当前数据库
        Family::Informix => format!("DATABASE {name}"),
        // 不能切换；界面不会对 SQLite 发起切换（schema 选择器只用于补全和对象树定位）
        Family::Sqlite => "SELECT 1".to_string(),
        // 桥接进程用 Connection.setSchema() 切换（名字不加引号）
        Family::Jdbc => format!("--jdbc:set_schema {schema}"),
    }
}

/// 执行后可能改变当前 schema 的语句（按首个关键字判断），执行成功后要重新读取。
pub fn may_change_schema(keyword: &str) -> bool {
    matches!(keyword, "USE" | "SET" | "ALTER" | "DATABASE")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explain_statements() {
        assert_eq!(explain(Family::MySql, "SELECT 1"), ["EXPLAIN SELECT 1"]);
        assert_eq!(explain(Family::Postgres, "SELECT 1"), ["EXPLAIN SELECT 1"]);
        assert_eq!(explain(Family::Dameng, "SELECT 1"), ["EXPLAIN FOR SELECT 1"]);
        let o = explain(Family::Oracle, "SELECT 1 FROM DUAL");
        assert_eq!(o[0], "EXPLAIN PLAN FOR SELECT 1 FROM DUAL");
        assert!(o[1].contains("DBMS_XPLAN.DISPLAY"));
    }

    #[test]
    fn schema_statements_quote_names() {
        assert_eq!(set_schema(Family::MySql, "shop"), "USE `shop`");
        assert_eq!(set_schema(Family::MySql, "a`b"), "USE `a``b`");
        assert_eq!(set_schema(Family::Postgres, "Sales"), "SET search_path TO \"Sales\"");
        assert_eq!(set_schema(Family::Oracle, "HR"), "ALTER SESSION SET CURRENT_SCHEMA = \"HR\"");
        assert_eq!(set_schema(Family::Dameng, "x\"y"), "ALTER SESSION SET CURRENT_SCHEMA = \"x\"\"y\"");
        assert!(current_schema(Family::Oracle).contains("CURRENT_SCHEMA"));
        assert_eq!(set_schema(Family::SqlServer, "a]b"), "USE [a]]b]");
        assert_eq!(current_schema(Family::SqlServer), "SELECT DB_NAME()");
        assert_eq!(explain(Family::SqlServer, "SELECT 1"), ["SET SHOWPLAN_ALL ON", "SELECT 1"]);
        assert_eq!(explain_cleanup(Family::SqlServer), Some("SET SHOWPLAN_ALL OFF"));
        assert_eq!(explain_cleanup(Family::Postgres), None);
        assert!(may_change_schema("USE") && may_change_schema("ALTER") && !may_change_schema("SELECT"));
    }
}
