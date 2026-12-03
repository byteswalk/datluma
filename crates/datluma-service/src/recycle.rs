//! 删表前查回收站：是否打开、这张表会不会进回收站、会不会和回收站里的旧副本撞约束名（见方言层 `recycle.rs`）。

use datluma_core::{Result, Value};
use datluma_dialect::meta::MetaRows;
use datluma_dialect::{BinConflict, Dialect, recyclebin_value_on};
use datluma_driver::{Connection, collect_all};
use serde::Serialize;

/// 删表前的检查结果，界面据此决定显示哪些选项。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct DropCheck {
    /// 回收站打开着：可以选"彻底删除，不进回收站"。
    pub recyclebin: bool,
    /// 这张表删了不进回收站（GoldenDB 带外键的表），删了就不能恢复。
    pub skips_recyclebin: bool,
    /// 会和回收站里的旧副本撞名的约束。
    pub conflicts: Vec<BinConflict>,
    /// 进回收站前要先删掉的触发器（GoldenDB 的回收站不收带触发器的表），回收站里的副本不带它们。
    pub triggers: Vec<String>,
}

async fn rows(conn: &mut Box<dyn Connection>, sql: &str) -> Result<MetaRows> {
    let mut stream = conn.execute(sql, &[]).await?;
    MetaRows::from_events(collect_all(stream.as_mut(), 1000).await?)
}

/// 第 `i` 列的文本（按位置取：经 JDBC 时列名的大小写不一定和别名一致）。
fn cell(r: &datluma_dialect::meta::MetaRow<'_>, i: usize) -> Option<String> {
    let name = r.columns().get(i)?;
    match r.get(name) {
        Value::Null => None,
        _ => r.text(name),
    }
}

/// 查这张表的删除检查。`own_foreign_keys` 为 None 时从库里查（对象树删表），重建时由调用方给出（旧表自己的外键）。
pub(crate) async fn drop_check(
    conn: &mut Box<dyn Connection>,
    dialect: &Dialect,
    schema: &str,
    table: &str,
    own_foreign_keys: Option<bool>,
) -> Result<DropCheck> {
    let Some(sql) = dialect.recyclebin_sql() else { return Ok(DropCheck::default()) };
    let recyclebin = match rows(conn, sql).await {
        Ok(r) => r
            .iter()
            .next()
            .and_then(|row| cell(&row, row.columns().len().saturating_sub(1)))
            .is_some_and(|v| recyclebin_value_on(&v)),
        Err(_) => dialect.recyclebin_assumed_on(),
    };
    let mut check = DropCheck { recyclebin, ..Default::default() };
    if !recyclebin || !dialect.recyclebin_collides() {
        return Ok(check);
    }
    check.skips_recyclebin = match own_foreign_keys {
        Some(b) => b,
        None => match dialect.foreign_key_count_sql(schema, table)? {
            Some(sql) => {
                rows(conn, &sql).await?.iter().next().and_then(|r| cell(&r, 0)).is_some_and(|n| n != "0")
            }
            None => false,
        },
    };
    if check.skips_recyclebin {
        return Ok(check);
    }
    if let Some(sql) = dialect.table_triggers_sql(schema, table)? {
        check.triggers = rows(conn, &sql).await?.iter().filter_map(|r| cell(&r, 0)).collect();
    }
    let Some(sql) = dialect.bin_conflicts_sql(schema, table)? else { return Ok(check) };
    for r in rows(conn, &sql).await?.iter() {
        let (Some(bin_table), Some(constraint)) = (cell(&r, 0), cell(&r, 1)) else { continue };
        check.conflicts.push(BinConflict {
            bin_table,
            constraint,
            original_schema: None,
            original_table: None,
            dropped_at: None,
        });
    }
    // 旧副本的来历读不到也不影响处理，只是界面上少一些说明
    let mut bins: Vec<String> = check.conflicts.iter().map(|c| c.bin_table.clone()).collect();
    bins.dedup();
    for bin in bins {
        let Ok(r) = rows(conn, &dialect.bin_origin_sql(&bin)?).await else { continue };
        let Some(row) = r.iter().next() else { continue };
        let (s, t, at) = (cell(&row, 0), cell(&row, 1), cell(&row, 2));
        for c in check.conflicts.iter_mut().filter(|c| c.bin_table == bin) {
            (c.original_schema, c.original_table, c.dropped_at) = (s.clone(), t.clone(), at.clone());
        }
    }
    Ok(check)
}
