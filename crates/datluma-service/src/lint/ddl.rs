//! DDL 脚本作为检查来源（规范检查做深 T1）：不连库，把建表脚本解析成结构模型。
//!
//! 先按方言拆成单条语句（与执行脚本相同的拆分器，行号也从这里来），再逐条处理：
//! 建表、改表加约束或列、建索引、`COMMENT ON`、建序列交给 `sqlparser`；视图、过程、函数、包、触发器、同义词
//! 只认名字（用正则，PL/SQL 块 `sqlparser` 多半解析不了）；DML、DROP、GRANT 等跳过。
//! Oracle 系的存储子句（`TABLESPACE`、`STORAGE (…)`、`PCTFREE` 等）解析失败时去掉再试，仍失败的记为未识别。
//! 达梦用 Oracle 语法解析，金仓、openGauss 等 PG 系用 PG 语法。

use std::collections::BTreeMap;
use std::sync::LazyLock;

use datluma_core::schema::{
    CheckConstraint, Column, ForeignKey, Index, IndexColumn, PrimaryKey, Routine, RoutineKind, Schema,
    Sequence, Synonym, Table, Trigger, UniqueConstraint, View,
};
use datluma_core::{ColumnType, LogicalType};
use datluma_dialect::{Dialect, Family};
use regex::Regex;
use serde::{Deserialize, Serialize};
use sqlparser::ast::{
    AlterTableOperation, ColumnDef, ColumnOption, CommentDef, CommentObject, CreateTableOptions, Ident,
    IdentityPropertyKind, ObjectName, OrderBySort, SqlOption, Statement, TableConstraint,
};
use sqlparser::dialect::{
    Dialect as SqlDialect, GenericDialect, MsSqlDialect, MySqlDialect, OracleDialect, PostgreSqlDialect,
    SQLiteDialect,
};
use sqlparser::parser::Parser;
use sqlparser::tokenizer::Token;

/// 脚本文本的长度上限（字节）。
pub const SCRIPT_MAX: usize = 5 * 1024 * 1024;

/// 未识别语句最多保留几条（界面展开看前几条）。
const FAILED_KEEP: usize = 20;

/// 解析概况，存进检查记录，结果页顶部显示。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptParse {
    /// 语句总数。
    pub statements: usize,
    /// 识别并用上的结构语句数。
    pub recognized: usize,
    /// 不涉及结构、直接跳过的语句数（DML、DROP、GRANT 等）。
    pub skipped: usize,
    /// 结构语句但解析失败的条数。
    pub failed_count: usize,
    /// 前几条解析失败的语句。
    pub failed: Vec<ScriptFailure>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptFailure {
    pub line: usize,
    /// 语句开头（最多 200 字符）。
    pub text: String,
    pub error: String,
}

/// 解析结果：按模式分组的结构（脚本里没写模式的对象在空名的组里）、表所在的行号。
#[derive(Debug, Default)]
pub struct ParsedScript {
    pub schemas: BTreeMap<String, Schema>,
    /// 模式 → 表名 → 建表语句所在行。
    pub lines: BTreeMap<String, BTreeMap<String, usize>>,
    pub parse: ScriptParse,
}

static HEAD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?is)^\s*(?:CREATE|ALTER|COMMENT)\b(?:\s+OR\s+REPLACE)?(?:\s+OR\s+ALTER)?(?:\s+(?:NON)?EDITIONABLE)?(?:\s+(?:GLOBAL|LOCAL|PRIVATE|PUBLIC|UNIQUE|CLUSTERED|NONCLUSTERED|BITMAP|FORCE|NOFORCE|MATERIALIZED|TEMPORARY|TEMP|UNLOGGED|DEFINER\s*=\s*\S+|ALGORITHM\s*=\s*\w+|SQL\s+SECURITY\s+\w+))*\s+(TABLE|INDEX|SEQUENCE|VIEW|PROCEDURE|FUNCTION|TRIGGER|PACKAGE\s+BODY|PACKAGE|SYNONYM|ON|TYPE|SCHEMA|DATABASE|USER|ROLE|TABLESPACE|DIRECTORY|EXTENSION|DOMAIN|PROC)\b",
    )
    .expect("正则")
});

