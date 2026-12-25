//! SQL 语句规则（规范检查做深 T6）：只做能从语法上判断、误报少的几条。
//! 只有脚本来源有语句；连接、模型来源这些规则都不涉及。

use std::collections::{BTreeSet, HashSet};
use std::ops::ControlFlow;
use std::sync::LazyLock;

use datluma_core::{Msg, msg};
use regex::Regex;
use sqlparser::ast::{
    BinaryOperator, Expr, FunctionArg, FunctionArgExpr, FunctionArguments, InTarget, OrderByKind, Query,
    Select, SelectItem, Statement, Value, Visit, Visitor, visit_expressions,
};

use super::{Check, Ctx, Finding, RuleDef};
use crate::statement::SqlStatement;

pub(super) const RULES: &[RuleDef] = &[
    RuleDef {
        id: "sql.select_star",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_select_star")),
        check: select_star,
    },
    RuleDef {
        id: "sql.dml_where",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_dml_where")),
        check: dml_where,
    },
    RuleDef {
        id: "sql.insert_columns",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_insert_columns")),
        check: insert_columns,
    },
    RuleDef {
        id: "sql.order_by_position",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_order_by_position")),
        check: order_by_position,
    },
    RuleDef {
        id: "sql.cartesian",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_cartesian")),
        check: cartesian,
    },
    RuleDef {
        id: "sql.function_on_column",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_function_on_column")),
        check: function_on_column,
    },
    RuleDef {
        id: "sql.leading_wildcard",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_leading_wildcard")),
        check: leading_wildcard,
    },
    RuleDef {
        id: "sql.or_columns",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_or_columns")),
        check: or_columns,
    },
    RuleDef {
        id: "sql.not_in_subquery",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_not_in_subquery")),
        check: not_in_subquery,
    },
    RuleDef {
        id: "sql.oracle_syntax",
        params: &[],
        fix: Some(|| msg!("lint.fix.sql_oracle_syntax")),
        check: oracle_syntax,
    },
];

/// 逐条语句判断；`find` 返回这条语句里的问题说明。没有语句（不是脚本来源）时不涉及。
fn each(ctx: &Ctx, find: impl Fn(&SqlStatement, &Statement) -> Vec<Msg>) -> Check {
    let Some(statements) = ctx.input.statements.as_ref() else { return Check::NotApplicable };
    let mut out = Vec::new();
    for s in statements {
        let Some(ast) = &s.ast else { continue };
        for message in find(s, ast) {
            out.push(Finding::object(&s.label(), message));
        }
    }
    Check::Findings(out)
}

/// 只看查询和增删改；建表、授权等交给结构规则。
fn is_dml(stmt: &Statement) -> bool {
    matches!(
        stmt,
        Statement::Query(_)
            | Statement::Insert(_)
            | Statement::Update(_)
            | Statement::Delete(_)
            | Statement::Merge(_)
    )
}

