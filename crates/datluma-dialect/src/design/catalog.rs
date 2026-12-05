//! 设计器用的类型目录和方言能力（M3 设计文档 3.6、4.1 节）：前端据此给出类型下拉、启用长度和小数位、
//! 禁用库不支持的选项。

use serde::Serialize;

use crate::{Compat, Dialect, Family, Variant};

/// 类型的参数形式。`Length` 也用于时间类型的小数秒精度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TypeParams {
    None,
    Length,
    PrecisionScale,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TypeEntry {
    pub name: &'static str,
    pub params: TypeParams,
    /// 长度可选按 BYTE 还是 CHAR 计（Oracle、达梦的字符类型）。
    pub char_unit: bool,
}

/// 设计器可用的功能。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DesignCaps {
    /// 能调整已有列的顺序、在指定位置加列（MySQL 家族）。不能时这些改动要重建表。
    pub reorder: bool,
    /// 支持检查约束（MySQL 8.0.16 以前只解析不执行）。
    pub checks: bool,
    pub descending_index: bool,
    /// 支持生成列（人大金仓的 SQL Server 模式没有）。
    pub generated: bool,
    /// 表和列有注释（SQLite 没有）。
    pub comments: bool,
    /// 能建自增列（Oracle 12c 起才有标识列）。
    pub auto_increment: bool,
    /// 外键可选的动作；空表示不支持这一项（如 Oracle 没有 ON UPDATE）。
    pub on_delete: Vec<&'static str>,
    pub on_update: Vec<&'static str>,
    /// 可选的索引方法，第一个是默认值。
    pub index_methods: Vec<&'static str>,
    pub types: Vec<TypeEntry>,
}

const fn t(name: &'static str, params: TypeParams) -> TypeEntry {
    TypeEntry { name, params, char_unit: false }
}

const fn c(name: &'static str) -> TypeEntry {
    TypeEntry { name, params: TypeParams::Length, char_unit: true }
}

use TypeParams::{Length as L, None as N, PrecisionScale as P};

const MYSQL_TYPES: &[TypeEntry] = &[
    t("TINYINT", N),
    t("SMALLINT", N),
    t("MEDIUMINT", N),
    t("INT", N),
    t("BIGINT", N),
    t("DECIMAL", P),
    t("FLOAT", N),
    t("DOUBLE", N),
    t("BIT", L),
    t("CHAR", L),
    t("VARCHAR", L),
    t("TINYTEXT", N),
    t("TEXT", N),
    t("MEDIUMTEXT", N),
    t("LONGTEXT", N),
    t("BINARY", L),
    t("VARBINARY", L),
    t("TINYBLOB", N),
    t("BLOB", N),
    t("MEDIUMBLOB", N),
    t("LONGBLOB", N),
    t("DATE", N),
    t("TIME", L),
    t("DATETIME", L),
    t("TIMESTAMP", L),
    t("YEAR", N),
    t("JSON", N),
];

/// GBase 8a：没有 JSON、ENUM、SET、无符号和空间类型，时间类型不带小数秒。
const GBASE8A_TYPES: &[TypeEntry] = &[
    t("TINYINT", N),
    t("SMALLINT", N),
    t("MEDIUMINT", N),
    t("INT", N),
    t("BIGINT", N),
    t("DECIMAL", P),
    t("FLOAT", N),
    t("DOUBLE", N),
    t("BIT", L),
    t("CHAR", L),
    t("VARCHAR", L),
    t("TINYTEXT", N),
    t("TEXT", N),
    t("MEDIUMTEXT", N),
    t("LONGTEXT", N),
    t("BINARY", L),
    t("VARBINARY", L),
    t("TINYBLOB", N),
    t("BLOB", N),
    t("MEDIUMBLOB", N),
    t("LONGBLOB", N),
    t("DATE", N),
    t("TIME", N),
    t("DATETIME", N),
    t("TIMESTAMP", N),
    t("YEAR", N),
];

