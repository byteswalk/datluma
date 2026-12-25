//! 数据迁移的语句（M5b 设计文档第 4、5 节）：按主键增量读取、计数、抽样、自增和序列的调整、达梦的显式写入自增列。
//! 只生成 SQL，不做 IO。

use datluma_core::schema::Sequence;
use datluma_core::{Result, Value};

use super::script::sequence_sql;
use crate::{Dialect, Family};

/// 读一张表：列、主键（为空时不排序、不能续传）、过滤条件（源库写法，原样放进 WHERE）。
#[derive(Debug, Clone, Copy)]
pub struct TableRead<'a> {
    pub schema: &'a str,
    pub table: &'a str,
    pub columns: &'a [String],
    pub key: &'a [String],
    pub filter: Option<&'a str>,
}

impl TableRead<'_> {
    fn idents(d: &Dialect, cols: &[String]) -> String {
        cols.iter().map(|c| d.ident(c)).collect::<Vec<_>>().join(", ")
    }

    fn filter(&self) -> Option<&str> {
        self.filter.map(str::trim).filter(|f| !f.is_empty())
    }

    fn base(&self, d: &Dialect) -> String {
        format!(
            "SELECT {} FROM {}",
            Self::idents(d, self.columns),
            d.qualified(Some(self.schema), self.table)
        )
    }

    /// 增量读取的查询：给出 `last`（上次位置的主键值）时只读主键大于它的行（参数见 `keyset_params`），按主键排序。
    pub fn select(&self, d: &Dialect, last: Option<&[Value]>) -> String {
        let mut sql = self.base(d);
        let mut conds = Vec::new();
        if let Some(f) = self.filter() {
            conds.push(format!("({f})"));
        }
        if let Some(last) = last.filter(|_| !self.key.is_empty()) {
            // 过滤条件中没有参数，主键条件的占位符从 1 开始
            conds.push(format!("({})", keyset(d, self.key, last)));
        }
        if !conds.is_empty() {
            sql += &format!(" WHERE {}", conds.join(" AND "));
        }
        if !self.key.is_empty() {
            sql += &format!(" ORDER BY {}", Self::idents(d, self.key));
        }
        sql
    }

    /// 行数：`SELECT COUNT(*) AS n FROM 表 [WHERE 过滤条件]`。
    pub fn count(&self, d: &Dialect) -> String {
        let mut sql = format!("SELECT COUNT(*) AS n FROM {}", d.qualified(Some(self.schema), self.table));
        if let Some(f) = self.filter() {
            sql += &format!(" WHERE ({f})");
        }
        sql
    }

    /// 抽样：按主键升序（`desc` 为 false）或降序取前 `limit` 行。
    pub fn sample(&self, d: &Dialect, desc: bool, limit: u64) -> String {
        let mut base = self.base(d);
        if let Some(f) = self.filter() {
            base += &format!(" WHERE ({f})");
        }
        let order = self
            .key
            .iter()
            .map(|c| format!("{}{}", d.ident(c), if desc { " DESC" } else { "" }))
            .collect::<Vec<_>>()
            .join(", ");
        d.paginate(&format!("{base} ORDER BY {order}"), 0, limit)
    }

    /// 按一批主键取行（数据比对）：`(k1 = ? AND k2 = ?) OR …`，不带过滤条件。参数是各行主键值依次展开
    /// （见 `keys_params`），`keys` 决定 PG 的类型转换。
    pub fn rows_by_keys(&self, d: &Dialect, keys: &[Vec<Value>]) -> String {
        format!("{} WHERE {}", self.base(d), self.key_conds(d, keys))
    }

    /// 按一批主键删除（历史数据归档）：条件与 `rows_by_keys` 相同，参数也是 `keys_params`。
    pub fn delete_by_keys(&self, d: &Dialect, keys: &[Vec<Value>]) -> String {
        format!(
            "DELETE FROM {} WHERE {}",
            d.qualified(Some(self.schema), self.table),
            self.key_conds(d, keys)
        )
    }

    fn key_conds(&self, d: &Dialect, keys: &[Vec<Value>]) -> String {
        let mut n = 0;
        keys.iter()
            .map(|row| {
                let ands = self
                    .key
                    .iter()
                    .zip(row)
                    .map(|(k, v)| {
                        n += 1;
                        format!("{} = {}", d.ident(k), placeholder(d, n, v))
                    })
                    .collect::<Vec<_>>()
                    .join(" AND ");
                format!("({ands})")
            })
            .collect::<Vec<_>>()
            .join(" OR ")
    }

    /// 按主键取一行（抽样比对时读目标），不带过滤条件。`key` 为参数（决定 PG 的类型转换）。
    pub fn row(&self, d: &Dialect, key: &[Value]) -> String {
        let cond = self
            .key
            .iter()
            .zip(key)
            .enumerate()
            .map(|(i, (k, v))| format!("{} = {}", d.ident(k), placeholder(d, i + 1, v)))
            .collect::<Vec<_>>()
            .join(" AND ");
        format!("{} WHERE {cond}", self.base(d))
    }
}

