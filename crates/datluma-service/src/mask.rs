//! 结果出口的列遮掩（审计版）：对管理员标了遮掩方式的敏感列，在结果集、导出、只读查询、单元格读取时遮掉。
//!
//! 结果集的列一般没有来源表和列，只能按列名对：语句引用了哪些表就用这些表的敏感列；
//! `SELECT phone AS p` 这样的别名、子查询里改的名字跟着改；表达式里用到敏感列的输出列整列全遮。
//! 解析不了的语句不按表筛，所有表的敏感列名都算（偏严）。
//! 遮不住的情况：存储过程、视图里改了名、动态 SQL。严格场景仍要用脱敏视图加受限账号。

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;

use datluma_core::{Row, Value};
use datluma_dialect::{Dialect, Family};
use datluma_driver::ColumnMeta;
use serde::{Deserialize, Serialize};
use sqlparser::ast::{
    Expr, ObjectName, ObjectNamePart, Select, SelectItem, Statement, Visit, Visitor, visit_expressions,
    visit_relations,
};
use sqlparser::dialect::{
    GenericDialect, MsSqlDialect, MySqlDialect, OracleDialect, PostgreSqlDialect, SQLiteDialect,
};
use sqlparser::parser::Parser;

/// 遮掩方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MaskKind {
    /// 留前 3 位和后 4 位。
    Phone,
    /// 留前 4 位和后 4 位。
    IdCard,
    /// 整个换成 `******`。
    Full,
}

/// 一条遮掩规则。`table` 和 `column` 都是 `*` 时遮掉所有列（取不到规则时偏严）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaskedColumn {
    #[serde(default)]
    pub schema: Option<String>,
    pub table: String,
    pub column: String,
    pub mask: MaskKind,
}

impl MaskedColumn {
    /// 遮掉所有列的规则。
    pub fn everything() -> Self {
        Self { schema: None, table: "*".into(), column: "*".into(), mask: MaskKind::Full }
    }

    fn is_everything(&self) -> bool {
        self.table == "*" && self.column == "*"
    }
}

/// 一个结果集每列的遮掩方式。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Masker(Vec<Option<MaskKind>>);

impl Masker {
    /// 按语句和规则算出每列怎么遮。没有要遮的列时返回 None。
    pub fn plan(
        dialect: &Dialect,
        sql: &str,
        columns: &[ColumnMeta],
        rules: &[MaskedColumn],
    ) -> Option<Masker> {
        if rules.is_empty() || columns.is_empty() {
            return None;
        }
        if rules.iter().any(MaskedColumn::is_everything) {
            return Some(Masker(vec![Some(MaskKind::Full); columns.len()]));
        }
        let parsed = parse(dialect, sql);
        let tables = parsed.as_deref().map(referenced_tables);
        // 列名（小写）→ 遮掩方式
        let mut names: HashMap<String, MaskKind> = HashMap::new();
        for r in rules {
            if tables.as_ref().is_none_or(|t| t.contains(&r.table.to_lowercase())) {
                stronger(&mut names, r.column.to_lowercase(), r.mask);
            }
        }
        if names.is_empty() {
            return None;
        }
        let mut positional = None;
        if let Some(stmts) = parsed.as_deref() {
            follow_aliases(stmts, &mut names);
            positional = outer_projection(stmts, &names);
        }
        let plan: Vec<Option<MaskKind>> = columns
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let by_name = names.get(&c.name.to_lowercase()).copied();
                let by_source = c.source_column.as_ref().and_then(|s| names.get(&s.to_lowercase()).copied());
                let by_position =
                    positional.as_ref().filter(|p: &&Vec<_>| p.len() == columns.len()).and_then(|p| p[i]);
                [by_name, by_source, by_position].into_iter().flatten().max()
            })
            .collect();
        plan.iter().any(Option::is_some).then_some(Masker(plan))
    }

    /// 遮一个单元格：`table.column` 命中规则时返回遮掩方式（单元格读取用）。
    pub fn for_cell(table: &str, column: &str, rules: &[MaskedColumn]) -> Option<MaskKind> {
        rules
            .iter()
            .filter(|r| {
                r.is_everything()
                    || r.table.eq_ignore_ascii_case(table) && r.column.eq_ignore_ascii_case(column)
            })
            .map(|r| r.mask)
            .max()
    }

    pub fn apply(&self, rows: &mut [Row]) {
        for row in rows {
            for (v, kind) in row.iter_mut().zip(&self.0) {
                if let Some(kind) = kind {
                    *v = mask_value(v, *kind);
                }
            }
        }
    }

    pub fn kinds(&self) -> &[Option<MaskKind>] {
        &self.0
    }
}

fn stronger(names: &mut HashMap<String, MaskKind>, name: String, kind: MaskKind) {
    let e = names.entry(name).or_insert(kind);
    *e = (*e).max(kind);
}

const STARS: &str = "******";