/// Db2：字符长度按字节计（库默认的字符串单位）；读回的列可能写成 `VARCHAR(10 CODEUNITS32)`，不改类型时原样保留。
const DB2_TYPES: &[TypeEntry] = &[
    t("SMALLINT", N),
    t("INTEGER", N),
    t("BIGINT", N),
    t("DECIMAL", P),
    t("DECFLOAT", L),
    t("REAL", N),
    t("DOUBLE", N),
    t("BOOLEAN", N),
    t("CHAR", L),
    t("VARCHAR", L),
    t("CLOB", L),
    t("GRAPHIC", L),
    t("VARGRAPHIC", L),
    t("DBCLOB", L),
    t("BINARY", L),
    t("VARBINARY", L),
    t("BLOB", L),
    t("DATE", N),
    t("TIME", N),
    t("TIMESTAMP", L),
    t("XML", N),
];

/// H2 2.x：字符长度按字符计；TIMESTAMP、TIME 的长度是小数秒位数。
const H2_TYPES: &[TypeEntry] = &[
    t("TINYINT", N),
    t("SMALLINT", N),
    t("INTEGER", N),
    t("BIGINT", N),
    t("NUMERIC", P),
    t("DECFLOAT", L),
    t("REAL", N),
    t("DOUBLE PRECISION", N),
    t("BOOLEAN", N),
    t("CHAR", L),
    t("VARCHAR", L),
    t("VARCHAR_IGNORECASE", L),
    t("CLOB", N),
    t("BINARY", L),
    t("VARBINARY", L),
    t("BLOB", N),
    t("DATE", N),
    t("TIME", L),
    t("TIMESTAMP", L),
    t("TIMESTAMP WITH TIME ZONE", N),
    t("UUID", N),
    t("JSON", N),
];

const POSTGRES_TYPES: &[TypeEntry] = &[
    t("smallint", N),
    t("integer", N),
    t("bigint", N),
    t("numeric", P),
    t("real", N),
    t("double precision", N),
    t("boolean", N),
    t("char", L),
    t("varchar", L),
    t("text", N),
    t("bytea", N),
    t("date", N),
    t("time", L),
    t("timetz", L),
    t("timestamp", L),
    t("timestamptz", L),
    t("interval", N),
    t("json", N),
    t("jsonb", N),
    t("uuid", N),
    t("inet", N),
    t("xml", N),
];

/// 人大金仓、openGauss 的 Oracle 兼容模式另外可选的 Oracle 风格类型（DATE 带时间）。
/// 人大金仓 SQL Server 模式：timestamp 是行版本，换成 datetime2 等 SQL Server 的类型。
/// SQLite：名字只决定亲和性，列出常用写法。
const SQLITE_TYPES: &[TypeEntry] = &[
    t("INTEGER", N),
    t("REAL", N),
    t("TEXT", N),
    t("BLOB", N),
    t("NUMERIC", P),
    t("BOOLEAN", N),
    t("VARCHAR", L),
    t("CHAR", L),
    t("DATE", N),
    t("DATETIME", N),
    t("JSON", N),
];

const PG_SQLSERVER_MODE_TYPES: &[TypeEntry] = &[
    t("datetime2", L),
    t("datetime", N),
    t("nvarchar", L),
    t("nchar", L),
    t("uniqueidentifier", N),
    t("bit", N),
    t("tinyint", N),
    t("money", N),
];

const PG_ORACLE_MODE_TYPES: &[TypeEntry] =
    &[t("NUMBER", P), t("VARCHAR2", L), t("NVARCHAR2", L), t("CLOB", N), t("BLOB", N), t("DATE", N)];

const ORACLE_TYPES: &[TypeEntry] = &[
    t("NUMBER", P),
    t("INTEGER", N),
    t("FLOAT", L),
    t("BINARY_FLOAT", N),
    t("BINARY_DOUBLE", N),
    c("CHAR"),
    c("VARCHAR2"),
    t("NCHAR", L),
    t("NVARCHAR2", L),
    t("CLOB", N),
    t("NCLOB", N),
    t("BLOB", N),
    t("RAW", L),
    t("DATE", N),
    t("TIMESTAMP", L),
    t("TIMESTAMP WITH TIME ZONE", L),
    t("TIMESTAMP WITH LOCAL TIME ZONE", L),
    t("INTERVAL YEAR TO MONTH", N),
    t("INTERVAL DAY TO SECOND", N),
];