/// 占位符：PG 驱动不能直接绑定 NUMERIC 参数，精确小数按文本传、由数据库转换（与导入相同）。
/// 转换的写法见 `Dialect::decimal_param_cast`。
fn placeholder(d: &Dialect, n: usize, v: &Value) -> String {
    match v {
        Value::Decimal(t) => d.placeholder(n) + &d.decimal_param_cast(t),
        _ => d.placeholder(n),
    }
}

/// `(a > ?) OR (a = ? AND b > ?) OR …`：复合主键的"大于上次位置"，各库都支持的写法。
fn keyset(d: &Dialect, key: &[String], last: &[Value]) -> String {
    let mut n = 1;
    let mut ors = Vec::new();
    for i in 0..key.len() {
        let mut ands = Vec::new();
        for (j, k) in key.iter().enumerate().take(i + 1) {
            let op = if j == i { ">" } else { "=" };
            let v = last.get(j).unwrap_or(&Value::Null);
            ands.push(format!("{} {op} {}", d.ident(k), placeholder(d, n, v)));
            n += 1;
        }
        ors.push(format!("({})", ands.join(" AND ")));
    }
    ors.join(" OR ")
}

/// `rows_by_keys` 的参数。
pub fn keys_params(keys: &[Vec<Value>]) -> Vec<Value> {
    keys.iter().flatten().cloned().collect()
}

/// `keyset` 的参数：上次位置的主键值按占位符的顺序展开。
pub fn keyset_params(last: &[Value]) -> Vec<Value> {
    (0..last.len()).flat_map(|i| last[..=i].iter().cloned()).collect()
}

/// 达梦、SQL Server（含人大金仓的 SQL Server 模式）写入自增列前后的开关；其他库为 None（标识列都是
/// BY DEFAULT，可以直接写）。
pub fn identity_insert_sql(d: &Dialect, schema: &str, table: &str, on: bool) -> Option<String> {
    d.needs_identity_insert().then(|| {
        format!("SET IDENTITY_INSERT {} {}", d.qualified(Some(schema), table), if on { "ON" } else { "OFF" })
    })
}

