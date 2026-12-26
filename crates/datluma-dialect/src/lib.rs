//! 方言层：不做任何 IO，只负责各数据库的语法差异——标识符与字面量、语句拆分、类型映射、SQL 生成。

mod browse;
mod changes;
pub mod compare;
mod ddl;
pub mod design;
mod dml;
pub mod ident;
mod import;
pub mod literal;
pub mod meta;
pub mod migrate;
mod namespace;
mod ops;
pub mod privilege;
mod recycle;
mod session;
mod split;
pub mod types;
mod variant;
mod version;

use datluma_core::{LogicalType, Result, Value};
use datluma_driver::{DriverId, ServerInfo};

pub use browse::{Direction, Relation, relations};
pub use changes::{ChangeStatement, RowChange, row_key};
pub use ddl::{DdlKind, ddl_text, normalize_ddl};
pub use dml::DmlTemplate;
pub use import::{ImportStatement, MAX_PARAMS_PER_STATEMENT, MAX_ROWS_PER_STATEMENT, WriteMode};
pub use namespace::{NamespaceCaps, NamespaceChange};
pub use ops::{OpsCategory, OpsQuery};
pub use recycle::{BinConflict, RecycleChoice, family_may_have_recyclebin, recyclebin_value_on};
pub use session::may_change_schema;
use split::split_with;
pub use split::{SqlStatement, StreamSplitter, split_statements};
pub use variant::{Compat, Family, Variant};
pub use version::parse_version;

use meta::{MetaArgs, MetaKey, MetaQuery, MetaRows};

/// 某个具体数据库的方言：变体、服务器版本和兼容模式。可以随意复制；所有方法都是纯计算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Dialect {
    variant: Variant,
    /// 编码后的服务器版本（见 `parse_version`），未知时为 None。人大金仓、openGauss 是所基于的 PG 版本。
    version: Option<u32>,
    compat: Compat,
    /// 数据库报告的出错位置按字节而不是字符计：openGauss 5.0 及以前。
    byte_positions: bool,
    /// TiDB、OceanBase 自己的产品版本（编码同 `version`）。`version` 是它们报告的 MySQL 版本
    /// （8.0.11、5.7.25），模板按它走 MySQL 分支。
    product_version: Option<u32>,
}

impl Dialect {
    /// 版本未知的方言：元数据模板按最新版本渲染。
    pub fn new(variant: Variant) -> Self {
        Self { variant, version: None, compat: Compat::Native, byte_positions: false, product_version: None }
    }

    pub fn with_version(self, version: Option<u32>) -> Self {
        Self { version, ..self }
    }

    /// 指定兼容模式；只有人大金仓、openGauss、GaussDB、达梦会是 `Oracle`，其他变体忽略。
    pub fn with_compat(self, compat: Compat) -> Self {
        match self.variant {
            Variant::Kingbase | Variant::OpenGauss | Variant::GaussDb | Variant::Dameng => {
                Self { compat, ..self }
            }
            _ => self,
        }
    }

    /// 根据驱动和服务器版本识别兼容库和版本号。
    pub fn detect(driver: DriverId, info: &ServerInfo) -> Self {
        let variant = Variant::detect(driver, info);
        // GBase 8a 的产品版本号（9.5）和 MySQL 无关；数据字典相当于 MySQL 5.1（没有 PARAMETERS、
        // GENERATION_EXPRESSION、DATETIME_PRECISION），按 5.1 走模板和表设计的版本分支。
        let version = if variant == Variant::Gbase8a { Some(50100) } else { parse_version(&info.version) };
        let d = Self::new(variant).with_version(version);
        // 版本号之后会换成所基于的 PG 版本（9.2.4），产品版本只在这里看得到
        let byte_positions =
            d.variant == Variant::OpenGauss && opengauss_major(&info.version).is_some_and(|m| m < 6);
        // `8.0.11-TiDB-v7.5.6`、`5.7.25-OceanBase_CE-v4.2.1.10`：产品版本在 `TiDB-v`、`OceanBase…-v` 之后
        let product_version = match d.variant {
            Variant::TiDb | Variant::OceanBase => {
                let v = &info.version;
                ["TiDB-v", "OceanBase"]
                    .iter()
                    .find_map(|m| v.find(m))
                    .and_then(|i| v[i..].find("-v").map(|j| i + j + 2))
                    .and_then(|k| parse_version(&v[k..]))
            }
            _ => None,
        };
        Self { byte_positions, product_version, ..d }
    }

    /// 出错位置是否按字节计（其余按字符计，都从 1 开始）。
    pub fn error_position_in_bytes(&self) -> bool {
        self.byte_positions
    }

    /// 还没有服务器信息时使用该驱动的基础方言。
    pub fn for_driver(driver: DriverId) -> Self {
        Self::new(Variant::base(driver))
    }