/// `CREATE … <种类> [模式.]名字`：取名字（可带引号、方括号、反引号）。
static NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?is)^\s*CREATE\b.*?\b(?:VIEW|PROCEDURE|PROC|FUNCTION|TRIGGER|PACKAGE\s+BODY|PACKAGE|SYNONYM)\s+(?:IF\s+NOT\s+EXISTS\s+)?((?:(?:"[^"]+"|`[^`]+`|\[[^\]]+\]|[\w$#]+)\s*\.\s*)?(?:"[^"]+"|`[^`]+`|\[[^\]]+\]|[\w$#]+))"#,
    )
    .expect("正则")
});

static TRIGGER_ON: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?is)\b(BEFORE|AFTER|INSTEAD\s+OF|FOR)\b\s*(.*?)\bON\s+((?:(?:"[^"]+"|`[^`]+`|\[[^\]]+\]|[\w$#]+)\s*\.\s*)?(?:"[^"]+"|`[^`]+`|\[[^\]]+\]|[\w$#]+))"#,
    )
    .expect("正则")
});

static SYNONYM_FOR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)\bFOR\s+((?:(?:"[^"]+"|[\w$#]+)\s*\.\s*)?(?:"[^"]+"|[\w$#]+))(?:\s*@\s*([\w$#.]+))?"#)
        .expect("正则")
});

static VIEW_AS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)\bAS\b\s*(.*)$").expect("正则"));

/// Oracle 系的物理存储子句：解析失败时去掉再试。
static STORAGE: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?is)\bSTORAGE\s*\((?:[^()]|\([^()]*\))*\)",
        r"(?is)\bLOB\s*\([^)]*\)\s*STORE\s+AS\s+(?:SECUREFILE|BASICFILE)?\s*(?:[\w$#]+)?\s*(?:\((?:[^()]|\([^()]*\))*\))?",
        r"(?is)\bUSING\s+INDEX\b(?:\s+(?:TABLESPACE\s+[\w$#]+|PCTFREE\s+\d+|INITRANS\s+\d+|MAXTRANS\s+\d+|COMPUTE\s+STATISTICS|ENABLE|LOGGING|NOLOGGING))*",
        r#"(?is)\bTABLESPACE\s+(?:"[^"]+"|[\w$#]+)"#,
        r"(?is)\b(?:PCTFREE|PCTUSED|INITRANS|MAXTRANS|PCTINCREASE|FREELISTS|FREELIST\s+GROUPS)\s+\d+",
        r"(?is)\b(?:NOCOMPRESS|COMPRESS(?:\s+FOR\s+\w+)?|LOGGING|NOLOGGING|NOCACHE|NOPARALLEL|MONITORING|NOMONITORING|SEGMENT\s+CREATION\s+(?:IMMEDIATE|DEFERRED)|ENABLE\s+ROW\s+MOVEMENT|DISABLE\s+ROW\s+MOVEMENT|ENABLE|DISABLE|NOVALIDATE|VALIDATE)\b",
        r"(?is)\bPARALLEL\s*(?:\d+)?",
        r"(?is)\bCACHE\b",
        r"(?is)\b(?:NON)?CLUSTERED\b",
    ]
    .iter()
    .map(|p| Regex::new(p).expect("正则"))
    .collect()
});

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

/// 解析一段脚本。
pub fn parse_script(dialect: &Dialect, text: &str) -> ParsedScript {
    let mut b = Builder { dialect, family: dialect.family(), out: ParsedScript::default() };
    for stmt in dialect.split(text) {
        let sql = stmt.text.trim();
        if sql.is_empty() || sql == "/" {
            continue;
        }
        b.out.parse.statements += 1;
        match b.statement(sql, stmt.line) {
            Outcome::Used => b.out.parse.recognized += 1,
            Outcome::Skipped => b.out.parse.skipped += 1,
            Outcome::Failed(error) => {
                b.out.parse.failed_count += 1;
                if b.out.parse.failed.len() < FAILED_KEEP {
                    b.out.parse.failed.push(ScriptFailure {
                        line: stmt.line,
                        text: sql.chars().take(200).collect(),
                        error,
                    });
                }
            }
        }
    }
    let mut out = b.out;
    for s in out.schemas.values_mut() {
        for t in &mut s.tables {
            for (i, c) in t.columns.iter_mut().enumerate() {
                c.ordinal = i as u32 + 1;
            }
        }
    }
    out
}