/// 迁完数据后把自增列推到当前最大值之后。MySQL 系写入显式值时会自动推进计数器，达梦、SQL Server 在
/// `IDENTITY_INSERT` 下也会，都返回 None。
pub fn identity_reset_sql(d: &Dialect, schema: &str, table: &str, column: &str) -> Result<Option<String>> {
    let q = d.qualified(Some(schema), table);
    let c = d.ident(column);
    Ok(match d.family() {
        // 先转文本：人大金仓 V9R4 的 SQL Server 模式里 int 是自己的类型，不能直接转 int8
        Family::Postgres => Some(format!(
            "SELECT pg_catalog.setval({}, (COALESCE(MAX({c}), 0) + 1)::pg_catalog.text::pg_catalog.int8, false) FROM {q}",
            d.serial_sequence_expr(&q, column)?
        )),
        Family::Oracle => Some(format!(
            "ALTER TABLE {q} MODIFY ({c} GENERATED BY DEFAULT AS IDENTITY (START WITH LIMIT VALUE))"
        )),
        Family::Db2 => Some(d.db2_identity_restart(&q, column)),
        // 写入显式值不推进计数
        Family::H2 => Some(d.h2_identity_restart(&q, column)),
        // SQLite 的 rowid 自增总是取当前最大值加一
        Family::MySql
        | Family::Dameng
        | Family::SqlServer
        | Family::Informix
        | Family::Sqlite
        | Family::Jdbc => None,
    })
}

/// 读序列的下一个值的查询（一行一列 `n`）：PG 系由 `last_value`、`is_called` 算出；Oracle、达梦取 `LAST_NUMBER`
/// （带缓存时可能比实际的下一个值大，作为起点是安全的）；SQL Server 由 `current_value` 加步长算出（从未取过值时是起始值）。
/// GBase 8s 的目录里没有当前值，只能取一次 NEXTVAL，序列会前进一步。MySQL 系没有序列，返回 None。
pub fn sequence_next_sql(d: &Dialect, schema: &str, name: &str) -> Result<Option<String>> {
    Ok(match d.family() {
        Family::Postgres => Some(format!(
            "SELECT CASE WHEN is_called THEN last_value + 1 ELSE last_value END AS n FROM {}",
            d.qualified(Some(schema), name)
        )),
        Family::Oracle | Family::Dameng => Some(format!(
            "SELECT LAST_NUMBER AS n FROM ALL_SEQUENCES WHERE SEQUENCE_OWNER = {} AND SEQUENCE_NAME = {}",
            d.literal(&Value::String(schema.to_string()))?,
            d.literal(&Value::String(name.to_string()))?
        )),
        // last_used_value 是 2017 起才有的；更早的分不清“从未取过”和“只取过起始值”，按取过算，最多空一个号
        Family::SqlServer if d.version().is_some_and(|v| v < 140000) => Some(format!(
            "SELECT CAST(current_value AS bigint) + CAST(increment AS bigint) AS n \
             FROM sys.sequences WHERE object_id = OBJECT_ID({})",
            d.literal(&Value::String(d.qualified(Some(schema), name)))?
        )),
        Family::SqlServer => Some(format!(
            "SELECT CASE WHEN last_used_value IS NULL THEN CAST(start_value AS bigint) \
             ELSE CAST(current_value AS bigint) + CAST(increment AS bigint) END AS n \
             FROM sys.sequences WHERE object_id = OBJECT_ID({})",
            d.literal(&Value::String(d.qualified(Some(schema), name)))?
        )),
        Family::Informix => {
            Some(format!("SELECT {}.NEXTVAL AS n FROM sysmaster:sysdual", d.qualified(Some(schema), name)))
        }
        // NEXTCACHEFIRSTVALUE 是当前缓存用完后的第一个值，和 Oracle 的 LAST_NUMBER 一样作为起点是安全的
        Family::Db2 => Some(format!(
            "SELECT BIGINT(NEXTCACHEFIRSTVALUE) AS n FROM SYSCAT.SEQUENCES WHERE SEQSCHEMA = {} AND SEQNAME = {}",
            d.literal(&Value::String(schema.to_string()))?,
            d.literal(&Value::String(name.to_string()))?
        )),
        // BASE_VALUE 是下一个要给出的值
        Family::H2 => Some(format!(
            "SELECT BASE_VALUE AS n FROM INFORMATION_SCHEMA.SEQUENCES WHERE SEQUENCE_SCHEMA = {} AND SEQUENCE_NAME = {}",
            d.literal(&Value::String(schema.to_string()))?,
            d.literal(&Value::String(name.to_string()))?
        )),
        Family::MySql | Family::Sqlite | Family::Jdbc => None,
    })
}

