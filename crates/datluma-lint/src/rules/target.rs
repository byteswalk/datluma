//! 国产化适配（规范检查做深 T2）：按迁移目标库检查源结构。不连目标库：
//! 保留字和大小写按目标方言判断；类型、长度、默认值、检查约束等直接调用迁移的结构转换，把有损、不支持的提示换成问题。

use datluma_core::schema::RoutineKind;
use datluma_core::{LogicalType, msg};
use datluma_dialect::ident::is_reserved_word;
use datluma_dialect::migrate::{MigrationInput, MigrationSettings, NameCase, NoteLevel, migrate};
use datluma_dialect::{Compat, Dialect, Family, Variant};

use super::naming::{names, report};
use super::{Check, Ctx, Finding, ParamDef, ParamDefault, Params, RuleDef};

/// 可选的目标库，第一个是默认值。
const TARGETS: &[&str] =
    &["dameng", "kingbase_oracle", "kingbase_pg", "opengauss", "oceanbase", "oceanbase_oracle", "gbase8a"];

const TARGET: ParamDef = ParamDef { key: "target_db", default: ParamDefault::Choice(TARGETS) };

pub(super) const RULES: &[RuleDef] = &[
    RuleDef {
        id: "target.reserved",
        params: &[TARGET],
        fix: Some(|| msg!("lint.fix.rename")),
        check: reserved,
    },
    RuleDef {
        id: "target.case_fold",
        params: &[TARGET],
        fix: Some(|| msg!("lint.fix.target_case")),
        check: case_fold,
    },
    RuleDef {
        id: "target.migrate",
        params: &[TARGET],
        fix: Some(|| msg!("lint.fix.target_migrate")),
        check: migrate_notes,
    },
    RuleDef {
        id: "target.empty_string",
        params: &[TARGET],
        fix: Some(|| msg!("lint.fix.target_empty_string")),
        check: empty_string,
    },
    RuleDef {
        id: "target.objects",
        params: &[TARGET],
        fix: Some(|| msg!("lint.fix.target_objects")),
        check: objects,
    },
];

fn target(p: &Params) -> Dialect {
    match p.text("target_db").as_str() {
        "kingbase_oracle" => Dialect::new(Variant::Kingbase).with_compat(Compat::Oracle),
        "kingbase_pg" => Dialect::new(Variant::Kingbase),
        "opengauss" => Dialect::new(Variant::OpenGauss),
        "oceanbase" => Dialect::new(Variant::OceanBase),
        "oceanbase_oracle" => Dialect::new(Variant::OceanBaseOracle),
        "gbase8a" => Dialect::new(Variant::Gbase8a),
        _ => Dialect::new(Variant::Dameng),
    }
}

/// 源结构的方言：只知道家族，取家族的代表产品。
fn source(family: Family) -> Option<Dialect> {
    let v = match family {
        Family::MySql => Variant::MySql,
        Family::Postgres => Variant::Postgres,
        Family::Oracle => Variant::Oracle,
        Family::Dameng => Variant::Dameng,
        Family::SqlServer => Variant::SqlServer,
        Family::Db2 => Variant::Db2,
        Family::H2 => Variant::H2,
        Family::Sqlite => Variant::Sqlite,
        Family::Informix => Variant::Gbase8s,
        Family::Jdbc => return None,
    };
    Some(Dialect::new(v))
}

fn label(p: &Params) -> String {
    p.text("target_db")
}

fn reserved(ctx: &Ctx, p: &Params) -> Check {
    let tgt = target(p);
    let family = tgt.family();
    let db = label(p);
    report(names(ctx, "all"), |name| {
        is_reserved_word(family, name).then(|| msg!("lint.issue.target_reserved", target = db.clone()))
    })
}

/// 源库里大小写敏感（带引号建的）名字到目标库会变成别的写法：源库的折叠规则改变了它，说明它是带引号建的；
/// 目标库的折叠规则也改变它，迁过去就和原来的写法不同，应用里不带引号的写法会对不上。
fn case_fold(ctx: &Ctx, p: &Params) -> Check {
    let Some(src) = source(ctx.family()) else { return Check::NotApplicable };
    let src_case = NameCase::for_target(&src);
    if src_case == NameCase::Keep {
        return Check::NotApplicable;
    }
    let tgt_case = NameCase::for_target(&target(p));
    let db = label(p);
    report(names(ctx, "all"), |name| {
        let quoted = src_case.apply(name) != name;
        let folded = tgt_case.apply(name);
        (quoted && folded != name).then(|| msg!("lint.issue.target_case", target = db.clone(), name = folded))
    })
}

/// 迁移转换里有损、不支持的提示。
fn migrate_notes(ctx: &Ctx, p: &Params) -> Check {
    let Some(src) = source(ctx.family()) else {
        return Check::Unknown(msg!("lint.unknown.target_source"));
    };
    let schema = &ctx.input.schema;
    let input = MigrationInput {
        source: src,
        target: target(p),
        tables: &schema.tables,
        sequences: &schema.sequences,
        target_tables: &[],
        target_sequences: &[],
    };
    let draft = migrate(&input, &MigrationSettings::default());
    let findings = draft
        .notes
        .into_iter()
        .filter(|n| n.level >= NoteLevel::Lossy)
        .map(|n| {
            let mut object = n.object.clone();
            if let Some(c) = n.column.as_ref().or(n.item.as_ref()) {
                object = format!("{object}.{c}");
            }
            let table = schema.tables.iter().any(|t| t.name == n.object).then(|| n.object.clone());
            Finding { object, table, message: n.message }
        })
        .collect();
    Check::Findings(findings)
}