enum Outcome {
    Used,
    Skipped,
    Failed(String),
}

struct Builder<'a> {
    dialect: &'a Dialect,
    family: Family,
    out: ParsedScript,
}

impl Builder<'_> {
    fn statement(&mut self, sql: &str, line: usize) -> Outcome {
        let Some(head) = HEAD.captures(sql) else { return Outcome::Skipped };
        let kind = head[1].to_ascii_uppercase();
        let kind = kind.split_whitespace().collect::<Vec<_>>().join(" ");
        match kind.as_str() {
            "TABLE" | "INDEX" | "SEQUENCE" | "ON" => self.parsed(sql, line),
            "VIEW" => self.named(sql, Named::View),
            "PROCEDURE" | "PROC" => self.named(sql, Named::Routine(RoutineKind::Procedure)),
            "FUNCTION" => self.named(sql, Named::Routine(RoutineKind::Function)),
            "PACKAGE" => self.named(sql, Named::Routine(RoutineKind::Package)),
            "PACKAGE BODY" => self.named(sql, Named::Routine(RoutineKind::PackageBody)),
            "TRIGGER" => self.named(sql, Named::Trigger),
            "SYNONYM" => self.named(sql, Named::Synonym),
            _ => Outcome::Skipped,
        }
    }

    /// 交给 sqlparser 的语句；失败时去掉存储子句再试，再换通用语法试。
    fn parsed(&mut self, sql: &str, line: usize) -> Outcome {
        let primary = parser_dialect(self.family);
        let first = match Parser::parse_sql(primary.as_ref(), sql) {
            Ok(stmts) => return self.apply_all(stmts, line),
            Err(e) => e.to_string(),
        };
        let stripped = STORAGE.iter().fold(sql.to_string(), |s, re| re.replace_all(&s, " ").into_owned());
        if let Ok(stmts) = Parser::parse_sql(primary.as_ref(), &stripped) {
            return self.apply_all(stmts, line);
        }
        if let Ok(stmts) = Parser::parse_sql(&GenericDialect {}, &stripped) {
            return self.apply_all(stmts, line);
        }
        Outcome::Failed(first)
    }

    fn apply_all(&mut self, stmts: Vec<Statement>, line: usize) -> Outcome {
        let mut used = false;
        for s in stmts {
            used |= self.apply(s, line);
        }
        if used { Outcome::Used } else { Outcome::Skipped }
    }

    /// 标识符按家族折叠大小写：不带引号的名字 Oracle 系转大写，PG 系转小写，其他原样。
    fn ident(&self, id: &Ident) -> String {
        if id.quote_style.is_some() {
            return id.value.clone();
        }
        match self.family {
            Family::Oracle | Family::Dameng | Family::Db2 | Family::H2 => id.value.to_uppercase(),
            Family::Postgres => id.value.to_lowercase(),
            _ => id.value.clone(),
        }
    }

    /// 对象名拆成（模式，名字）；只取最后两段。
    fn object(&self, name: &ObjectName) -> (String, String) {
        let parts: Vec<String> = name.0.iter().filter_map(|p| p.as_ident()).map(|i| self.ident(i)).collect();
        match parts.as_slice() {
            [] => (String::new(), String::new()),
            [n] => (String::new(), n.clone()),
            [.., s, n] => (s.clone(), n.clone()),
        }
    }

    fn schema(&mut self, name: &str) -> &mut Schema {
        self.out
            .schemas
            .entry(name.to_string())
            .or_insert_with(|| Schema { name: name.to_string(), ..Default::default() })
    }

    /// 找表：写了模式的只在该模式里找；没写的先找空名的组，再找唯一含这张表的模式。
    fn table_mut(&mut self, schema: &str, name: &str) -> Option<&mut Table> {
        let key = if !schema.is_empty() || self.has_table("", name) {
            schema.to_string()
        } else {
            self.out
                .schemas
                .iter()
                .find(|(_, s)| s.tables.iter().any(|t| t.name == name))
                .map(|(k, _)| k.clone())?
        };
        self.out.schemas.get_mut(&key)?.tables.iter_mut().find(|t| t.name == name)
    }

    fn has_table(&self, schema: &str, name: &str) -> bool {
        self.out.schemas.get(schema).is_some_and(|s| s.tables.iter().any(|t| t.name == name))
    }

    fn apply(&mut self, stmt: Statement, line: usize) -> bool {
        match stmt {
            Statement::CreateTable(ct) => {
                let (schema, name) = self.object(&ct.name);
                let mut table = Table { name: name.clone(), ..Default::default() };
                for col in &ct.columns {
                    self.column(&mut table, col);
                }
                for c in &ct.constraints {
                    self.constraint(&mut table, c);
                }
                table.comment =
                    ct.comment.as_ref().map(comment_text).or_else(|| table_option_comment(&ct.table_options));
                let s = self.schema(&schema);
                s.tables.retain(|t| t.name != name);
                s.tables.push(table);
                self.out.lines.entry(schema).or_default().insert(name, line);
                true
            }
            Statement::AlterTable(at) => {
                let (schema, name) = self.object(&at.name);
                let mut cols = Vec::new();
                let mut cons = Vec::new();
                for op in at.operations {
                    match op {
                        AlterTableOperation::AddColumn { column_def, .. } => cols.push(column_def),
                        AlterTableOperation::AddConstraint { constraint, .. } => cons.push(constraint),
                        _ => {}
                    }
                }
                if cols.is_empty() && cons.is_empty() {
                    return false;
                }
                let Some(mut table) = self.table_mut(&schema, &name).cloned() else { return false };
                for c in &cols {
                    self.column(&mut table, c);
                }
                for c in &cons {
                    self.constraint(&mut table, c);
                }
                if let Some(t) = self.table_mut(&schema, &name) {
                    *t = table;
                }
                true
            }
            Statement::CreateIndex(ci) => {
                let (schema, table) = self.object(&ci.table_name);
                let name = ci.name.as_ref().map(|n| self.object(n).1).unwrap_or_default();
                let columns = ci
                    .columns
                    .iter()
                    .map(|c| IndexColumn {
                        name: expr_name(self, &c.column.expr),
                        descending: matches!(c.column.options.sort, Some(OrderBySort::Desc)),
                    })
                    .collect();
                let method = ci.using.as_ref().map(|u| u.to_string());
                let Some(t) = self.table_mut(&schema, &table) else { return false };
                t.indexes.push(Index { name, columns, unique: ci.unique, method });
                true
            }
            Statement::Comment { object_type, object_name, comment, .. } => {
                let parts: Vec<String> =
                    object_name.0.iter().filter_map(|p| p.as_ident()).map(|i| self.ident(i)).collect();
                let comment = comment.filter(|c| !c.is_empty());
                match object_type {
                    CommentObject::Table => {
                        let (schema, name) = self.object(&object_name);
                        let Some(t) = self.table_mut(&schema, &name) else { return false };
                        t.comment = comment;
                        true
                    }
                    CommentObject::Column => {
                        let (schema, table, column) = match parts.as_slice() {
                            [.., s, t, c] => (s.clone(), t.clone(), c.clone()),
                            [t, c] => (String::new(), t.clone(), c.clone()),
                            _ => return false,
                        };
                        let Some(t) = self.table_mut(&schema, &table) else { return false };
                        let Some(c) = t.columns.iter_mut().find(|c| c.name == column) else { return false };
                        c.comment = comment;
                        true
                    }
                    _ => false,
                }
            }
            Statement::CreateSequence { name, .. } => {
                let (schema, name) = self.object(&name);
                let s = self.schema(&schema);
                s.sequences.push(Sequence {
                    name,
                    start: None,
                    increment: None,
                    min_value: None,
                    max_value: None,
                    cycle: false,
                    cache: None,
                });
                true
            }
            _ => false,
        }
    }

    fn column(&self, table: &mut Table, def: &ColumnDef) {
        let native = def.data_type.to_string();
        let upper = native.to_ascii_uppercase();
        let mut col = Column {
            name: self.ident(&def.name),
            ordinal: 0,
            data_type: ColumnType { logical: decimal_scale(self.dialect.logical_type(&native)), native },
            nullable: true,
            default: None,
            comment: None,
            auto_increment: matches!(
                upper.as_str(),
                "SERIAL" | "BIGSERIAL" | "SMALLSERIAL" | "SERIAL4" | "SERIAL8" | "SERIAL2"
            ),
            generated: None,
        };
        let mut pk = false;
        let mut unique = false;
        for opt in &def.options {
            match &opt.option {
                ColumnOption::NotNull => col.nullable = false,
                ColumnOption::Null => col.nullable = true,
                ColumnOption::Default(e) => col.default = Some(e.to_string()),
                ColumnOption::Comment(c) => col.comment = Some(c.clone()).filter(|c| !c.is_empty()),
                ColumnOption::PrimaryKey(_) => {
                    pk = true;
                    col.nullable = false;
                }
                ColumnOption::Unique(_) => unique = true,
                ColumnOption::ForeignKey(fk) => {
                    let (rs, rt) = self.object(&fk.foreign_table);
                    table.foreign_keys.push(ForeignKey {
                        name: opt.name.as_ref().map(|n| self.ident(n)),
                        columns: vec![col.name.clone()],
                        ref_schema: (!rs.is_empty()).then_some(rs),
                        ref_table: rt,
                        ref_columns: fk.referred_columns.iter().map(|i| self.ident(i)).collect(),
                        on_delete: fk.on_delete.as_ref().map(|a| a.to_string()),
                        on_update: fk.on_update.as_ref().map(|a| a.to_string()),
                    });
                }
                ColumnOption::Check(c) => table.checks.push(CheckConstraint {
                    name: opt.name.as_ref().map(|n| self.ident(n)),
                    expression: c.expr.to_string(),
                }),
                ColumnOption::Identity(IdentityPropertyKind::Identity(_) | IdentityPropertyKind::Autoincrement(_)) => {
                    col.auto_increment = true
                }
                ColumnOption::Generated { sequence_options, generation_expr, .. } => match generation_expr {
                    Some(e) => col.generated = Some(e.to_string()),
                    None => {
                        let _ = sequence_options;
                        col.auto_increment = true;
                        col.nullable = false;
                    }
                },
                ColumnOption::DialectSpecific(tokens)
                    if tokens.iter().any(|t| matches!(t, Token::Word(w) if w.value.eq_ignore_ascii_case("AUTO_INCREMENT") || w.value.eq_ignore_ascii_case("AUTOINCREMENT"))) =>
                {
                    col.auto_increment = true;
                }
                _ => {}
            }
        }
        let name = col.name.clone();
        table.columns.retain(|c| c.name != name);
        table.columns.push(col);
        if pk {
            table.primary_key = Some(PrimaryKey { name: None, columns: vec![name.clone()] });
        }
        if unique {
            table.uniques.push(UniqueConstraint { name: None, columns: vec![name] });
        }
    }

    fn constraint(&self, table: &mut Table, c: &TableConstraint) {
        let name = |n: &Option<Ident>| n.as_ref().map(|n| self.ident(n));
        match c {
            TableConstraint::PrimaryKey(pk) => {
                let columns: Vec<String> =
                    pk.columns.iter().map(|c| expr_name(self, &c.column.expr)).collect();
                for col in &mut table.columns {
                    if columns.contains(&col.name) {
                        col.nullable = false;
                    }
                }
                table.primary_key = Some(PrimaryKey { name: name(&pk.name), columns });
            }
            TableConstraint::Unique(u) => table.uniques.push(UniqueConstraint {
                name: name(&u.name),
                columns: u.columns.iter().map(|c| expr_name(self, &c.column.expr)).collect(),
            }),
            TableConstraint::ForeignKey(fk) => {
                let (rs, rt) = self.object(&fk.foreign_table);
                table.foreign_keys.push(ForeignKey {
                    name: name(&fk.name),
                    columns: fk.columns.iter().map(|i| self.ident(i)).collect(),
                    ref_schema: (!rs.is_empty()).then_some(rs),
                    ref_table: rt,
                    ref_columns: fk.referred_columns.iter().map(|i| self.ident(i)).collect(),
                    on_delete: fk.on_delete.as_ref().map(|a| a.to_string()),
                    on_update: fk.on_update.as_ref().map(|a| a.to_string()),
                });
            }
            TableConstraint::Check(ch) => {
                table.checks.push(CheckConstraint { name: name(&ch.name), expression: ch.expr.to_string() })
            }
            TableConstraint::Index(ix) => table.indexes.push(Index {
                name: name(&ix.name).unwrap_or_default(),
                columns: ix
                    .columns
                    .iter()
                    .map(|c| IndexColumn {
                        name: expr_name(self, &c.column.expr),
                        descending: matches!(c.column.options.sort, Some(OrderBySort::Desc)),
                    })
                    .collect(),
                unique: false,
                method: ix.index_type.as_ref().map(|t| t.to_string()),
            }),
            _ => {}
        }
    }

    /// 只认名字的对象。
    fn named(&mut self, sql: &str, kind: Named) -> Outcome {
        let Some(cap) = NAME.captures(sql) else { return Outcome::Failed("name not found".into()) };
        let (schema, name) = self.split_name(&cap[1]);
        match kind {
            Named::View => {
                let definition = VIEW_AS.captures(sql).map(|c| c[1].trim().to_string());
                self.schema(&schema).views.push(View { name, comment: None, definition, columns: vec![] });
            }
            Named::Routine(kind) => {
                self.schema(&schema).routines.push(Routine { name, kind, source: Some(sql.to_string()) });
            }
            Named::Synonym => {
                let Some(f) = SYNONYM_FOR.captures(sql) else {
                    return Outcome::Failed("FOR not found".into());
                };
                let (ts, tn) = self.split_name(&f[1]);
                self.schema(&schema).synonyms.push(Synonym {
                    name,
                    target_schema: (!ts.is_empty()).then_some(ts),
                    target_name: tn,
                    db_link: f.get(2).map(|m| m.as_str().to_string()),
                });
            }
            Named::Trigger => {
                let Some(on) = TRIGGER_ON.captures(sql) else {
                    return Outcome::Failed("ON not found".into());
                };
                let (ts, tn) = self.split_name(&on[3]);
                let timing = on[1].split_whitespace().collect::<Vec<_>>().join(" ").to_ascii_uppercase();
                let events = ["INSERT", "UPDATE", "DELETE"]
                    .into_iter()
                    .filter(|e| on[2].to_ascii_uppercase().contains(e))
                    .map(String::from)
                    .collect();
                let trigger =
                    Trigger { name, timing: Some(timing), events, definition: Some(sql.to_string()) };
                let Some(t) = self.table_mut(&ts, &tn) else {
                    return Outcome::Failed("trigger table not found".into());
                };
                t.triggers.push(trigger);
            }
        }
        Outcome::Used
    }

    /// 正则取到的 `[模式.]名字` 拆开，去引号并折叠大小写。
    fn split_name(&self, raw: &str) -> (String, String) {
        let mut parts: Vec<String> = Vec::new();
        let mut cur = String::new();
        let mut quote: Option<char> = None;
        let mut quoted = false;
        for ch in raw.chars() {
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => cur.push(ch),
                None => match ch {
                    '"' | '`' => {
                        quote = Some(ch);
                        quoted = true;
                    }
                    '[' => {
                        quote = Some(']');
                        quoted = true;
                    }
                    '.' => {
                        parts.push(self.fold(&cur, quoted));
                        cur.clear();
                        quoted = false;
                    }
                    c if c.is_whitespace() => {}
                    c => cur.push(c),
                },
            }
        }
        parts.push(self.fold(&cur, quoted));
        match parts.as_slice() {
            [.., s, n] => (s.clone(), n.clone()),
            [n] => (String::new(), n.clone()),
            [] => (String::new(), String::new()),
        }
    }

    fn fold(&self, s: &str, quoted: bool) -> String {
        self.ident(&if quoted { Ident::with_quote('"', s) } else { Ident::new(s) })
    }
}