/// 把目标序列推到 `next`：PG 系 `setval`；SQL Server `ALTER SEQUENCE … RESTART`；Oracle、达梦删掉后按原定义以 `next` 起始重建。
pub fn sequence_restart_sql(d: &Dialect, schema: &str, seq: &Sequence, next: &str) -> Result<Vec<String>> {
    let q = d.qualified(Some(schema), &seq.name);
    Ok(match d.family() {
        Family::Postgres => vec![format!("SELECT setval({}, {next}, false)", d.literal(&Value::String(q))?)],
        Family::Oracle | Family::Dameng => {
            let s = Sequence { start: Some(next.to_string()), ..seq.clone() };
            vec![format!("DROP SEQUENCE {q}"), sequence_sql(d, schema, &s)]
        }
        Family::SqlServer | Family::Informix | Family::Db2 | Family::H2 => {
            vec![format!("ALTER SEQUENCE {q} RESTART WITH {next}")]
        }
        Family::MySql | Family::Sqlite | Family::Jdbc => vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Variant;

    fn d(v: Variant) -> Dialect {
        Dialect::new(v)
    }

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    fn read<'a>(
        table: &'a str,
        cols: &'a [String],
        key: &'a [String],
        filter: Option<&'a str>,
    ) -> TableRead<'a> {
        TableRead { schema: if table == "T" { "APP" } else { "app" }, table, columns: cols, key, filter }
    }

    #[test]
    fn incremental_selects() {
        let (cols, id) = (s(&["id", "name"]), s(&["id"]));
        let pg = d(Variant::Postgres);
        assert_eq!(read("t", &cols, &id, None).select(&pg, None), "SELECT id, name FROM app.t ORDER BY id");
        assert_eq!(
            read("t", &cols, &id, Some("name <> 'x'")).select(&pg, Some(&[Value::Int(5)])),
            "SELECT id, name FROM app.t WHERE (name <> 'x') AND ((id > $1)) ORDER BY id"
        );
        // PG 的精确小数参数按文本传
        assert_eq!(
            read("t", &cols, &id, None).select(&pg, Some(&[Value::Decimal("5".into())])),
            "SELECT id, name FROM app.t WHERE ((id > $1::text::pg_catalog.numeric)) ORDER BY id"
        );
        let ora = d(Variant::Oracle);
        let ab = s(&["A", "B"]);
        assert_eq!(
            read("T", &ab, &ab, None).select(&ora, Some(&[Value::Int(1), Value::Int(2)])),
            "SELECT A, B FROM APP.T WHERE ((A > :1) OR (A = :2 AND B > :3)) ORDER BY A, B"
        );
        assert_eq!(
            read("t", &cols, &[], None).select(&d(Variant::MySql), Some(&[])),
            "SELECT id, name FROM app.t"
        );
        assert_eq!(
            keyset_params(&[Value::Int(1), Value::Int(2)]),
            vec![Value::Int(1), Value::Int(1), Value::Int(2)]
        );
    }

    #[test]
    fn counts_samples_and_rows() {
        let (my, id) = (d(Variant::MySql), s(&["id"]));
        assert_eq!(
            read("t", &id, &id, Some("x > 1")).count(&my),
            "SELECT COUNT(*) AS n FROM app.t WHERE (x > 1)"
        );
        assert_eq!(
            read("t", &id, &id, Some("x > 1")).sample(&my, true, 50),
            "SELECT id FROM app.t WHERE (x > 1) ORDER BY id DESC
LIMIT 50 OFFSET 0"
        );
        let ora = d(Variant::Oracle);
        let (oid, cols) = (s(&["ID"]), s(&["ID", "X"]));
        assert!(read("T", &oid, &oid, None).sample(&ora, false, 50).contains("FETCH NEXT 50 ROWS ONLY"));
        assert_eq!(
            read("T", &cols, &oid, Some("X > 1")).row(&ora, &[Value::Int(1)]),
            "SELECT ID, X FROM APP.T WHERE ID = :1"
        );
    }

    #[test]
    fn identity_and_sequences() {
        let pg = d(Variant::Postgres);
        assert_eq!(
            identity_reset_sql(&pg, "app", "t", "id").unwrap().unwrap(),
            "SELECT pg_catalog.setval(pg_catalog.pg_get_serial_sequence('app.t', 'id'), (COALESCE(MAX(id), 0) + 1)::pg_catalog.text::pg_catalog.int8, false) FROM app.t"
        );
        assert_eq!(
            identity_reset_sql(&d(Variant::Oracle), "APP", "T", "ID").unwrap().unwrap(),
            "ALTER TABLE APP.T MODIFY (ID GENERATED BY DEFAULT AS IDENTITY (START WITH LIMIT VALUE))"
        );
        assert_eq!(identity_reset_sql(&d(Variant::MySql), "db", "t", "id").unwrap(), None);
        assert_eq!(
            identity_insert_sql(&d(Variant::Dameng), "APP", "T", true).as_deref(),
            Some("SET IDENTITY_INSERT APP.T ON")
        );
        assert_eq!(identity_insert_sql(&pg, "app", "t", true), None);
        assert!(sequence_next_sql(&pg, "app", "s").unwrap().unwrap().contains("is_called"));
        let ms2016 = Dialect::new(crate::Variant::SqlServer).with_version(Some(130099));
        assert!(!sequence_next_sql(&ms2016, "dbo", "s").unwrap().unwrap().contains("last_used_value"));
        let seq = Sequence {
            name: "S".into(),
            start: Some("1".into()),
            increment: Some("1".into()),
            min_value: None,
            max_value: None,
            cycle: false,
            cache: Some(20),
        };
        let ora = d(Variant::Oracle);
        let sqls = sequence_restart_sql(&ora, "APP", &seq, "42").unwrap();
        assert_eq!(sqls[0], "DROP SEQUENCE APP.S");
        assert!(sqls[1].contains("START WITH 42"), "{}", sqls[1]);
        assert_eq!(
            sequence_restart_sql(&pg, "app", &Sequence { name: "s".into(), ..seq }, "42").unwrap(),
            ["SELECT setval('app.s', 42, false)"]
        );
    }

    #[test]
    fn rows_by_keys_matches_each_key_exactly() {
        let (cols, key) = (s(&["a", "b", "c"]), s(&["a", "b"]));
        let read = TableRead { schema: "app", table: "t", columns: &cols, key: &key, filter: Some("c > 1") };
        let keys = vec![
            vec![Value::Int(1), Value::String("x".into())],
            vec![Value::Int(2), Value::String("y".into())],
        ];
        assert_eq!(
            read.rows_by_keys(&d(Variant::Postgres), &keys),
            "SELECT a, b, c FROM app.t WHERE (a = $1 AND b = $2) OR (a = $3 AND b = $4)"
        );
        assert_eq!(
            read.rows_by_keys(&d(Variant::MySql), &keys[..1]),
            "SELECT a, b, c FROM app.t WHERE (a = ? AND b = ?)"
        );
        assert_eq!(keys_params(&keys).len(), 4);
    }

    #[test]
    fn delete_by_keys_ignores_filter() {
        let (cols, key) = (s(&["id", "v"]), s(&["id"]));
        let read = TableRead { schema: "app", table: "t", columns: &cols, key: &key, filter: Some("v < 9") };
        let keys = vec![vec![Value::Int(1)], vec![Value::Int(2)]];
        assert_eq!(
            read.delete_by_keys(&d(Variant::Postgres), &keys),
            "DELETE FROM app.t WHERE (id = $1) OR (id = $2)"
        );
        assert_eq!(
            read.delete_by_keys(&d(Variant::SqlServer), &keys[..1]),
            "DELETE FROM app.t WHERE (id = @P1)"
        );
    }
}
