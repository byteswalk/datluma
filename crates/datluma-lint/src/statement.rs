//! SQL 语句检查的输入（规范检查做深 T6）：脚本按方言拆成单条语句，能解析的留下语法树。
//! 解析不了的语句只给按文字判断的规则（Oracle 专有写法）用，其余规则不报。

use datluma_dialect::{Dialect, Family};
use sqlparser::ast::Statement;
use sqlparser::dialect::{
    Dialect as SqlDialect, GenericDialect, MsSqlDialect, MySqlDialect, OracleDialect, PostgreSqlDialect,
    SQLiteDialect,
};
use sqlparser::parser::Parser;

/// 脚本里的一条语句。
#[derive(Debug, Clone)]
pub struct SqlStatement {
    /// 语句开头所在的行（从 1 起）。
    pub line: usize,
    pub text: String,
    /// 解析出的语法树；解析不了时为 None。
    pub ast: Option<Statement>,
}

impl SqlStatement {
    /// 问题的对象名：语句开头，压成一行，最多 60 个字符。
    pub fn label(&self) -> String {
        let flat = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut out: String = flat.chars().take(60).collect();
        if flat.chars().count() > 60 {
            out.push('…');
        }
        out
    }
}

fn parser_dialect(family: Family) -> Box<dyn SqlDialect> {
    match family {
        Family::MySql => Box::new(MySqlDialect {}),
        Family::Postgres => Box::new(PostgreSqlDialect {}),
        Family::Oracle | Family::Dameng => Box::new(OracleDialect {}),
        Family::SqlServer => Box::new(MsSqlDialect {}),
        Family::Sqlite => Box::new(SQLiteDialect {}),
        _ => Box::new(GenericDialect {}),
    }
}

/// 拆分并解析一段脚本。和执行脚本用同一个拆分器，行号一致。
pub fn parse_statements(dialect: &Dialect, text: &str) -> Vec<SqlStatement> {
    let primary = parser_dialect(dialect.family());
    dialect
        .split(text)
        .into_iter()
        .filter_map(|s| {
            let sql = s.text.trim();
            if sql.is_empty() || sql == "/" {
                return None;
            }
            // 一条只取一个语法树；拆分器已按分号切开，多出来的是方言差异造成的，不用
            let ast = Parser::parse_sql(primary.as_ref(), sql)
                .or_else(|_| Parser::parse_sql(&GenericDialect {}, sql))
                .ok()
                .and_then(|mut v| (!v.is_empty()).then(|| v.remove(0)));
            Some(SqlStatement { line: s.line, text: sql.to_string(), ast })
        })
        .collect()
}