    /// 用 `MetaKey::VariantProbe` 的查询结果细化方言：
    /// - MySQL：`SHOW VARIABLES LIKE 'polardb_version'` 有结果即为 PolarDB；
    /// - 人大金仓、openGauss：`mode` 列给出兼容模式，`version_num` 列（`server_version_num`）给出所基于的
    ///   PG 版本，替换由产品版本号解析出的版本（人大金仓的 `V009R002` 会被解析成 9.2）；
    /// - 达梦：`mode` 列是 `COMPATIBLE_MODE`，2 为 Oracle 兼容。
    pub fn refine(self, probe: &MetaRows) -> Self {
        match self.variant {
            Variant::MySql if !probe.is_empty() => Self { variant: Variant::PolarDb, ..self },
            Variant::Kingbase | Variant::OpenGauss | Variant::GaussDb => match probe.iter().next() {
                Some(row) => {
                    let compat = Compat::from_mode(&row.str("mode").unwrap_or_default());
                    let version = row.int("version_num").and_then(pg_version_num).or(self.version);
                    Self { version, compat, ..self }
                }
                None => self,
            },
            Variant::Jdbc => {
                let quote = probe.iter().next().and_then(|r| r.str("quote"));
                let compat = if quote.as_deref() == Some("`") { Compat::MySql } else { Compat::Native };
                Self { compat, ..self }
            }
            Variant::Dameng => {
                let mode = probe.iter().next().and_then(|r| r.str("mode"));
                let compat = if mode.as_deref() == Some("2") { Compat::Oracle } else { Compat::Native };
                Self { compat, ..self }
            }
            _ => self,
        }
    }

    pub fn compat(&self) -> Compat {
        self.compat
    }

    /// 人大金仓、openGauss、GaussDB 的 Oracle 兼容模式，达梦的 `COMPATIBLE_MODE = 2`。
    pub fn oracle_mode(&self) -> bool {
        self.compat == Compat::Oracle
    }

    /// 往自增列写显式值前要 `SET IDENTITY_INSERT … ON`：达梦、SQL Server、人大金仓的 SQL Server 模式。
    pub fn needs_identity_insert(&self) -> bool {
        matches!(self.family(), Family::Dameng | Family::SqlServer) || self.compat == Compat::SqlServer
    }