/// 遮一个值。NULL 不变；其他值按文本遮，结果是字符串。
pub fn mask_value(v: &Value, kind: MaskKind) -> Value {
    let text = match v {
        Value::Null => return Value::Null,
        Value::String(s) | Value::Decimal(s) | Value::Interval(s) => s.clone(),
        Value::Int(n) => n.to_string(),
        Value::UInt(n) => n.to_string(),
        Value::Other { text, .. } => text.clone(),
        _ => return Value::String(STARS.into()),
    };
    Value::String(mask_text(&text, kind))
}

pub fn mask_text(text: &str, kind: MaskKind) -> String {
    let chars: Vec<char> = text.chars().collect();
    let (head, tail) = match kind {
        MaskKind::Phone => (3, 4),
        MaskKind::IdCard => (4, 4),
        MaskKind::Full => return STARS.into(),
    };
    // 太短时留头尾等于没遮
    if chars.len() < head + tail + 3 {
        return STARS.into();
    }
    let mut out: String = chars[..head].iter().collect();
    out.extend(std::iter::repeat_n('*', chars.len() - head - tail));
    out.extend(&chars[chars.len() - tail..]);
    out
}

fn parse(dialect: &Dialect, sql: &str) -> Option<Vec<Statement>> {
    let parsed = match dialect.family() {
        Family::MySql => Parser::parse_sql(&MySqlDialect {}, sql),
        Family::Postgres => Parser::parse_sql(&PostgreSqlDialect {}, sql),
        Family::Sqlite => Parser::parse_sql(&SQLiteDialect {}, sql),
        Family::SqlServer => Parser::parse_sql(&MsSqlDialect {}, sql),
        Family::Oracle | Family::Dameng => Parser::parse_sql(&OracleDialect {}, sql),
        Family::Jdbc | Family::Informix | Family::Db2 | Family::H2 => {
            Parser::parse_sql(&GenericDialect {}, sql)
        }
    };
    parsed.or_else(|_| Parser::parse_sql(&GenericDialect {}, sql)).ok()
}

fn last_part(name: &ObjectName) -> Option<String> {
    match name.0.last()? {
        ObjectNamePart::Identifier(i) => Some(i.value.to_lowercase()),
        _ => None,
    }
}

fn referenced_tables(stmts: &[Statement]) -> HashSet<String> {
    let mut out = HashSet::new();
    for stmt in stmts {
        let _ = visit_relations(stmt, |name: &ObjectName| {
            out.extend(last_part(name));
            ControlFlow::<()>::Continue(())
        });
    }
    out
}

/// 表达式里出现的列名（小写，取限定名的最后一段）。
fn idents(expr: &Expr) -> Vec<String> {
    let mut out = Vec::new();
    let _ = visit_expressions(expr, |e: &Expr| {
        match e {
            Expr::Identifier(i) => out.push(i.value.to_lowercase()),
            Expr::CompoundIdentifier(parts) => out.extend(parts.last().map(|i| i.value.to_lowercase())),
            _ => {}
        }
        ControlFlow::<()>::Continue(())
    });
    out
}

/// 一个输出项怎么遮：直接取列的跟列的方式，表达式里用到敏感列的全遮。
fn item_kind(expr: &Expr, names: &HashMap<String, MaskKind>) -> Option<MaskKind> {
    match expr {
        Expr::Identifier(i) => names.get(&i.value.to_lowercase()).copied(),
        Expr::CompoundIdentifier(parts) => {
            parts.last().and_then(|i| names.get(&i.value.to_lowercase()).copied())
        }
        Expr::Nested(inner) => item_kind(inner, names),
        _ => idents(expr).iter().any(|n| names.contains_key(n)).then_some(MaskKind::Full),
    }
}

/// 所有 SELECT 里带别名的输出项：（表达式，别名）。
#[derive(Default)]
struct Aliased(Vec<(Expr, Vec<String>)>);

impl Visitor for Aliased {
    type Break = ();
    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<()> {
        for item in &select.projection {
            match item {
                SelectItem::ExprWithAlias { expr, alias } => {
                    self.0.push((expr.clone(), vec![alias.value.to_lowercase()]))
                }
                SelectItem::ExprWithAliases { expr, aliases } => {
                    self.0.push((expr.clone(), aliases.iter().map(|a| a.value.to_lowercase()).collect()))
                }
                _ => {}
            }
        }
        ControlFlow::Continue(())
    }
}