/// 语法树里的节点，前序遍历。
enum Node<'a> {
    Select(&'a Select),
    Query(&'a Query),
    Expr(&'a Expr),
}

struct Walk<F>(F);

impl<F: FnMut(Node<'_>)> Visitor for Walk<F> {
    type Break = ();

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<()> {
        (self.0)(Node::Select(select));
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<()> {
        (self.0)(Node::Query(query));
        ControlFlow::Continue(())
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        (self.0)(Node::Expr(expr));
        ControlFlow::Continue(())
    }
}

/// 让闭包的参数对任意生命周期成立。
fn walker<F: FnMut(Node<'_>)>(f: F) -> Walk<F> {
    Walk(f)
}

fn walk(stmt: &Statement, f: impl FnMut(Node<'_>)) {
    if is_dml(stmt) {
        let _ = stmt.visit(&mut walker(f));
    }
}

/// `WHERE` 条件：查询、更新、删除的。
fn conditions(stmt: &Statement) -> Vec<&Expr> {
    let mut out = Vec::new();
    match stmt {
        Statement::Update(u) => out.extend(u.selection.as_ref()),
        Statement::Delete(d) => out.extend(d.selection.as_ref()),
        _ => {}
    }
    out
}

fn select_star(ctx: &Ctx, _: &super::Params) -> Check {
    each(ctx, |s, stmt| {
        // EXISTS 里的 SELECT * 不算
        let mut in_exists: HashSet<*const Select> = HashSet::new();
        let mut hits = 0;
        walk(stmt, |n| match n {
            Node::Expr(Expr::Exists { subquery, .. }) => {
                let _ = subquery.visit(&mut walker(|m| {
                    if let Node::Select(sel) = m {
                        in_exists.insert(sel as *const Select);
                    }
                }));
            }
            Node::Select(sel)
                if !in_exists.contains(&(sel as *const Select))
                    && sel.projection.iter().any(|p| {
                        matches!(p, SelectItem::Wildcard(_) | SelectItem::QualifiedWildcard(..))
                    }) =>
            {
                hits += 1;
            }
            _ => {}
        });
        if hits > 0 { vec![msg!("lint.sql.select_star", line = s.line)] } else { vec![] }
    })
}

fn dml_where(ctx: &Ctx, _: &super::Params) -> Check {
    each(ctx, |s, stmt| match stmt {
        Statement::Update(u) if u.selection.is_none() => vec![msg!("lint.sql.update_where", line = s.line)],
        Statement::Delete(d) if d.selection.is_none() => vec![msg!("lint.sql.delete_where", line = s.line)],
        _ => vec![],
    })
}

fn insert_columns(ctx: &Ctx, _: &super::Params) -> Check {
    each(ctx, |s, stmt| match stmt {
        Statement::Insert(i) if i.columns.is_empty() && i.assignments.is_empty() && i.source.is_some() => {
            vec![msg!("lint.sql.insert_columns", line = s.line)]
        }
        _ => vec![],
    })
}

fn order_by_position(ctx: &Ctx, _: &super::Params) -> Check {
    each(ctx, |s, stmt| {
        let mut hit = false;
        walk(stmt, |n| {
            if let Node::Query(q) = n
                && let Some(ob) = &q.order_by
                && let OrderByKind::Expressions(items) = &ob.kind
                && items
                    .iter()
                    .any(|i| matches!(&i.expr, Expr::Value(v) if matches!(v.value, Value::Number(..))))
            {
                hit = true;
            }
        });
        if hit { vec![msg!("lint.sql.order_by_position", line = s.line)] } else { vec![] }
    })
}

fn cartesian(ctx: &Ctx, _: &super::Params) -> Check {
    each(ctx, |s, stmt| {
        let mut hit = false;
        walk(stmt, |n| {
            if let Node::Select(sel) = n
                && sel.from.len() > 1
                && sel.selection.is_none()
            {
                hit = true;
            }
        });
        if hit { vec![msg!("lint.sql.cartesian", line = s.line)] } else { vec![] }
    })
}

/// 列引用的名字（最后一段），不是列时为 None。
fn column(e: &Expr) -> Option<String> {
    match e {
        Expr::Identifier(i) => Some(i.value.to_ascii_lowercase()),
        Expr::CompoundIdentifier(parts) => parts.last().map(|i| i.value.to_ascii_lowercase()),
        Expr::Nested(inner) => column(inner),
        _ => None,
    }
}

fn is_comparison(op: &BinaryOperator) -> bool {
    matches!(
        op,
        BinaryOperator::Eq
            | BinaryOperator::NotEq
            | BinaryOperator::Lt
            | BinaryOperator::LtEq
            | BinaryOperator::Gt
            | BinaryOperator::GtEq
    )
}

/// 函数的参数里有没有直接的列引用。
fn function_on_a_column(e: &Expr) -> bool {
    let Expr::Function(f) = e else { return false };
    let FunctionArguments::List(list) = &f.args else { return false };
    list.args.iter().any(|a| match a {
        FunctionArg::Unnamed(FunctionArgExpr::Expr(x)) => column(x).is_some(),
        _ => false,
    })
}

/// 查询的 WHERE 和更新、删除的 WHERE 都要看。
fn all_conditions(stmt: &Statement) -> Vec<Expr> {
    let mut out: Vec<Expr> = conditions(stmt).into_iter().cloned().collect();
    walk(stmt, |n| {
        if let Node::Select(sel) = n
            && let Some(w) = &sel.selection
        {
            out.push(w.clone());
        }
    });
    out
}

fn function_on_column(ctx: &Ctx, _: &super::Params) -> Check {
    each(ctx, |s, stmt| {
        let mut hit = false;
        for w in all_conditions(stmt) {
            let _ = visit_expressions(&w, |e| {
                if let Expr::BinaryOp { left, op, right } = e
                    && is_comparison(op)
                    && (function_on_a_column(left) || function_on_a_column(right))
                {
                    hit = true;
                }
                ControlFlow::<()>::Continue(())
            });
        }
        if hit { vec![msg!("lint.sql.function_on_column", line = s.line)] } else { vec![] }
    })
}

fn leading_wildcard(ctx: &Ctx, _: &super::Params) -> Check {
    each(ctx, |s, stmt| {
        let mut hit = false;
        walk(stmt, |n| {
            if let Node::Expr(
                Expr::Like { pattern, negated: false, .. } | Expr::ILike { pattern, negated: false, .. },
            ) = n
                && let Expr::Value(v) = pattern.as_ref()
                && let Value::SingleQuotedString(p) = &v.value
                && p.starts_with('%')
            {
                hit = true;
            }
        });
        if hit { vec![msg!("lint.sql.leading_wildcard", line = s.line)] } else { vec![] }
    })
}

/// 把 `a OR b OR c` 拍平。
fn or_operands<'a>(e: &'a Expr, out: &mut Vec<&'a Expr>) {
    match e {
        Expr::BinaryOp { left, op: BinaryOperator::Or, right } => {
            or_operands(left, out);
            or_operands(right, out);
        }
        Expr::Nested(inner) if matches!(inner.as_ref(), Expr::BinaryOp { op: BinaryOperator::Or, .. }) => {
            or_operands(inner, out)
        }
        _ => out.push(e),
    }
}

/// 简单条件比较的列：`col = 值`、`col IN (…)`、`col LIKE …`、`col IS NULL` 等。
fn compared_column(e: &Expr) -> Option<String> {
    match e {
        Expr::BinaryOp { left, op, right } if is_comparison(op) => column(left).or_else(|| column(right)),
        Expr::In { expr, target: InTarget::List(_), .. }
        | Expr::Like { expr, .. }
        | Expr::Between { expr, .. } => column(expr),
        Expr::IsNull(x) | Expr::IsNotNull(x) => column(x),
        Expr::Nested(x) => compared_column(x),
        _ => None,
    }
}

fn or_columns(ctx: &Ctx, _: &super::Params) -> Check {
    each(ctx, |s, stmt| {
        let mut hit = false;
        for w in all_conditions(stmt) {
            // 内层的 OR 已随外层一起拍平，只看最外层的
            let mut inner: HashSet<*const Expr> = HashSet::new();
            let _ = visit_expressions(&w, |e| {
                if inner.contains(&(e as *const Expr)) {
                    return ControlFlow::<()>::Continue(());
                }
                if let Expr::BinaryOp { op: BinaryOperator::Or, .. } = e {
                    let mut ops = Vec::new();
                    or_operands(e, &mut ops);
                    let _ = visit_expressions(e, |x| {
                        if !std::ptr::eq(x, e) {
                            inner.insert(x as *const Expr);
                        }
                        ControlFlow::<()>::Continue(())
                    });
                    let cols: Option<BTreeSet<String>> = ops.iter().map(|o| compared_column(o)).collect();
                    if cols.is_some_and(|c| c.len() > 1) {
                        hit = true;
                    }
                }
                ControlFlow::Continue(())
            });
        }
        if hit { vec![msg!("lint.sql.or_columns", line = s.line)] } else { vec![] }
    })
}

fn not_in_subquery(ctx: &Ctx, _: &super::Params) -> Check {
    each(ctx, |s, stmt| {
        let mut hit = false;
        walk(stmt, |n| {
            if let Node::Expr(Expr::In { negated: true, target: InTarget::Subquery(_), .. }) = n {
                hit = true;
            }
        });
        if hit { vec![msg!("lint.sql.not_in_subquery", line = s.line)] } else { vec![] }
    })
}

static ORACLE_ONLY: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    [("ROWNUM", r"(?i)\bROWNUM\b"), ("(+)", r"\(\s*\+\s*\)"), ("DECODE", r"(?i)\bDECODE\s*\(")]
        .into_iter()
        .map(|(k, p)| (k, Regex::new(p).expect("正则")))
        .collect()
});

static LITERALS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)'(?:[^']|'')*'|--[^\n]*|/\*.*?\*/").expect("正则"));