    /// 连上并识别方言后在会话里执行的语句。GaussDB 的 A 模式按 `nls_date_format`（默认 `DD-MON-RR`）解析
    /// 日期，连 `DATE '2024-02-29'` 都会报错，导入、编辑和本工具生成的日期字面量都要用 ISO 格式。
    pub fn session_setup(&self) -> &'static [&'static str] {
        if self.variant == Variant::GaussDb && self.oracle_mode() {
            &["SET nls_date_format = 'YYYY-MM-DD HH24:MI:SS'"]
        } else {
            &[]
        }
    }

    pub fn version(&self) -> Option<u32> {
        self.version
    }

    /// TiDB、OceanBase 自己的产品版本；其他库为 None。
    pub fn product_version(&self) -> Option<u32> {
        self.product_version
    }

    pub fn variant(&self) -> Variant {
        self.variant
    }

    pub fn family(&self) -> Family {
        self.variant.family()
    }

    /// 括名字用的规则：通用 JDBC 的驱动用反引号时按 MySQL。
    fn quote_family(&self) -> Family {
        if self.family() == Family::Jdbc && self.compat == Compat::MySql {
            Family::MySql
        } else {
            self.family()
        }
    }

    pub fn quote_ident(&self, name: &str) -> String {
        ident::quote_ident(self.quote_family(), name)
    }

    pub fn ident(&self, name: &str) -> String {
        if self.quote_family() != self.family() {
            return self.quote_ident(name);
        }
        // 人大金仓的 SQL Server 模式另有 SQL Server 的保留字
        if self.compat == Compat::SqlServer && ident::is_reserved_word(Family::SqlServer, name) {
            return ident::quote_ident(self.family(), name);
        }
        ident::ident(self.family(), name)
    }

    /// `schema.name`，两部分各自按需加引号；schema 为空串时与 `None` 相同。
    pub fn qualified(&self, schema: Option<&str>, name: &str) -> String {
        match schema {
            Some(s) if !s.is_empty() => format!("{}.{}", self.ident(s), self.ident(name)),
            _ => self.ident(name),
        }
    }

    pub fn placeholder(&self, index: usize) -> String {
        ident::placeholder(self.family(), index)
    }

    /// PG 系参数里的精确小数按文本传、由数据库转换，这是接在占位符后的转换；不是 PG 系返回空串。
    /// 一般写 `pg_catalog.numeric`：人大金仓的 MySQL、SQL Server 模式把不带精度的 numeric 当整数。
    /// 人大金仓 V9R4 起 SQL Server 模式的 numeric 是自己的类型，不接受 `pg_catalog.numeric` 的赋值，
    /// SQL Server 模式按值本身的小数位写 `numeric(38, 小数位)`。
    pub fn decimal_param_cast(&self, text: &str) -> String {
        if self.family() != Family::Postgres {
            return String::new();
        }
        if self.compat == Compat::SqlServer {
            let digits = text.trim().trim_start_matches(['-', '+']);
            let (int, frac) = digits.split_once('.').unwrap_or((digits, ""));
            let numeric = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
            let (ok, int) = (numeric(int) && numeric(frac), int.trim_start_matches('0').len());
            if ok && int + frac.len() <= 38 {
                return format!("::text::numeric(38, {})", frac.len().min(38 - int));
            }
        }
        "::text::pg_catalog.numeric".to_string()
    }

    pub fn literal(&self, value: &Value) -> Result<String> {
        literal::literal(self.family(), value)
    }

    pub fn paginate(&self, sql: &str, offset: u64, limit: u64) -> String {
        if self.family() == Family::Oracle && self.oracle_release().is_some_and(|v| v < 120100) {
            return literal::paginate_rownum(sql, offset, limit);
        }
        if self.family() == Family::SqlServer && self.version.is_some_and(|v| v < 110000) {
            return literal::paginate_top(sql, offset, limit);
        }
        // 用反引号的 JDBC 来源（MySQL、Hive、Spark）不认 FETCH FIRST，按 LIMIT 写
        literal::paginate(self.quote_family(), sql, offset, limit)
    }

    pub fn split(&self, sql: &str) -> Vec<SqlStatement> {
        split_with(self.splitter(), sql)
    }

    /// 分块拆分用的拆分器：人大金仓、openGauss 的 Oracle 兼容模式另外识别 PL/SQL 块；人大金仓 SQL Server
    /// 模式的 T-SQL 过程（`CREATE PROCEDURE … AS BEGIN … END`）同样以独占一行的 `/` 结束。
    pub fn splitter(&self) -> StreamSplitter {
        let s = StreamSplitter::new(self.family());
        if self.oracle_mode() || self.compat == Compat::SqlServer { s.with_oracle_blocks() } else { s }
    }

    /// 用来判断 Oracle 功能的版本。OceanBase 的 Oracle 模式报告的是自己的版本号（如 4.4），不能和 Oracle 比。
    pub fn oracle_release(&self) -> Option<u32> {
        if self.variant == Variant::OceanBaseOracle { None } else { self.version }
    }

    /// 生成执行计划要依次执行的语句，最后一条的结果集是计划（见 `session::explain`）。
    pub fn explain(&self, sql: &str) -> Vec<String> {
        // OceanBase 的 Oracle 模式没有 EXPLAIN PLAN FOR，EXPLAIN 直接返回计划
        if self.variant == Variant::OceanBaseOracle {
            return vec![format!("EXPLAIN {sql}")];
        }
        session::explain(self.family(), sql)
    }

    /// 生成执行计划之后无论成败都要执行的语句（见 `session::explain`）。
    pub fn explain_cleanup(&self) -> Option<&'static str> {
        if self.variant == Variant::OceanBaseOracle {
            return None;
        }
        session::explain_cleanup(self.family())
    }

    /// 查询当前 schema 的语句，结果是一行一列。
    pub fn current_schema_sql(&self) -> &'static str {
        session::current_schema(self.family())
    }

    /// 切换当前 schema 的语句。
    pub fn set_schema_sql(&self, schema: &str) -> String {
        session::set_schema(self.family(), schema)
    }

    /// 在某个 schema 中执行生成的语句前要切换的语句（表设计器、迁移）。SQL Server 的会话"当前 schema"是库，
    /// 连接时已指定库（`Profile::in_catalog`），生成的语句都带架构名，不切换，返回 None。
    pub fn schema_switch_sql(&self, schema: &str) -> Option<String> {
        (!matches!(self.family(), Family::SqlServer | Family::Informix)).then(|| self.set_schema_sql(schema))
    }

    pub fn logical_type(&self, native: &str) -> LogicalType {
        types::logical_type(self.family(), native)
    }

    pub fn native_type(&self, logical: &LogicalType) -> String {
        // 达梦 Oracle 兼容模式下 DATE 带时分秒，建出来就是 TIMESTAMP(0)，直接这样写，读回的结构才和规划一致
        if self.variant == Variant::Dameng && self.oracle_mode() && *logical == LogicalType::Date {
            return "TIMESTAMP(0)".into();
        }
        // 人大金仓 SQL Server 模式的 timestamp 是行版本，不带时区的时间戳写 datetime2
        if self.compat == Compat::SqlServer
            && let LogicalType::Timestamp { tz: false, precision } = logical
        {
            return format!("datetime2({})", precision.unwrap_or(6).min(7));
        }
        types::native_type(self.family(), logical)
    }

    /// 该方言是否有这种元数据查询（如 MySQL 没有物化视图和同义词）。
    pub fn has_meta(&self, key: MetaKey) -> bool {
        !self.lacks_meta(key) && meta::sections(self.variant).contains_key(key.as_str())
    }

    /// 模板里有、但这个版本的服务器没有的元数据：SQL Server 2012 起才有序列；TiDB 8.0 以前没有
    /// `TIDB_CHECK_CONSTRAINTS`（7.5 的 information_schema 里没有任何 CHECK 视图，约束开关默认也是关的）。
    fn lacks_meta(&self, key: MetaKey) -> bool {
        match key {
            MetaKey::Sequences => {
                self.family() == Family::SqlServer && self.version.is_some_and(|v| v < 110000)
            }
            MetaKey::Checks => {
                self.variant == Variant::TiDb && self.product_version.is_some_and(|v| v < 80000)
            }
            _ => false,
        }
    }

    /// PG 系取列的自增序列的表达式。GaussDB 的 IDENTITY 列 `pg_get_serial_sequence` 取不到（返回 NULL），
    /// 要从 pg_depend 找（依赖类型 i）。
    pub fn serial_sequence_expr(&self, table: &str, column: &str) -> Result<String> {
        let (t, c) =
            (self.literal(&Value::String(table.into()))?, self.literal(&Value::String(column.into()))?);
        let serial = format!("pg_catalog.pg_get_serial_sequence({t}, {c})");
        if self.variant != Variant::GaussDb {
            return Ok(serial);
        }
        Ok(format!(
            "COALESCE({serial}, (SELECT pg_catalog.quote_ident(n.nspname) || '.' || pg_catalog.quote_ident(s.relname)              FROM pg_catalog.pg_depend d              JOIN pg_catalog.pg_class s ON s.oid = d.objid              JOIN pg_catalog.pg_namespace n ON n.oid = s.relnamespace              JOIN pg_catalog.pg_attribute a ON a.attrelid = d.refobjid AND a.attnum = d.refobjsubid              WHERE d.refobjid = {t}::regclass AND a.attname = {c} AND d.deptype = 'i' AND s.relkind IN ('S', 'L')              LIMIT 1))"
        ))
    }

    /// 查询结果交给 `meta` 之前的调整。GoldenDB 的触发器来自 `SHOW TRIGGERS`，列名不同。
    pub fn adapt_rows(&self, key: MetaKey, args: &MetaArgs, rows: MetaRows) -> MetaRows {
        if self.variant == Variant::GoldenDb && key == MetaKey::Triggers {
            return meta::goldendb_triggers(&rows, args.table.as_deref());
        }
        if self.variant == Variant::Gbase8a && key == MetaKey::RoutineSource {
            return meta::show_create_source(&rows);
        }
        rows
    }

    /// 生成元数据查询；该方言没有这种查询时返回 None。
    pub fn meta_query(&self, key: MetaKey, args: &MetaArgs) -> Result<Option<MetaQuery>> {
        if self.lacks_meta(key) {
            return Ok(None);
        }
        match meta::sections(self.variant).get(key.as_str()) {
            None => Ok(None),
            Some(t) => {
                let version = self.version.unwrap_or(u32::MAX);
                meta::render(key, t, self.family(), version, self.oracle_mode(), args).map(Some)
            }
        }
    }
}