const DAMENG_TYPES: &[TypeEntry] = &[
    t("TINYINT", N),
    t("SMALLINT", N),
    t("INT", N),
    t("BIGINT", N),
    t("NUMBER", P),
    t("DECIMAL", P),
    t("FLOAT", N),
    t("DOUBLE", N),
    t("BIT", N),
    c("CHAR"),
    c("VARCHAR"),
    c("VARCHAR2"),
    t("TEXT", N),
    t("CLOB", N),
    t("BLOB", N),
    t("BINARY", L),
    t("VARBINARY", L),
    t("DATE", N),
    t("TIME", L),
    t("TIMESTAMP", L),
    t("DATETIME", L),
    t("TIMESTAMP WITH TIME ZONE", L),
];

/// SQL Server：长度可写 MAX 的类型在设计器里按长度填写（M6b 再细化）。
const GBASE_TYPES: &[TypeEntry] = &[
    t("SMALLINT", N),
    t("INT", N),
    t("BIGINT", N),
    t("SERIAL", N),
    t("BIGSERIAL", N),
    t("DECIMAL", P),
    t("MONEY", P),
    t("SMALLFLOAT", N),
    t("FLOAT", N),
    t("CHAR", L),
    t("VARCHAR", L),
    t("NCHAR", L),
    t("NVARCHAR", L),
    t("LVARCHAR", L),
    t("TEXT", N),
    t("BYTE", N),
    t("CLOB", N),
    t("BLOB", N),
    t("DATE", N),
    t("DATETIME YEAR TO SECOND", N),
    t("DATETIME YEAR TO FRACTION(3)", N),
    t("BOOLEAN", N),
];

const SQLSERVER_TYPES: &[TypeEntry] = &[
    t("BIT", N),
    t("TINYINT", N),
    t("SMALLINT", N),
    t("INT", N),
    t("BIGINT", N),
    t("DECIMAL", P),
    t("NUMERIC", P),
    t("MONEY", N),
    t("REAL", N),
    t("FLOAT", N),
    t("CHAR", L),
    t("VARCHAR", L),
    t("NCHAR", L),
    t("NVARCHAR", L),
    t("BINARY", L),
    t("VARBINARY", L),
    t("DATE", N),
    t("TIME", L),
    t("DATETIME", N),
    t("DATETIME2", L),
    t("DATETIMEOFFSET", L),
    t("UNIQUEIDENTIFIER", N),
    t("XML", N),
];