/// Oracle 系把空串当 NULL，迁到不这样处理的库后，非空的字符列会多出原来写不进去的空串。
fn empty_string(ctx: &Ctx, p: &Params) -> Check {
    if !matches!(ctx.family(), Family::Oracle | Family::Dameng) {
        return Check::NotApplicable;
    }
    let tgt = target(p);
    if tgt.oracle_mode() || matches!(tgt.family(), Family::Oracle | Family::Dameng) {
        return Check::NotApplicable;
    }
    let db = label(p);
    let mut out = Vec::new();
    for t in ctx.tables() {
        for c in t.columns.iter().filter(|c| !c.nullable && matches!(c.data_type.logical, LogicalType::Char { .. } | LogicalType::VarChar { .. })) {
            out.push(Finding::column(t, c, msg!("lint.issue.target_empty_string", target = db.clone())));
        }
    }
    Check::Findings(out)
}

/// 目标库没有的对象类型：同义词、包、物化视图。
fn objects(ctx: &Ctx, p: &Params) -> Check {
    if !ctx.input.objects_known {
        return Check::Unknown(msg!("lint.unknown.no_metadata"));
    }
    let tgt = target(p);
    let mysql = tgt.family() == Family::MySql;
    let oracle_like = tgt.oracle_mode() || matches!(tgt.family(), Family::Oracle | Family::Dameng);
    let db = label(p);
    let s = &ctx.input.schema;
    let mut out = Vec::new();
    if !oracle_like && tgt.variant() != Variant::OpenGauss {
        for x in &s.synonyms {
            out.push(Finding::object(&x.name, msg!("lint.issue.target_synonym", target = db.clone())));
        }
    }
    if !oracle_like {
        for r in s.routines.iter().filter(|r| {
            matches!(r.kind, RoutineKind::Package | RoutineKind::PackageBody)
        }) {
            out.push(Finding::object(&r.name, msg!("lint.issue.target_package", target = db.clone())));
        }
    }
    if mysql {
        for v in &s.materialized_views {
            out.push(Finding::object(&v.name, msg!("lint.issue.target_mview", target = db.clone())));
        }
    }
    Check::Findings(out)
}

#[cfg(test)]
mod tests {
    use datluma_core::LogicalType;
    use datluma_core::schema::Synonym;
    use serde_json::json;

    use super::super::testing::*;

    #[test]
    fn reserved_words_of_the_target() {
        // LEVEL 在达梦是保留字，在 MySQL 不是
        let i = input(schema(vec![table("T1", vec![int("LEVEL"), int("NAME1")])]), datluma_dialect::Family::MySql);
        assert_eq!(objects(&i, "target.reserved", json!({"target_db": "dameng"})), ["T1.LEVEL"]);
    }

    #[test]
    fn quoted_names_change_case_in_the_target() {
        let i = input(schema(vec![table("Orders", vec![int("ID")])]), datluma_dialect::Family::Oracle);
        assert_eq!(objects(&i, "target.case_fold", json!({"target_db": "kingbase_pg"})), ["Orders"]);
        let plain = input(schema(vec![table("ORDERS", vec![int("ID")])]), datluma_dialect::Family::Oracle);
        assert!(objects(&plain, "target.case_fold", json!({"target_db": "kingbase_pg"})).is_empty());
    }

    #[test]
    fn migration_notes_become_issues() {
        let i = input(
            schema(vec![table("T1", vec![col("C1", "BFILE", LogicalType::Other), int("ID")])]),
            datluma_dialect::Family::Oracle,
        );
        let found = objects(&i, "target.migrate", json!({"target_db": "opengauss"}));
        assert!(found.iter().any(|o| o == "T1.C1"), "{found:?}");
    }

    #[test]
    fn empty_string_only_from_oracle_to_non_oracle() {
        let o = input(schema(vec![table("T1", vec![varchar("NAME", 20)])]), datluma_dialect::Family::Oracle);
        assert_eq!(objects(&o, "target.empty_string", json!({"target_db": "kingbase_pg"})), ["T1.NAME"]);
        let same = outcome(&o, "target.empty_string", json!({"target_db": "kingbase_oracle"}));
        assert!(matches!(same, super::super::Outcome::NotApplicable));
    }

    #[test]
    fn synonyms_into_mysql_like_targets() {
        let mut s = schema(vec![]);
        s.synonyms.push(Synonym { name: "S1".into(), target_schema: None, target_name: "T".into(), db_link: None });
        let i = input(s, datluma_dialect::Family::Oracle);
        assert_eq!(objects(&i, "target.objects", json!({"target_db": "oceanbase"})), ["S1"]);
        assert!(objects(&i, "target.objects", json!({"target_db": "dameng"})).is_empty());
    }
}