/// 把 PG 的 `server_version_num`（10 起为 `major*10000 + minor`，之前为 `major*10000 + minor*100 + patch`）
/// 换成 `parse_version` 的编码。
fn pg_version_num(n: i64) -> Option<u32> {
    let n = u32::try_from(n).ok()?;
    let major = n / 10000;
    Some(if major >= 10 { major * 10000 + (n % 10000).min(99) * 100 } else { n })
}

/// 跨模块回归：各模块生成的 SQL 经 `Dialect::split` 必须仍是原样的一条语句。
/// openGauss 版本串（`(openGauss 5.0.0 build …)`、`(openGauss-lite 7.0.0 build …)`）里的产品主版本。
fn opengauss_major(version: &str) -> Option<u32> {
    let rest = version.split("openGauss").nth(1)?.trim_start_matches("-lite").trim_start();
    rest.split('.').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use datluma_core::schema::{Column, PrimaryKey, Table};
    use datluma_core::{ColumnType, LogicalType, Value};

    use super::*;

    const VARIANTS: [Variant; 4] = [Variant::MySql, Variant::Postgres, Variant::Oracle, Variant::Dameng];

    fn col(name: &str, comment: &str, auto: bool) -> Column {
        Column {
            name: name.into(),
            ordinal: 0,
            data_type: ColumnType {
                native: "VARCHAR(10)".into(),
                logical: LogicalType::VarChar { len: Some(10) },
            },
            nullable: true,
            default: None,
            comment: Some(comment.into()),
            auto_increment: auto,
            generated: None,
        }
    }

    /// 名字里带分号、注释符、`$$`、`q'[`、独占一行的 `/` 和中文的表。
    fn nasty_table() -> Table {
        let names = ["a;b", "c--d", "e$$f", "g q'[h", "i\n/\nj", "数览;--列", "k`l\"m'n"];
        let mut columns: Vec<Column> =
            names.iter().map(|n| col(n, "注释;--/*$$ q'[x]' \n/\n DELIMITER //", false)).collect();
        columns.push(col("auto;id", "", true));
        Table {
            name: "t;--$$q'[\n/\n表".into(),
            columns,
            primary_key: Some(PrimaryKey { name: None, columns: vec!["a;b".into(), "i\n/\nj".into()] }),
            ..Default::default()
        }
    }

    fn assert_single(d: &Dialect, sql: &str, what: &str) {
        let parts = d.split(sql);
        assert_eq!(parts.len(), 1, "{:?} {what} 被拆成 {} 条：{sql}", d.variant(), parts.len());
        assert_eq!(parts[0].text, sql, "{:?} {what}", d.variant());
        assert_eq!(&sql[parts[0].start..parts[0].end], sql, "{:?} {what} 范围", d.variant());
    }

    #[test]
    fn oceanbase_oracle_differs_from_oracle_in_explain_and_version() {
        let d = Dialect::new(Variant::OceanBaseOracle).with_version(Some(40402));
        assert_eq!(d.explain("SELECT 1 FROM DUAL"), ["EXPLAIN SELECT 1 FROM DUAL"]);
        assert_eq!(d.explain_cleanup(), None);
        assert_eq!(d.oracle_release(), None, "4.4 是 OceanBase 自己的版本号");
        assert_eq!(Dialect::new(Variant::Oracle).with_version(Some(120100)).oracle_release(), Some(120100));
    }

    #[test]
    fn generated_dml_splits_into_one_statement() {
        let t = nasty_table();
        for v in VARIANTS {
            let d = Dialect::new(v);
            for schema in [None, Some("s;--"), Some("hr\n/\n")] {
                let select = d.select_sql(schema, &t);
                assert_single(&d, &select, "select");
                assert_single(&d, &d.paginate(&select, 20, 10), "select 分页");
                assert_single(&d, &d.insert_sql(schema, &t).sql, "insert");
                assert_single(&d, &d.update_sql(schema, &t).unwrap().sql, "update");
                assert_single(&d, &d.delete_sql(schema, &t).unwrap().sql, "delete");
            }
        }
    }

    #[test]
    fn literals_embedded_in_select_split_into_one_statement() {
        let texts = ["\n/\n", "DELIMITER //", "$$;$$", "\\", "q'[;]'", "数览;--中文", "'; DROP TABLE t; --"];
        for v in VARIANTS {
            let d = Dialect::new(v);
            let mut all = Vec::new();
            for s in texts {
                let lit = d.literal(&Value::String(s.into())).unwrap();
                assert_single(&d, &format!("SELECT {lit}"), s);
                all.push(lit);
            }
            assert_single(&d, &format!("SELECT {}", all.join(", ")), "全部");
        }
    }

    #[test]
    fn detect_parses_server_version() {
        use datluma_driver::{DriverId, ServerInfo};
        let info = ServerInfo { product: "MySQL".into(), version: "8.0.16".into() };
        let d = Dialect::detect(DriverId::Mysql, &info);
        assert_eq!((d.variant(), d.version()), (Variant::MySql, Some(80016)));
        assert_eq!(Dialect::new(Variant::Oracle).version(), None);
        assert_eq!(Dialect::new(Variant::Oracle).with_version(Some(110200)).version(), Some(110200));
        assert_eq!(Variant::PolarDb.family(), Family::MySql);
    }
    #[test]
    fn gbase8a_uses_the_mysql_51_dictionary() {
        let info = ServerInfo { product: "MySQL".into(), version: "GBase 8a 9.5.3.28.12509af275af".into() };
        let d = Dialect::detect(DriverId::Mysql, &info);
        assert_eq!((d.variant(), d.version()), (Variant::Gbase8a, Some(50100)));
        let args = MetaArgs { schema: Some("s".into()), table: Some("t".into()), ..Default::default() };
        let cols = d.meta_query(MetaKey::Columns, &args).unwrap().unwrap().sql;
        assert!(!cols.contains("GENERATION_EXPRESSION"), "{cols}");
        let args = MetaArgs {
            schema: Some("s".into()),
            name: Some("p`1".into()),
            kind: Some("PROCEDURE".into()),
            ..Default::default()
        };
        let src = d.meta_query(MetaKey::RoutineSource, &args).unwrap().unwrap().sql;
        assert!(src.ends_with("\nSHOW CREATE PROCEDURE `s`.`p``1`"), "{src}");
        // 种类不是固定的几个词时不拼进 SQL
        let args = MetaArgs { kind: Some("PROCEDURE x".into()), ..args };
        let src = d.meta_query(MetaKey::RoutineSource, &args).unwrap().unwrap().sql;
        assert!(!src.contains("SHOW CREATE PROCEDURE"), "{src}");
        // MySQL 5.7 起仍读生成列
        let my = Dialect::new(Variant::MySql).with_version(Some(50744));
        assert!(
            my.meta_query(MetaKey::Columns, &MetaArgs { schema: Some("s".into()), ..Default::default() })
                .unwrap()
                .unwrap()
                .sql
                .contains("GENERATION_EXPRESSION")
        );
    }

    #[test]
    fn refine_finds_polardb() {
        let d = Dialect::new(Variant::MySql).with_version(Some(80016));
        let probe = MetaRows::new(
            vec!["Variable_name".into(), "Value".into()],
            vec![vec![Value::String("polardb_version".into()), Value::String("8.0.2.2.20".into())]],
        );
        assert_eq!(d.refine(&probe).variant(), Variant::PolarDb);
        assert_eq!(d.refine(&probe).version(), Some(80016));
        assert_eq!(d.refine(&MetaRows::default()).variant(), Variant::MySql);
        assert_eq!(Dialect::new(Variant::MariaDb).refine(&probe).variant(), Variant::MariaDb);
    }

    fn probe(mode: &str, version_num: &str) -> MetaRows {
        MetaRows::new(
            vec!["mode".into(), "version_num".into()],
            vec![vec![Value::String(mode.into()), Value::String(version_num.into())]],
        )
    }

    #[test]
    fn refine_reads_compat_mode_and_pg_version() {
        let kb = Dialect::new(Variant::Kingbase).with_version(Some(90200));
        let d = kb.refine(&probe("oracle", "120001"));
        assert_eq!((d.compat(), d.version()), (Compat::Oracle, Some(120100)));
        assert!(d.oracle_mode());
        assert_eq!(kb.refine(&probe("pg", "120001")).compat(), Compat::Native);
        assert_eq!(kb.refine(&probe("sqlserver", "120001")).compat(), Compat::SqlServer);
        assert_eq!(kb.refine(&probe("mysql", "120001")).compat(), Compat::Native);
        let og = Dialect::new(Variant::OpenGauss).with_version(Some(70000));
        let d = og.refine(&probe("A", "90204"));
        assert_eq!((d.compat(), d.version()), (Compat::Oracle, Some(90204)));
        assert_eq!(og.refine(&probe("PG", "90204")).compat(), Compat::Native);
        // 未适配的模式按原生处理；没有探测结果时保持原样
        assert_eq!(og.refine(&probe("B", "90204")).compat(), Compat::Native);
        assert_eq!(og.refine(&MetaRows::default()), og);
        // 其他变体不受探测结果影响
        let pg = Dialect::new(Variant::Postgres).with_version(Some(180000));
        assert_eq!(pg.refine(&probe("oracle", "120001")), pg);
        assert_eq!(pg.with_compat(Compat::Oracle).compat(), Compat::Native);
    }

    #[test]
    fn split_follows_compat_mode() {
        let sql = "CREATE PROCEDURE p AS BEGIN NULL; END;\n/\nSELECT 1";
        let kb = Dialect::new(Variant::Kingbase);
        assert_eq!(kb.with_compat(Compat::Oracle).split(sql).len(), 2);
        assert_eq!(kb.split(sql).len(), 3);
    }

    #[test]
    fn opengauss_5_reports_error_positions_in_bytes() {
        assert_eq!(opengauss_major("(openGauss 5.0.0 build ) compiled at 2023-04-18"), Some(5));
        assert_eq!(opengauss_major("(openGauss-lite 7.0.0 build 2397a86f) compiled"), Some(7));
        assert_eq!(opengauss_major("PostgreSQL 18.6"), None);
        let og = |v: &str| {
            Dialect::detect(
                DriverId::Postgres,
                &ServerInfo { product: "PostgreSQL".into(), version: v.into() },
            )
        };
        assert!(og("(openGauss 5.0.0 build ) compiled at 2023-04-18").error_position_in_bytes());
        assert!(!og("(openGauss-lite 6.0.6 build abb18fca) compiled").error_position_in_bytes());
    }

    #[test]
    fn dameng_compatible_mode_2_is_oracle() {
        let dm = Dialect::new(Variant::Dameng);
        assert!(dm.has_meta(MetaKey::VariantProbe));
        let ora = dm.refine(&probe("2", ""));
        assert!(ora.oracle_mode());
        assert_eq!(ora.native_type(&LogicalType::Date), "TIMESTAMP(0)");
        for mode in ["0", "3", "4", "7"] {
            let d = dm.refine(&probe(mode, ""));
            assert!(!d.oracle_mode(), "{mode}");
            assert_eq!(d.native_type(&LogicalType::Date), "DATE");
        }
    }

    #[test]
    fn compat_modes() {
        assert!(
            Compat::is_adapted_mode("A")
                && Compat::is_adapted_mode("pg")
                && Compat::is_adapted_mode("ORACLE")
        );
        assert!(Compat::is_adapted_mode("mysql"));
        assert!(Compat::is_adapted_mode("sqlserver") && !Compat::is_adapted_mode("B"));
        assert_eq!(pg_version_num(120001), Some(120100));
        assert_eq!(pg_version_num(180006), Some(180600));
        assert_eq!(pg_version_num(90204), Some(90204));
        assert!(Dialect::new(Variant::Kingbase).has_meta(MetaKey::VariantProbe));
        assert!(Dialect::new(Variant::OpenGauss).has_meta(MetaKey::VariantProbe));
    }

    #[test]
    fn gaussdb_finds_identity_sequences_in_pg_depend() {
        let pg = Dialect::new(Variant::Postgres).serial_sequence_expr("s.t", "id").unwrap();
        assert_eq!(pg, "pg_catalog.pg_get_serial_sequence('s.t', 'id')");
        let gauss = Dialect::new(Variant::GaussDb).serial_sequence_expr("s.t", "id").unwrap();
        assert!(gauss.starts_with("COALESCE(") && gauss.contains("d.deptype = 'i'"), "{gauss}");
    }

    /// 达梦 8.1.4 的 ALL_MVIEWS 没有 OWNER 列，引用它会让整棵表列表报 -2207。
    #[test]
    fn dameng_never_reads_the_owner_column_of_all_mviews() {
        let args = MetaArgs {
            schema: Some("S".into()),
            name: Some("V".into()),
            filter: Some("a".into()),
            ..Default::default()
        };
        for key in [MetaKey::Tables, MetaKey::MaterializedViews, MetaKey::ViewDefinition] {
            let q = Dialect::new(Variant::Dameng).meta_query(key, &args).unwrap().unwrap();
            assert!(q.sql.contains("ALL_MVIEWS m") && !q.sql.contains("m.OWNER"), "{}", q.sql);
        }
    }

    #[test]
    fn only_dameng_has_the_basic_tables_query() {
        let args = MetaArgs { schema: Some("S".into()), ..MetaArgs::default() };
        let q = Dialect::new(Variant::Dameng).meta_query(MetaKey::TablesBasic, &args).unwrap().unwrap();
        assert!(q.sql.contains("ALL_PART_TABLES") && !q.sql.contains("ALL_MVIEWS"), "{}", q.sql);
        let q = Dialect::new(Variant::Dameng).meta_query(MetaKey::IndexesBasic, &args).unwrap().unwrap();
        assert!(!q.sql.contains("ALL_IND_EXPRESSIONS"), "{}", q.sql);
        assert!(Dialect::new(Variant::Oracle).meta_query(MetaKey::TablesBasic, &args).unwrap().is_none());
    }

    #[test]
    fn meta_query_is_none_when_the_dialect_lacks_the_key() {
        let probe =
            Dialect::new(Variant::MySql).meta_query(MetaKey::VariantProbe, &MetaArgs::default()).unwrap();
        assert!(probe.unwrap().sql.contains("polardb_version"));
        assert!(Dialect::new(Variant::PolarDb).has_meta(MetaKey::VariantProbe));
        assert!(!Dialect::new(Variant::Postgres).has_meta(MetaKey::VariantProbe));
        let none =
            Dialect::new(Variant::Postgres).meta_query(MetaKey::VariantProbe, &MetaArgs::default()).unwrap();
        assert!(none.is_none());
    }

    #[test]
    fn generic_jdbc_asks_the_bridge_for_metadata() {
        let d = Dialect::new(Variant::Jdbc);
        let args = MetaArgs { schema: Some("APP".into()), table: Some("T_1".into()), ..Default::default() };
        let q = d.meta_query(MetaKey::Tables, &args).unwrap().unwrap();
        assert_eq!(q.sql, "--jdbc:tables schema=? table=?");
        assert_eq!(q.params, vec![Value::String("APP".into()), Value::String("T_1".into())]);
        let q =
            d.meta_query(MetaKey::Columns, &MetaArgs { schema: Some("APP".into()), ..Default::default() });
        assert_eq!(q.unwrap().unwrap().sql, "--jdbc:columns schema=?");
        // 浏览用不到的查询没有
        assert!(d.meta_query(MetaKey::Triggers, &args).unwrap().is_none());
        assert!(!d.has_meta(MetaKey::Sequences));
    }

    #[test]
    fn sqlserver_before_2017_and_2012() {
        let args = MetaArgs { schema: Some("dbo".into()), ..MetaArgs::default() };
        let triggers = |v| {
            let d = Dialect::new(Variant::SqlServer).with_version(v);
            d.meta_query(MetaKey::Triggers, &args).unwrap().unwrap().sql
        };
        assert!(triggers(Some(140000)).contains("STRING_AGG"));
        assert!(triggers(None).contains("STRING_AGG"));
        let old = triggers(Some(130099));
        assert!(old.contains("FOR XML PATH") && !old.contains("STRING_AGG"), "{old}");

        let sql = "SELECT a FROM t ORDER BY a";
        let r2 = Dialect::new(Variant::SqlServer).with_version(Some(105099));
        assert_eq!(r2.paginate(sql, 0, 5), "SELECT TOP (5) a FROM t ORDER BY a");
        // 2012 以前没有序列
        assert!(!r2.has_meta(MetaKey::Sequences));
        assert!(r2.meta_query(MetaKey::Sequences, &args).unwrap().is_none());
        assert!(Dialect::new(Variant::SqlServer).with_version(Some(110000)).has_meta(MetaKey::Sequences));
        let d2012 = Dialect::new(Variant::SqlServer).with_version(Some(110000));
        assert!(d2012.paginate(sql, 0, 5).ends_with("FETCH NEXT 5 ROWS ONLY"));
    }

    #[test]
    fn tidb_before_8_has_no_check_constraint_view() {
        let detect = |v: &str| {
            Dialect::detect(DriverId::Mysql, &ServerInfo { product: "MySQL".into(), version: v.into() })
        };
        let old = detect("8.0.11-TiDB-v7.5.6");
        assert_eq!(old.variant(), Variant::TiDb);
        assert!(!old.has_meta(MetaKey::Checks));
        assert!(old.meta_query(MetaKey::Checks, &MetaArgs::default()).unwrap().is_none());
        // 其余模板仍按它报告的 MySQL 8.0.11 走
        assert_eq!(old.version(), Some(80011));
        assert!(detect("8.0.11-TiDB-v8.5.8").has_meta(MetaKey::Checks));
        assert!(Dialect::new(Variant::TiDb).has_meta(MetaKey::Checks));
        let ob = detect("5.7.25-OceanBase_CE-v4.2.1.10");
        assert_eq!((ob.variant(), ob.product_version()), (Variant::OceanBase, Some(40201)));
        assert_eq!(detect("8.0.11-TiDB-v7.5.6").product_version(), Some(70506));
    }

    #[test]
    fn decimal_param_cast_keeps_scale_in_sqlserver_mode() {
        let pg = Dialect::new(Variant::Kingbase);
        assert_eq!(pg.decimal_param_cast("12.345"), "::text::pg_catalog.numeric");
        let ss = Dialect::new(Variant::Kingbase).with_compat(Compat::SqlServer);
        assert_eq!(ss.compat(), Compat::SqlServer);
        assert_eq!(ss.decimal_param_cast("-12.345"), "::text::numeric(38, 3)");
        assert_eq!(ss.decimal_param_cast("007"), "::text::numeric(38, 0)");
        // 超过 38 位、NaN 退回 pg_catalog.numeric
        assert_eq!(ss.decimal_param_cast(&"9".repeat(39)), "::text::pg_catalog.numeric");
        assert_eq!(ss.decimal_param_cast("NaN"), "::text::pg_catalog.numeric");
        assert_eq!(Dialect::new(Variant::MySql).decimal_param_cast("1.5"), "");
    }

    #[test]
    fn postgres_10_has_no_include_columns() {
        let args = MetaArgs { schema: Some("public".into()), ..MetaArgs::default() };
        let indexes = |v| {
            let d = Dialect::new(Variant::Postgres).with_version(Some(v));
            d.meta_query(MetaKey::Indexes, &args).unwrap().unwrap().sql
        };
        assert!(!indexes(102300).contains("<= i.indnkeyatts"));
        assert!(indexes(110000).contains("<= i.indnkeyatts"));
    }

    #[test]
    fn generic_jdbc_writes_standard_sql() {
        let d = Dialect::new(Variant::Jdbc);
        // 不知道大小写怎样折叠：总是加引号
        assert_eq!(d.qualified(Some("app"), "Orders"), "\"app\".\"Orders\"");
        assert_eq!(
            d.paginate("SELECT 1 FROM t", 0, 100),
            "SELECT 1 FROM t
FETCH FIRST 100 ROWS ONLY"
        );
        assert_eq!(
            d.paginate("SELECT 1 FROM t", 200, 100),
            "SELECT 1 FROM t
OFFSET 200 ROWS FETCH NEXT 100 ROWS ONLY"
        );
        assert_eq!(d.literal(&Value::Bytes(vec![1, 171])).unwrap(), "X'01AB'");
        assert_eq!(d.literal(&Value::String("it's".into())).unwrap(), "'it''s'");
    }

    #[test]
    fn generic_jdbc_follows_the_driver_quote_string() {
        let d = Dialect::new(Variant::Jdbc);
        assert_eq!(
            d.meta_query(MetaKey::VariantProbe, &MetaArgs::default()).unwrap().unwrap().sql,
            "--jdbc:quote"
        );
        let quote = |q: &str| MetaRows::new(vec!["quote".into()], vec![vec![Value::String(q.into())]]);
        assert_eq!(d.refine(&quote("\"")).compat(), Compat::Native);
        let bt = d.refine(&quote("`"));
        assert_eq!(bt.compat(), Compat::MySql);
        assert_eq!(bt.qualified(Some("shop"), "order"), "`shop`.`order`");
        assert_eq!(
            bt.paginate("SELECT 1 FROM t", 200, 100),
            "SELECT 1 FROM t
LIMIT 100 OFFSET 200"
        );
        // 字面量仍按标准写法
        assert_eq!(bt.literal(&Value::Bytes(vec![1, 171])).unwrap(), "X'01AB'");
    }
}