/// 别名跟着敏感列走：`phone AS p` 让 `p` 也算敏感列，子查询里一层层改名的反复传几轮。
fn follow_aliases(stmts: &[Statement], names: &mut HashMap<String, MaskKind>) {
    let mut v = Aliased::default();
    for stmt in stmts {
        let _ = stmt.visit(&mut v);
    }
    for _ in 0..4 {
        let mut changed = false;
        for (expr, aliases) in &v.0 {
            if let Some(kind) = item_kind(expr, names) {
                for key in aliases {
                    if names.get(key).is_none_or(|k| *k < kind) {
                        names.insert(key.clone(), kind);
                        changed = true;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
}

/// 最外层 SELECT 没有通配符时，按位置给出每个输出项的遮掩方式（不带别名的表达式靠这个遮住）。
fn outer_projection(stmts: &[Statement], names: &HashMap<String, MaskKind>) -> Option<Vec<Option<MaskKind>>> {
    let [Statement::Query(q)] = stmts else { return None };
    let mut body = q.body.as_ref();
    let select = loop {
        match body {
            sqlparser::ast::SetExpr::Select(s) => break s,
            sqlparser::ast::SetExpr::Query(q) => body = q.body.as_ref(),
            sqlparser::ast::SetExpr::SetOperation { left, .. } => body = left.as_ref(),
            _ => return None,
        }
    };
    select
        .projection
        .iter()
        .map(|item| match item {
            SelectItem::UnnamedExpr(e) => Some(item_kind(e, names)),
            SelectItem::ExprWithAlias { expr, .. } | SelectItem::ExprWithAliases { expr, .. } => {
                Some(item_kind(expr, names))
            }
            SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use datluma_dialect::Variant;

    use super::*;

    fn rule(table: &str, column: &str, mask: MaskKind) -> MaskedColumn {
        MaskedColumn { schema: None, table: table.into(), column: column.into(), mask }
    }

    fn cols(names: &[&str]) -> Vec<ColumnMeta> {
        names.iter().map(|n| ColumnMeta::new(*n, "text")).collect()
    }

    fn kinds(sql: &str, names: &[&str]) -> Vec<Option<MaskKind>> {
        let rules = [rule("users", "phone", MaskKind::Phone), rule("users", "id_no", MaskKind::IdCard)];
        Masker::plan(&Dialect::new(Variant::Postgres), sql, &cols(names), &rules)
            .map_or(vec![None; names.len()], |m| m.0)
    }

    #[test]
    fn masks_text() {
        assert_eq!(mask_text("13812345678", MaskKind::Phone), "138****5678");
        assert_eq!(mask_text("110101199001011234", MaskKind::IdCard), "1101**********1234");
        assert_eq!(mask_text("12345", MaskKind::Phone), "******");
        assert_eq!(mask_text("secret", MaskKind::Full), "******");
        assert_eq!(mask_value(&Value::Null, MaskKind::Full), Value::Null);
        assert_eq!(
            mask_value(&Value::Int(13812345678), MaskKind::Phone),
            Value::String("138****5678".into())
        );
    }

    #[test]
    fn plain_and_star_queries() {
        let p = Some(MaskKind::Phone);
        assert_eq!(kinds("SELECT id, phone FROM users", &["id", "phone"]), [None, p]);
        assert_eq!(kinds("SELECT * FROM public.users u", &["id", "PHONE"]), [None, p]);
        // 别的表的同名列不遮
        assert_eq!(kinds("SELECT phone FROM shops", &["phone"]), [None]);
    }

    #[test]
    fn aliases_and_expressions() {
        let (p, f) = (Some(MaskKind::Phone), Some(MaskKind::Full));
        assert_eq!(kinds("SELECT u.phone AS p FROM users u", &["p"]), [p]);
        assert_eq!(kinds("SELECT x FROM (SELECT phone AS x FROM users) t", &["x"]), [p]);
        assert_eq!(kinds("SELECT concat(phone, '') FROM users", &["concat"]), [f]);
        assert_eq!(kinds("SELECT upper(phone) AS up, id FROM users", &["up", "id"]), [f, None]);
        assert_eq!(
            kinds("SELECT id_no FROM users UNION ALL SELECT id_no FROM users", &["id_no"]),
            [Some(MaskKind::IdCard)]
        );
    }

    #[test]
    fn unparsable_sql_matches_every_table() {
        let rules = [rule("users", "phone", MaskKind::Phone)];
        let m = Masker::plan(
            &Dialect::new(Variant::Postgres),
            "SELECT phone FROM users WHERE ((",
            &cols(&["phone"]),
            &rules,
        );
        assert_eq!(m.unwrap().0, [Some(MaskKind::Phone)]);
    }

    #[test]
    fn everything_rule_masks_all() {
        let m = Masker::plan(
            &Dialect::new(Variant::Postgres),
            "SELECT 1",
            &cols(&["a", "b"]),
            &[MaskedColumn::everything()],
        )
        .unwrap();
        let mut rows = vec![vec![Value::Int(1), Value::Null]];
        m.apply(&mut rows);
        assert_eq!(rows, vec![vec![Value::String("******".into()), Value::Null]]);
    }

    #[test]
    fn cells() {
        let rules = [rule("Users", "Phone", MaskKind::Phone)];
        assert_eq!(Masker::for_cell("users", "phone", &rules), Some(MaskKind::Phone));
        assert_eq!(Masker::for_cell("users", "name", &rules), None);
    }
}