/// Oracle 专有写法：按文字找（去掉字符串和注释），解析不了的语句也看。迁移到别的库时要改写。
fn oracle_syntax(ctx: &Ctx, _: &super::Params) -> Check {
    let Some(statements) = ctx.input.statements.as_ref() else { return Check::NotApplicable };
    let mut out = Vec::new();
    for s in statements {
        let code = LITERALS.replace_all(&s.text, " ");
        let found: Vec<&str> =
            ORACLE_ONLY.iter().filter(|(_, re)| re.is_match(&code)).map(|(k, _)| *k).collect();
        if !found.is_empty() {
            out.push(Finding::object(
                &s.label(),
                msg!("lint.sql.oracle_syntax", line = s.line, items = found.join(", ")),
            ));
        }
    }
    Check::Findings(out)
}

#[cfg(test)]
mod tests {
    use datluma_dialect::{Dialect, Family, Variant};
    use serde_json::json;

    use crate::rules::testing::*;
    use crate::statement::parse_statements;

    fn script(variant: Variant, sql: &str) -> crate::engine::LintInput {
        let dialect = Dialect::new(variant);
        let mut i = input(schema(vec![]), dialect.family());
        i.statements = Some(parse_statements(&dialect, sql));
        i
    }

    fn lines(i: &crate::engine::LintInput, id: &str) -> usize {
        objects(i, id, json!({})).len()
    }