enum Named {
    View,
    Routine(RoutineKind),
    Trigger,
    Synonym,
}

fn expr_name(b: &Builder<'_>, e: &sqlparser::ast::Expr) -> String {
    match e {
        sqlparser::ast::Expr::Identifier(i) => b.ident(i),
        sqlparser::ast::Expr::CompoundIdentifier(ids) => ids.last().map(|i| b.ident(i)).unwrap_or_default(),
        other => other.to_string(),
    }
}

/// 只写了精度的定点数（`DECIMAL(p)`、`NUMBER(p)`）按 SQL 标准小数位是 0，与读库得到的一致。
fn decimal_scale(l: LogicalType) -> LogicalType {
    match l {
        LogicalType::Decimal { precision: Some(p), scale: None } => {
            LogicalType::Decimal { precision: Some(p), scale: Some(0) }
        }
        other => other,
    }
}

fn comment_text(c: &CommentDef) -> String {
    match c {
        CommentDef::WithEq(s) | CommentDef::WithoutEq(s) => s.clone(),
    }
}

fn table_option_comment(opts: &CreateTableOptions) -> Option<String> {
    let list = match opts {
        CreateTableOptions::With(l)
        | CreateTableOptions::Options(l)
        | CreateTableOptions::Plain(l)
        | CreateTableOptions::TableProperties(l) => l,
        CreateTableOptions::None => return None,
    };
    list.iter().find_map(|o| match o {
        SqlOption::Comment(c) => Some(comment_text(c)),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use datluma_dialect::Variant;

    use super::*;

    fn parse(variant: Variant, sql: &str) -> ParsedScript {
        parse_script(&Dialect::new(variant), sql)
    }

    #[test]
    fn mysql_create_table_with_comments_and_auto_increment() {
        let p = parse(
            Variant::MySql,
            "CREATE TABLE `t_user` (\n  `id` BIGINT NOT NULL AUTO_INCREMENT COMMENT 'id',\n  `name` VARCHAR(50) NOT NULL COMMENT '姓名',\n  `dept_id` INT,\n  PRIMARY KEY (`id`),\n  UNIQUE KEY `uk_name` (`name`),\n  KEY `idx_dept` (`dept_id`),\n  CONSTRAINT `fk_dept` FOREIGN KEY (`dept_id`) REFERENCES `t_dept` (`id`)\n) ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COMMENT='用户';\nINSERT INTO t_user VALUES (1,'a',1);\nCREATE INDEX idx_name2 ON t_user (name DESC);\n",
        );
        assert_eq!(p.parse.statements, 3);
        assert_eq!(p.parse.recognized, 2);
        assert_eq!(p.parse.skipped, 1);
        let t = &p.schemas[""].tables[0];
        assert_eq!(t.name, "t_user");
        assert_eq!(t.comment.as_deref(), Some("用户"));
        assert!(t.columns[0].auto_increment && !t.columns[0].nullable);
        assert_eq!(t.columns[1].comment.as_deref(), Some("姓名"));
        assert_eq!(t.primary_key.as_ref().unwrap().columns, ["id"]);
        assert_eq!(t.uniques[0].columns, ["name"]);
        assert_eq!(t.foreign_keys[0].ref_table, "t_dept");
        assert_eq!(t.indexes.len(), 2);
        assert!(t.indexes[1].columns[0].descending);
        assert_eq!(p.lines[""]["t_user"], 1);
    }

    #[test]
    fn oracle_storage_clauses_comments_and_plsql() {
        let sql = "CREATE TABLE hr.emp (\n  id NUMBER(10) NOT NULL,\n  name VARCHAR2(50 CHAR),\n  CONSTRAINT pk_emp PRIMARY KEY (id) USING INDEX TABLESPACE users\n) TABLESPACE users PCTFREE 10 INITRANS 1 STORAGE (INITIAL 64K NEXT 1M) NOLOGGING;\n\
COMMENT ON TABLE hr.emp IS '员工';\nCOMMENT ON COLUMN hr.emp.name IS '姓名';\n\
CREATE SEQUENCE hr.seq_emp START WITH 1;\n\
CREATE OR REPLACE TRIGGER hr.trg_emp BEFORE INSERT ON hr.emp FOR EACH ROW\nBEGIN\n  :new.id := hr.seq_emp.nextval;\nEND;\n/\n\
CREATE OR REPLACE PROCEDURE hr.p1 AS\nBEGIN\n  NULL;\nEND;\n/\n\
CREATE OR REPLACE VIEW hr.v_emp AS SELECT id, name FROM hr.emp;\n\
BEGIN\n  NULL;\nEND;\n/\n";
        let p = parse(Variant::Oracle, sql);
        let s = &p.schemas["HR"];
        let t = &s.tables[0];
        assert_eq!(t.name, "EMP");
        assert_eq!(t.comment.as_deref(), Some("员工"));
        assert_eq!(t.columns[1].comment.as_deref(), Some("姓名"));
        assert_eq!(t.primary_key.as_ref().unwrap().name.as_deref(), Some("PK_EMP"));
        assert_eq!(t.triggers[0].name, "TRG_EMP");
        assert_eq!(s.sequences[0].name, "SEQ_EMP");
        assert_eq!(s.routines[0].name, "P1");
        assert_eq!(s.views[0].name, "V_EMP");
        assert_eq!(p.parse.failed_count, 0, "{:?}", p.parse.failed);
        assert_eq!(p.parse.skipped, 1);
    }

    #[test]
    fn postgres_identity_serial_and_alter() {
        let p = parse(
            Variant::Postgres,
            "CREATE TABLE public.\"Order\" (id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY, No serial, amount numeric(12,2) DEFAULT 0 CHECK (amount >= 0));\n\
ALTER TABLE public.\"Order\" ADD CONSTRAINT uk_no UNIQUE (no);\n\
COMMENT ON COLUMN public.\"Order\".amount IS '金额';\nGRANT SELECT ON public.\"Order\" TO u1;\n",
        );
        let t = &p.schemas["public"].tables[0];
        assert_eq!(t.name, "Order");
        assert!(t.columns[0].auto_increment && t.columns[1].auto_increment);
        assert_eq!(t.columns[1].name, "no");
        assert_eq!(t.columns[2].default.as_deref(), Some("0"));
        assert_eq!(t.checks.len(), 1);
        assert_eq!(t.uniques[0].name.as_deref(), Some("uk_no"));
        assert_eq!(t.columns[2].comment.as_deref(), Some("金额"));
        assert_eq!((p.parse.recognized, p.parse.skipped), (3, 1));
    }

    #[test]
    fn sqlserver_identity_and_go() {
        let p = parse(
            Variant::SqlServer,
            "CREATE TABLE dbo.t1 (id INT IDENTITY(1,1) NOT NULL, name NVARCHAR(20) NULL, CONSTRAINT pk_t1 PRIMARY KEY CLUSTERED (id))\nGO\nCREATE NONCLUSTERED INDEX ix_t1 ON dbo.t1 (name)\nGO\n",
        );
        let t = &p.schemas["dbo"].tables[0];
        assert!(t.columns[0].auto_increment);
        assert_eq!(t.indexes.len(), 1, "{:?}", p.parse.failed);
    }

    #[test]
    fn unparsable_statements_are_reported_not_fatal() {
        let p = parse(Variant::MySql, "CREATE TABLE t (id INT;\nCREATE TABLE ok (id INT);\n");
        assert_eq!(p.parse.failed_count, 1);
        assert_eq!(p.parse.failed[0].line, 1);
        assert_eq!(p.schemas[""].tables[0].name, "ok");
    }
}