impl Dialect {
    pub fn design_caps(&self) -> DesignCaps {
        let v = self.version().unwrap_or(u32::MAX);
        let auto_increment =
            !(self.family() == Family::Oracle && self.oracle_release().is_some_and(|r| r < 120100));
        // GBase 8a：没有外键、检查约束（接受但不执行）、生成列，索引只有单列的 HASH 索引
        if self.variant() == Variant::Gbase8a {
            return DesignCaps {
                reorder: true,
                auto_increment,
                checks: false,
                comments: true,
                generated: false,
                descending_index: false,
                on_delete: Vec::new(),
                on_update: Vec::new(),
                index_methods: vec!["HASH"],
                types: GBASE8A_TYPES.to_vec(),
            };
        }
        match self.family() {
            Family::MySql => DesignCaps {
                reorder: true,
                auto_increment,
                // MySQL 8.0.16、MariaDB 10.2 起执行检查约束；OceanBase 报告 5.7 但执行检查约束；
                // TiDB 默认只解析不执行（tidb_enable_check_constraint 关闭）
                checks: match self.variant() {
                    Variant::MariaDb => v >= 100200,
                    Variant::OceanBase => true,
                    Variant::TiDb => false,
                    _ => v >= 80016,
                },
                // MySQL 8.0、MariaDB 10.8 起支持降序索引，更早的接受 DESC 但按升序建；TiDB、OceanBase 也是
                comments: !matches!(self.family(), Family::Sqlite),
                generated: true,
                descending_index: match self.variant() {
                    Variant::MariaDb => v >= 100800,
                    Variant::TiDb | Variant::OceanBase => false,
                    _ => v >= 80000,
                },
                on_delete: vec!["RESTRICT", "CASCADE", "SET NULL", "NO ACTION"],
                on_update: vec!["RESTRICT", "CASCADE", "SET NULL", "NO ACTION"],
                index_methods: match self.variant() {
                    Variant::TiDb => vec!["BTREE"],
                    Variant::OceanBase => vec!["BTREE", "FULLTEXT"],
                    _ => vec!["BTREE", "HASH", "FULLTEXT", "SPATIAL"],
                },
                types: MYSQL_TYPES.to_vec(),
            },
            Family::Postgres => DesignCaps {
                reorder: false,
                auto_increment,
                checks: true,
                comments: !matches!(self.family(), Family::Sqlite),
                generated: self.compat() != Compat::SqlServer,
                descending_index: true,
                on_delete: vec!["NO ACTION", "RESTRICT", "CASCADE", "SET NULL", "SET DEFAULT"],
                on_update: vec!["NO ACTION", "RESTRICT", "CASCADE", "SET NULL", "SET DEFAULT"],
                index_methods: match self.variant() {
                    Variant::OpenGauss => vec!["BTREE", "HASH", "GIN", "GIST"],
                    _ => vec!["BTREE", "HASH", "GIN", "GIST", "BRIN", "SPGIST"],
                },
                types: if self.oracle_mode() {
                    POSTGRES_TYPES.iter().chain(PG_ORACLE_MODE_TYPES).cloned().collect()
                } else if self.compat() == Compat::SqlServer {
                    POSTGRES_TYPES
                        .iter()
                        .filter(|e| e.name != "timestamp")
                        .chain(PG_SQLSERVER_MODE_TYPES)
                        .cloned()
                        .collect()
                } else {
                    POSTGRES_TYPES.to_vec()
                },
            },
            Family::Oracle | Family::Dameng => DesignCaps {
                reorder: false,
                auto_increment,
                checks: true,
                comments: !matches!(self.family(), Family::Sqlite),
                generated: true,
                descending_index: self.variant() != Variant::OceanBaseOracle,
                on_delete: vec!["NO ACTION", "CASCADE", "SET NULL"],
                on_update: vec![],
                index_methods: vec!["NORMAL", "BITMAP"],
                types: if self.family() == Family::Oracle { ORACLE_TYPES } else { DAMENG_TYPES }.to_vec(),
            },
            Family::SqlServer => DesignCaps {
                reorder: false,
                auto_increment,
                checks: true,
                comments: !matches!(self.family(), Family::Sqlite),
                generated: true,
                descending_index: true,
                on_delete: vec!["NO ACTION", "CASCADE", "SET NULL", "SET DEFAULT"],
                on_update: vec!["NO ACTION", "CASCADE", "SET NULL", "SET DEFAULT"],
                index_methods: vec!["NONCLUSTERED", "CLUSTERED"],
                types: SQLSERVER_TYPES.to_vec(),
            },
            Family::Informix => DesignCaps {
                reorder: false,
                auto_increment,
                checks: true,
                comments: !matches!(self.family(), Family::Sqlite),
                generated: true,
                descending_index: true,
                on_delete: vec!["NO ACTION", "CASCADE"],
                on_update: vec!["NO ACTION"],
                index_methods: vec!["NORMAL"],
                types: GBASE_TYPES.to_vec(),
            },
            // ON UPDATE 只有 RESTRICT、NO ACTION；不能调整列的顺序
            Family::Db2 => DesignCaps {
                reorder: false,
                auto_increment: true,
                checks: true,
                comments: true,
                generated: true,
                descending_index: true,
                on_delete: vec!["NO ACTION", "RESTRICT", "CASCADE", "SET NULL"],
                on_update: vec!["NO ACTION", "RESTRICT"],
                index_methods: vec!["NORMAL", "CLUSTER", "EXCLUDE NULL KEYS"],
                types: DB2_TYPES.to_vec(),
            },
            // 不能调整列的顺序；外键动作齐全
            Family::H2 => DesignCaps {
                reorder: false,
                auto_increment: true,
                checks: true,
                comments: true,
                generated: true,
                descending_index: true,
                on_delete: vec!["NO ACTION", "RESTRICT", "CASCADE", "SET NULL", "SET DEFAULT"],
                on_update: vec!["NO ACTION", "RESTRICT", "CASCADE", "SET NULL", "SET DEFAULT"],
                index_methods: vec!["NORMAL", "HASH"],
                types: H2_TYPES.to_vec(),
            },
            // 表设计器在 M10b 实现；多数改动要重建表。JDBC 连接没有表设计器，给出同样的能力也不会用到
            Family::Sqlite | Family::Jdbc => DesignCaps {
                reorder: false,
                auto_increment: true,
                checks: true,
                comments: !matches!(self.family(), Family::Sqlite),
                generated: true,
                descending_index: true,
                on_delete: vec!["NO ACTION", "RESTRICT", "CASCADE", "SET NULL", "SET DEFAULT"],
                on_update: vec!["NO ACTION", "RESTRICT", "CASCADE", "SET NULL", "SET DEFAULT"],
                index_methods: vec![],
                types: SQLITE_TYPES.to_vec(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::Compat;

    #[test]
    fn caps_follow_family_and_version() {
        let mysql57 = Dialect::new(Variant::MySql).with_version(Some(50744)).design_caps();
        assert!(mysql57.reorder && !mysql57.checks && !mysql57.descending_index);
        let mysql8 = Dialect::new(Variant::MySql).with_version(Some(80040)).design_caps();
        assert!(mysql8.checks && mysql8.descending_index);
        let maria = Dialect::new(Variant::MariaDb).with_version(Some(100411)).design_caps();
        assert!(maria.checks && !maria.descending_index);
        let maria1011 = Dialect::new(Variant::MariaDb).with_version(Some(101106)).design_caps();
        assert!(maria1011.descending_index);
        let pg = Dialect::new(Variant::Kingbase).design_caps();
        assert!(!pg.reorder && pg.on_update.contains(&"SET DEFAULT"));
        assert!(pg.types.iter().any(|t| t.name == "jsonb"));
        let ora = Dialect::new(Variant::Oracle).design_caps();
        assert!(ora.on_update.is_empty());
        let varchar2 = ora.types.iter().find(|t| t.name == "VARCHAR2").unwrap();
        assert_eq!((varchar2.params, varchar2.char_unit), (TypeParams::Length, true));
        let tidb = Dialect::new(Variant::TiDb).with_version(Some(80011)).design_caps();
        assert!(tidb.reorder && !tidb.checks && !tidb.descending_index && tidb.index_methods == ["BTREE"]);
        let ob = Dialect::new(Variant::OceanBase).with_version(Some(50725)).design_caps();
        assert!(ob.checks && !ob.descending_index);
        let kb = Dialect::new(Variant::Kingbase).with_compat(Compat::Oracle).design_caps();
        assert!(kb.types.iter().any(|t| t.name == "VARCHAR2") && kb.types.iter().any(|t| t.name == "jsonb"));
        let kb_pg = Dialect::new(Variant::Kingbase).design_caps();
        assert!(!kb_pg.types.iter().any(|t| t.name == "VARCHAR2"));
        assert!(kb_pg.generated && kb_pg.types.iter().any(|t| t.name == "timestamp"));
        // SQL Server 模式：timestamp 是行版本，没有生成列
        let kb_ms = Dialect::new(Variant::Kingbase).with_compat(Compat::SqlServer).design_caps();
        assert!(!kb_ms.generated);
        assert!(!kb_ms.types.iter().any(|t| t.name == "timestamp"));
        assert!(kb_ms.types.iter().any(|t| t.name == "datetime2"));
        assert!(!Dialect::new(Variant::OpenGauss).design_caps().index_methods.contains(&"BRIN"));
        let dm = Dialect::new(Variant::Dameng).design_caps();
        assert!(dm.types.iter().any(|t| t.name == "VARCHAR" && t.char_unit));
    }

    #[test]
    fn every_catalog_type_parses_to_a_known_logical_type() {
        use datluma_core::LogicalType;
        for v in
            [Variant::MySql, Variant::Postgres, Variant::Oracle, Variant::Dameng, Variant::Db2, Variant::H2]
        {
            let d = Dialect::new(v);
            for t in d.design_caps().types {
                let native = match t.params {
                    TypeParams::None => t.name.to_string(),
                    TypeParams::Length => format!("{}(10)", t.name),
                    TypeParams::PrecisionScale => format!("{}(10,2)", t.name),
                };
                // 文本、二进制的若干大类型和 PG 的 inet、xml 等映射为 Other 是允许的；只检查不会 panic 且数值类型正确
                let logical = d.logical_type(&native);
                if matches!(t.name, "DECIMAL" | "NUMBER" | "numeric") {
                    assert!(matches!(logical, LogicalType::Decimal { .. }), "{v:?} {native} → {logical:?}");
                }
            }
        }
    }
}