    #[test]
    fn statement_rules_find_the_usual_mistakes() {
        let sql = "\
SELECT * FROM orders;
SELECT id FROM orders o WHERE EXISTS (SELECT * FROM items i WHERE i.order_id = o.id);
UPDATE orders SET status = 1;
DELETE FROM orders;
DELETE FROM orders WHERE id = 1;
INSERT INTO orders VALUES (1, 2);
INSERT INTO orders (id, status) VALUES (1, 2);
SELECT id, name FROM orders ORDER BY 2;
SELECT o.id FROM orders o, items i;
SELECT o.id FROM orders o, items i WHERE o.id = i.order_id;
SELECT id FROM orders WHERE UPPER(name) = 'A';
SELECT id FROM orders WHERE name LIKE '%abc';
SELECT id FROM orders WHERE name LIKE 'abc%';
SELECT id FROM orders WHERE status = 1 OR name = 'a';
SELECT id FROM orders WHERE status = 1 OR status = 2;
SELECT id FROM orders WHERE id NOT IN (SELECT order_id FROM items);
SELECT COUNT(*) FROM orders;
";
        let i = script(Variant::MySql, sql);
        assert_eq!(lines(&i, "sql.select_star"), 1);
        assert_eq!(lines(&i, "sql.dml_where"), 2);
        assert_eq!(lines(&i, "sql.insert_columns"), 1);
        assert_eq!(lines(&i, "sql.order_by_position"), 1);
        assert_eq!(lines(&i, "sql.cartesian"), 1);
        assert_eq!(lines(&i, "sql.function_on_column"), 1);
        assert_eq!(lines(&i, "sql.leading_wildcard"), 1);
        assert_eq!(lines(&i, "sql.or_columns"), 1);
        assert_eq!(lines(&i, "sql.not_in_subquery"), 1);
        assert_eq!(lines(&i, "sql.oracle_syntax"), 0);
    }

    #[test]
    fn oracle_only_syntax_is_found_outside_strings_and_comments() {
        let sql = "\
SELECT DECODE(status, 1, 'a', 'b') FROM orders WHERE ROWNUM <= 10;
SELECT a.id FROM a, b WHERE a.id = b.id(+);
SELECT 'ROWNUM' FROM dual; -- DECODE(
";
        let i = script(Variant::Oracle, sql);
        let found = objects(&i, "sql.oracle_syntax", json!({}));
        assert_eq!(found.len(), 2, "{found:?}");
    }

    #[test]
    fn statement_rules_do_not_apply_without_a_script() {
        let i = input(schema(vec![]), Family::Postgres);
        assert!(matches!(outcome(&i, "sql.select_star", json!({})), crate::rules::Outcome::NotApplicable));
    }

    #[test]
    fn issues_carry_the_line_and_a_short_label() {
        let i = script(Variant::Postgres, "\n\nDELETE FROM orders;\n");
        let crate::rules::Outcome::Findings(f, _) = outcome(&i, "sql.dml_where", json!({})) else { panic!() };
        assert_eq!(f[0].object, "DELETE FROM orders");
        assert!(f[0].message.render(datluma_core::Lang::En).contains('3'));
    }
}
