//! 数据比对与同步：两个库的一个模式，按表名配对、按主键比对数据，生成让目标与源一致的 INSERT、UPDATE、DELETE，
//! 预览后作为任务执行（一个事务）。只做一次性的比对同步，不做持续同步。
//!
//! 比对按主键分块：源表按主键顺序每次读一块，目标按这一块的主键精确取回（不用范围条件，两边排序规则不同也不会错位），
//! 两边都换算成目标列的类型规整后算哈希，整块相同就跳过，不同再逐行找出差异。目标独有的行再按目标主键分块、
//! 到源里查一遍得出。差异的行记在服务端，同步时据此生成语句（数据编辑的语句生成），不重新比对。

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex};

use datluma_core::schema::{Column, Table};
use datluma_core::{Error, Msg, Result, Value, msg};
use datluma_dialect::RowChange;
use datluma_dialect::migrate::data::{
    TableRead, identity_insert_sql, identity_reset_sql, keys_params, keyset_params,
};
use datluma_dialect::{Compat, Dialect, Family};
use datluma_driver::{Connection, ExecEvent};
use serde::{Deserialize, Serialize};

use crate::design::{Part, Run};
use crate::export::EXPORT_LOB_LIMIT;
use crate::migrate::values::{key_text, normalize, to_target};
use crate::operator::Operator;
use crate::policy::{ExecContext, Operation, ask, report};
use crate::profile::Profile;
use crate::service::Service;
use crate::task::{TaskHandle, TaskKind, TaskPhase};

/// 每块的行数上限；复合主键时按参数个数缩小（SQL Server 一条语句至多 2100 个参数）。
const CHUNK_ROWS: usize = 500;
const CHUNK_PARAMS: usize = 1000;
/// 一次比对记下的差异行数上限，超出的表不能在这里同步（数据差得太多，改用迁移）。
pub const MAX_CHANGES: u64 = 100_000;
/// 每张表列出的差异样例条数。
const SAMPLES: usize = 20;
/// 预览中列出的语句条数。
const PREVIEW_STATEMENTS: usize = 500;

/// 一边：连接的一个模式。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DataSide {
    pub profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
    pub schema: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DataCompareRequest {
    pub source: DataSide,
    pub target: DataSide,
    /// 只比这些表（源表名）；为空时比两边同名的全部表。
    #[serde(default)]
    pub tables: Vec<String>,
    /// 从迁移结果打开时的迁移编号：比对结束后把结论写回迁移记录（进迁移报告）。
    #[serde(default)]
    pub migration: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RowDiffKind {
    Insert,
    Update,
    Delete,
}

/// 一处差异的样例：主键和（修改时）不同的列。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RowSample {
    pub kind: RowDiffKind,
    pub key: String,
    pub columns: Vec<String>,
}

/// 一张表的比对结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TableDataDiff {
    pub source: String,
    pub target: String,
    pub source_rows: u64,
    pub target_rows: u64,
    pub inserts: u64,
    pub updates: u64,
    pub deletes: u64,
    /// 没有比对的原因（没有主键、主键对不上等），或差异太多不能同步。
    pub note: Option<Msg>,
    /// 能否在这里同步（差异都记下了）。
    pub syncable: bool,
    /// 只在一边的列（不比对、不同步）。
    pub ignored_columns: Vec<String>,
    pub samples: Vec<RowSample>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DataCompareResult {
    pub source: DataSide,
    pub target: DataSide,
    pub tables: Vec<TableDataDiff>,
}

/// 同步：比对任务的编号和要同步的表（源表名）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct DataSyncRequest {
    pub compare: String,
    pub tables: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DataSyncPreview {
    pub statements: u64,
    /// 前 500 条语句（值写成字面量）。
    pub text: String,
    pub truncated: bool,
    /// 在一个事务中执行（GBase 8a 不能回滚，逐条提交）。
    pub transactional: bool,
    pub denied: Option<Msg>,
    pub confirm: Vec<Msg>,
}

/// 一张表记下的差异：目标表的结构和改动。
struct TableChanges {
    target: Table,
    changes: Vec<RowChange>,
}

/// 记在服务端的一次比对。
struct Stored {
    owner: String,
    result: DataCompareResult,
    target_profile: Profile,
    target_dialect: Dialect,
    changes: BTreeMap<String, TableChanges>,
}

/// 比对结果（按比对任务的编号），同步时取用。只留最近几次。
#[derive(Default)]
pub struct DataDiffs {
    map: Mutex<Vec<(String, Arc<Stored>)>>,
}

const KEEP_DIFFS: usize = 5;

impl DataDiffs {
    fn put(&self, id: String, s: Stored) {
        if let Ok(mut m) = self.map.lock() {
            m.retain(|(k, _)| k != &id);
            m.push((id, Arc::new(s)));
            let extra = m.len().saturating_sub(KEEP_DIFFS);
            m.drain(..extra);
        }
    }

    fn get(&self, id: &str) -> Result<Arc<Stored>> {
        let me = Operator::current().id;
        self.map
            .lock()
            .ok()
            .and_then(|m| m.iter().find(|(k, s)| k == id && s.owner == me).map(|(_, s)| s.clone()))
            .ok_or_else(|| Error::not_found(msg!("datacompare.not_found", id = id)))
    }
}

/// 一张要比对的表：两边的列（对应位置）、主键在列中的位置。
struct Pair {
    source: Table,
    target: Table,
    /// 两边共有的列：源列名、目标列。
    source_columns: Vec<String>,
    target_columns: Vec<Column>,
    /// 主键在 `source_columns` 中的位置。
    key: Vec<usize>,
    ignored: Vec<String>,
}

fn same_name(a: &str, b: &str) -> bool {
    a == b || a.eq_ignore_ascii_case(b)
}

/// 配对两张表的列：共有的列（不含目标的生成列），主键必须两边一致。
fn pair_tables(source: Table, target: Table) -> std::result::Result<Pair, Msg> {
    let pk = source.primary_key.as_ref().map(|p| p.columns.clone()).unwrap_or_default();
    if pk.is_empty() {
        return Err(msg!("datacompare.no_key"));
    }
    let tpk = target.primary_key.as_ref().map(|p| p.columns.clone()).unwrap_or_default();
    if tpk.len() != pk.len() || !pk.iter().all(|c| tpk.iter().any(|t| same_name(c, t))) {
        return Err(msg!("datacompare.key_mismatch"));
    }
    let (mut source_columns, mut target_columns, mut ignored) = (Vec::new(), Vec::new(), Vec::new());
    for c in &source.columns {
        match target.columns.iter().find(|t| same_name(&t.name, &c.name)) {
            Some(t) if t.generated.is_none() => {
                source_columns.push(c.name.clone());
                target_columns.push(t.clone());
            }
            Some(_) => {}
            None => ignored.push(c.name.clone()),
        }
    }
    for t in &target.columns {
        if t.generated.is_none() && !source.columns.iter().any(|c| same_name(&c.name, &t.name)) {
            ignored.push(t.name.clone());
        }
    }
    let key = pk
        .iter()
        .map(|k| source_columns.iter().position(|c| same_name(c, k)))
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| msg!("datacompare.key_mismatch"))?;
    Ok(Pair { source, target, source_columns, target_columns, key, ignored })
}

/// 读完一个查询的全部行。
pub(crate) async fn read_rows(
    conn: &mut Box<dyn Connection>,
    sql: &str,
    params: &[Value],
) -> Result<Vec<Vec<Value>>> {
    let mut stream = conn.execute(sql, params).await?;
    let mut rows = Vec::new();
    while let Some(ev) = stream.next(1000).await? {
        if let ExecEvent::Rows(r) = ev {
            rows.extend(r);
        }
    }
    Ok(rows)
}

/// 每块的行数。
pub(crate) fn chunk_rows(key_len: usize) -> usize {
    (CHUNK_PARAMS / key_len.max(1)).clamp(1, CHUNK_ROWS)
}

/// 一边的连接和读法。
pub(crate) struct Reader<'a> {
    pub conn: Box<dyn Connection>,
    pub dialect: Dialect,
    pub schema: &'a str,
}

impl Reader<'_> {
    /// 按主键顺序读一块：`last` 之后的至多 `n` 行。
    pub(crate) async fn chunk(
        &mut self,
        read: &TableRead<'_>,
        last: Option<&[Value]>,
        n: usize,
    ) -> Result<Vec<Vec<Value>>> {
        let sql = self.dialect.paginate(&read.select(&self.dialect, last), 0, n as u64);
        let params = last.map(keyset_params).unwrap_or_default();
        read_rows(&mut self.conn, &sql, &params).await
    }

    /// 按主键精确取回这些行。
    pub(crate) async fn by_keys(
        &mut self,
        read: &TableRead<'_>,
        keys: &[Vec<Value>],
    ) -> Result<Vec<Vec<Value>>> {
        if keys.is_empty() {
            return Ok(vec![]);
        }
        let sql = read.rows_by_keys(&self.dialect, keys);
        read_rows(&mut self.conn, &sql, &keys_params(keys)).await
    }
}

/// 规整后的一行（换算成目标列的类型写成文本）。
pub(crate) fn normalized(row: &[Value], cols: &[Column], empty_is_null: bool) -> Vec<String> {
    row.iter().zip(cols).map(|(v, c)| normalize(v, c, empty_is_null)).collect()
}

fn hash_rows<'a>(rows: impl Iterator<Item = &'a Vec<String>>) -> u64 {
    let mut h = DefaultHasher::new();
    for r in rows {
        r.hash(&mut h);
    }
    h.finish()
}

/// 主键的规整文本（两边配对用）。
pub(crate) fn key_of(norm: &[String], key: &[usize]) -> Vec<String> {
    key.iter().map(|&i| norm[i].clone()).collect()
}

/// 一张表的比对过程中的状态。
struct Diffing<'a> {
    diff: TableDataDiff,
    changes: Vec<RowChange>,
    /// 还能记下的差异行数（所有表共用）。
    budget: &'a mut u64,
}

impl Diffing<'_> {
    fn record(
        &mut self,
        kind: RowDiffKind,
        key: &[Value],
        columns: Vec<String>,
        change: impl FnOnce() -> Result<RowChange>,
    ) -> Result<()> {
        match kind {
            RowDiffKind::Insert => self.diff.inserts += 1,
            RowDiffKind::Update => self.diff.updates += 1,
            RowDiffKind::Delete => self.diff.deletes += 1,
        }
        if self.diff.samples.len() < SAMPLES {
            self.diff.samples.push(RowSample { kind, key: key_text(key), columns });
        }
        if self.diff.syncable {
            if *self.budget == 0 {
                self.diff.syncable = false;
                self.diff.note = Some(msg!("datacompare.too_many", max = MAX_CHANGES));
                self.changes.clear();
            } else {
                *self.budget -= 1;
                self.changes.push(change()?);
            }
        }
        Ok(())
    }
}

/// 目标列名到值的映射（只取 `idx` 这些位置）。
fn value_map(
    pair: &Pair,
    row: &[Value],
    idx: impl Iterator<Item = usize>,
) -> Result<BTreeMap<String, Value>> {
    idx.map(|i| Ok((pair.target_columns[i].name.clone(), to_target(&row[i], &pair.target_columns[i])?)))
        .collect()
}

/// 比对一张表。
async fn diff_table(
    pair: &Pair,
    src: &mut Reader<'_>,
    tgt: &mut Reader<'_>,
    task: &TaskHandle,
    budget: &mut u64,
) -> Result<(TableDataDiff, Vec<RowChange>)> {
    let empty_is_null = tgt.dialect.family() == Family::Oracle || tgt.dialect.compat() == Compat::Oracle;
    let target_names: Vec<String> = pair.target_columns.iter().map(|c| c.name.clone()).collect();
    let source_key: Vec<String> = pair.key.iter().map(|&i| pair.source_columns[i].clone()).collect();
    let target_key: Vec<String> = pair.key.iter().map(|&i| target_names[i].clone()).collect();
    let src_read = TableRead {
        schema: src.schema,
        table: &pair.source.name,
        columns: &pair.source_columns,
        key: &source_key,
        filter: None,
    };
    let tgt_read = TableRead {
        schema: tgt.schema,
        table: &pair.target.name,
        columns: &target_names,
        key: &target_key,
        filter: None,
    };
    let mut d = Diffing {
        diff: TableDataDiff {
            source: pair.source.name.clone(),
            target: pair.target.name.clone(),
            source_rows: 0,
            target_rows: 0,
            inserts: 0,
            updates: 0,
            deletes: 0,
            note: None,
            syncable: true,
            ignored_columns: pair.ignored.clone(),
            samples: vec![],
        },
        changes: vec![],
        budget,
    };
    let n = chunk_rows(pair.key.len());
    let all: Vec<usize> = (0..pair.target_columns.len()).collect();
    // 第一遍：源按主键分块，目标按主键取回同一批
    let mut last: Option<Vec<Value>> = None;
    loop {
        if task.cancelled() {
            return Err(Error::Cancelled);
        }
        let rows = src.chunk(&src_read, last.as_deref(), n).await?;
        if rows.is_empty() {
            break;
        }
        d.diff.source_rows += rows.len() as u64;
        task.update(|s| s.progress.rows_read += rows.len() as u64);
        last = rows.last().map(|r| pair.key.iter().map(|&i| r[i].clone()).collect());
        let keys: Vec<Vec<Value>> = rows
            .iter()
            .map(|r| {
                pair.key
                    .iter()
                    .map(|&i| to_target(&r[i], &pair.target_columns[i]))
                    .collect::<Result<Vec<_>>>()
            })
            .collect::<Result<_>>()?;
        let found = tgt.by_keys(&tgt_read, &keys).await?;
        let src_norm: Vec<Vec<String>> =
            rows.iter().map(|r| normalized(r, &pair.target_columns, empty_is_null)).collect();
        let tgt_norm: Vec<Vec<String>> =
            found.iter().map(|r| normalized(r, &pair.target_columns, empty_is_null)).collect();
        // 整块相同（行数相同、按主键排好后哈希相同）就跳过
        if src_norm.len() == tgt_norm.len() {
            let mut a: Vec<&Vec<String>> = src_norm.iter().collect();
            let mut b: Vec<&Vec<String>> = tgt_norm.iter().collect();
            a.sort_by_key(|r| key_of(r, &pair.key));
            b.sort_by_key(|r| key_of(r, &pair.key));
            if hash_rows(a.into_iter()) == hash_rows(b.into_iter()) {
                continue;
            }
        }
        let by_key: HashMap<Vec<String>, usize> =
            tgt_norm.iter().enumerate().map(|(i, r)| (key_of(r, &pair.key), i)).collect();
        for (i, row) in rows.iter().enumerate() {
            let key_values: Vec<Value> = pair.key.iter().map(|&k| row[k].clone()).collect();
            match by_key.get(&key_of(&src_norm[i], &pair.key)) {
                None => d.record(RowDiffKind::Insert, &key_values, vec![], || {
                    Ok(RowChange::Insert { values: value_map(pair, row, all.iter().copied())? })
                })?,
                Some(&j) => {
                    let changed: Vec<usize> = (0..pair.target_columns.len())
                        .filter(|&c| !pair.key.contains(&c) && src_norm[i][c] != tgt_norm[j][c])
                        .collect();
                    if changed.is_empty() {
                        continue;
                    }
                    let names = changed.iter().map(|&c| pair.target_columns[c].name.clone()).collect();
                    d.record(RowDiffKind::Update, &key_values, names, || {
                        Ok(RowChange::Update {
                            key: value_map(pair, row, pair.key.iter().copied())?,
                            // 不带原值：同步就是让目标与源一致
                            original: BTreeMap::new(),
                            values: value_map(pair, row, changed.iter().copied())?,
                        })
                    })?;
                }
            }
        }
    }
    // 第二遍：目标独有的行。按目标主键分块，到源里查
    let key_cols: Vec<Column> = pair.key.iter().map(|&i| pair.target_columns[i].clone()).collect();
    let tgt_keys = TableRead { columns: &target_key, ..tgt_read };
    let src_keys = TableRead { columns: &source_key, ..src_read };
    let source_key_cols: Vec<&Column> = pair
        .key
        .iter()
        .map(|&i| {
            pair.source
                .columns
                .iter()
                .find(|c| same_name(&c.name, &pair.source_columns[i]))
                .expect("source column")
        })
        .collect();
    let mut last: Option<Vec<Value>> = None;
    loop {
        if task.cancelled() {
            return Err(Error::Cancelled);
        }
        let rows = tgt.chunk(&tgt_keys, last.as_deref(), n).await?;
        if rows.is_empty() {
            break;
        }
        d.diff.target_rows += rows.len() as u64;
        last = rows.last().cloned();
        let keys: Vec<Vec<Value>> = rows
            .iter()
            .map(|r| r.iter().zip(&source_key_cols).map(|(v, c)| to_target(v, c)).collect::<Result<Vec<_>>>())
            .collect::<Result<_>>()?;
        let found = src.by_keys(&src_keys, &keys).await?;
        let present: std::collections::HashSet<Vec<String>> =
            found.iter().map(|r| normalized(r, &key_cols, empty_is_null)).collect();
        for row in &rows {
            if present.contains(&normalized(row, &key_cols, empty_is_null)) {
                continue;
            }
            d.record(RowDiffKind::Delete, row, vec![], || {
                let key = key_cols.iter().zip(row).map(|(c, v)| (c.name.clone(), v.clone())).collect();
                Ok(RowChange::Delete { key })
            })?;
        }
    }
    let Diffing { diff, changes, .. } = d;
    Ok((diff, changes))
}

impl Service {
    pub(crate) async fn open_reader<'a>(&self, side: &'a DataSide) -> Result<(Profile, Reader<'a>)> {
        let profile = self.profile(&side.profile)?.in_catalog(side.catalog.as_deref());
        let password = self.password(&profile.id).await?;
        let (mut conn, dialect) = self.registry.connect(&profile, password).await?;
        conn.set_lob_limit(EXPORT_LOB_LIMIT);
        // 只读：结束时回滚
        let _ = conn.set_autocommit(false).await;
        Ok((profile, Reader { conn, dialect, schema: &side.schema }))
    }

    /// 开始比对（后台任务）。结束后用 `data_compare_result` 取结果。
    pub async fn start_data_compare(self: &Arc<Self>, req: DataCompareRequest) -> Result<String> {
        let (sp, tp) = (
            self.profile(&req.source.profile)?.in_catalog(req.source.catalog.as_deref()),
            self.profile(&req.target.profile)?.in_catalog(req.target.catalog.as_deref()),
        );
        let (source_tables, target_tables) = (
            self.metadata.tables(&sp, &req.source.schema, None).await?,
            self.metadata.tables(&tp, &req.target.schema, None).await?,
        );
        let mut pairs: Vec<std::result::Result<Pair, (String, String, Msg)>> = Vec::new();
        for s in source_tables {
            if !req.tables.is_empty() && !req.tables.iter().any(|t| t == &s.name) {
                continue;
            }
            let Some(t) = target_tables
                .iter()
                .find(|t| t.name == s.name)
                .or_else(|| target_tables.iter().find(|t| same_name(&t.name, &s.name)))
            else {
                continue;
            };
            let (sn, tn) = (s.name.clone(), t.name.clone());
            pairs.push(pair_tables(s, t.clone()).map_err(|m| (sn, tn, m)));
        }
        if pairs.is_empty() {
            return Err(Error::invalid(msg!("datacompare.no_tables")));
        }
        // 读两边的数据算作比对功能的查询：先问执行策略
        let policy = self.sessions.policy();
        let sd = self.metadata.dialect(&sp).await?;
        let td = self.metadata.dialect(&tp).await?;
        let (sctx, tctx) =
            (ExecContext::new(&sp, sd, Operation::Compare), ExecContext::new(&tp, td, Operation::Compare));
        let mut reads = Vec::new();
        for p in pairs.iter().flatten() {
            let s = format!("SELECT * FROM {}", sd.qualified(Some(&req.source.schema), &p.source.name));
            let t = format!("SELECT * FROM {}", td.qualified(Some(&req.target.schema), &p.target.name));
            for (ctx, sql) in [(&sctx, s), (&tctx, t)] {
                if let Some(e) = ask(&policy, ctx, &sql).await.1.into_error() {
                    return Err(e);
                }
                reads.push((ctx.clone(), sql));
            }
        }
        let task = self.tasks.create(TaskKind::DataCompare)?;
        let mut id = String::new();
        task.update(|s| {
            id = s.id.clone();
            s.phase = TaskPhase::Scanning;
            s.progress.statements_total = pairs.len() as u64;
        });
        let owner = Operator::current().id;
        let service = self.clone();
        let task_id = id.clone();
        tokio::spawn(async move {
            let result = service.run_data_compare(&task, &req, pairs).await;
            let outcome = result.as_ref().map(|_| 0u64).map_err(Clone::clone);
            for (ctx, sql) in &reads {
                report(&policy, ctx, sql, &outcome).await;
            }
            let result = result.map(|(result, changes)| {
                if let Some(m) = &req.migration
                    && let Err(e) = service.record_migration_compare(m, &task_id, &result)
                {
                    tracing::warn!("写回迁移记录 {m} 的比对结论失败：{e}");
                }
                service
                    .data_diffs
                    .put(task_id, Stored { owner, result, target_profile: tp, target_dialect: td, changes });
            });
            task.finish(result);
        });
        Ok(id)
    }

    async fn run_data_compare(
        &self,
        task: &TaskHandle,
        req: &DataCompareRequest,
        pairs: Vec<std::result::Result<Pair, (String, String, Msg)>>,
    ) -> Result<(DataCompareResult, BTreeMap<String, TableChanges>)> {
        let (_, mut src) = self.open_reader(&req.source).await?;
        let (_, mut tgt) = match self.open_reader(&req.target).await {
            Ok(r) => r,
            Err(e) => {
                let _ = src.conn.close().await;
                return Err(e);
            }
        };
        let mut budget = MAX_CHANGES;
        let mut tables = Vec::new();
        let mut changes = BTreeMap::new();
        let outcome = async {
            for p in pairs {
                match p {
                    Err((source, target, note)) => tables.push(TableDataDiff {
                        source,
                        target,
                        source_rows: 0,
                        target_rows: 0,
                        inserts: 0,
                        updates: 0,
                        deletes: 0,
                        note: Some(note),
                        syncable: false,
                        ignored_columns: vec![],
                        samples: vec![],
                    }),
                    Ok(pair) => {
                        let (diff, list) = diff_table(&pair, &mut src, &mut tgt, task, &mut budget).await?;
                        if diff.syncable && !list.is_empty() {
                            changes.insert(
                                pair.source.name.clone(),
                                TableChanges { target: pair.target.clone(), changes: list },
                            );
                        }
                        tables.push(diff);
                    }
                }
                task.update(|s| s.progress.statements_done += 1);
            }
            Ok::<_, Error>(())
        }
        .await;
        for mut r in [src, tgt] {
            let _ = r.conn.rollback().await;
            let _ = r.conn.close().await;
        }
        outcome?;
        Ok((DataCompareResult { source: req.source.clone(), target: req.target.clone(), tables }, changes))
    }

    /// 比对结果。
    pub fn data_compare_result(&self, id: &str) -> Result<DataCompareResult> {
        Ok(self.data_diffs.get(id)?.result.clone())
    }

    /// 要同步的表生成的语句：每张表先删、再改、后插（数据编辑的语句生成），要写自增列时前后开关 IDENTITY_INSERT。
    fn data_sync_parts(stored: &Stored, tables: &[String]) -> Result<Vec<Part>> {
        let d = stored.target_dialect;
        let schema = &stored.result.target.schema;
        let (mut parts, mut resets) = (Vec::new(), Vec::new());
        for name in tables {
            let Some(tc) = stored.changes.get(name) else { continue };
            let statements = d.change_statements(schema, &tc.target, &tc.changes)?;
            let identity = tc.target.columns.iter().any(|c| c.auto_increment)
                && tc.changes.iter().any(|c| matches!(c, RowChange::Insert { .. }));
            let on = identity.then(|| identity_insert_sql(&d, schema, &tc.target.name, true)).flatten();
            let off = identity.then(|| identity_insert_sql(&d, schema, &tc.target.name, false)).flatten();
            parts.extend(on.map(Part::Sql));
            parts.extend(statements.into_iter().map(|s| Part::Sql(s.preview)));
            parts.extend(off.map(Part::Sql));
            // 写了自增列的显式值：把计数器推到最大值之后（PG 的序列、Oracle 的标识列）。放在最后：
            // Oracle 的 ALTER TABLE 会隐式提交
            if identity {
                for c in tc.target.columns.iter().filter(|c| c.auto_increment) {
                    resets.extend(identity_reset_sql(&d, schema, &tc.target.name, &c.name)?.map(Part::Sql));
                }
            }
        }
        if parts.is_empty() {
            return Err(Error::invalid(msg!("design.no_changes")));
        }
        parts.extend(resets);
        Ok(parts)
    }

    /// 预览同步：语句条数、前 500 条，以及执行策略的检查结果。
    pub async fn preview_data_sync(&self, req: &DataSyncRequest) -> Result<DataSyncPreview> {
        let stored = self.data_diffs.get(&req.compare)?;
        let parts = Self::data_sync_parts(&stored, &req.tables)?;
        let texts: Vec<String> = parts.iter().flat_map(Part::texts).collect();
        let (denied, confirm) = self
            .check_policy(&stored.target_profile, stored.target_dialect, Operation::Compare, &texts)
            .await;
        let shown: Vec<&String> = texts.iter().take(PREVIEW_STATEMENTS).collect();
        Ok(DataSyncPreview {
            statements: texts.len() as u64,
            text: shown.iter().map(|s| format!("{s};")).collect::<Vec<_>>().join("\n"),
            truncated: texts.len() > PREVIEW_STATEMENTS,
            transactional: stored.target_dialect.variant() != datluma_dialect::Variant::Gbase8a,
            denied,
            confirm,
        })
    }

    /// 执行同步（任务，目标上一个事务；GBase 8a 不能回滚，逐条提交）。
    pub async fn start_data_sync(self: &Arc<Self>, req: DataSyncRequest) -> Result<String> {
        let stored = self.data_diffs.get(&req.compare)?;
        let parts = Self::data_sync_parts(&stored, &req.tables)?;
        let texts: Vec<String> = parts.iter().flat_map(Part::texts).collect();
        let (denied, _) = self
            .check_policy(&stored.target_profile, stored.target_dialect, Operation::Compare, &texts)
            .await;
        if let Some(reason) = denied {
            return Err(Error::Denied { reason });
        }
        let profile = stored.target_profile.clone();
        let password = self.password(&profile.id).await?;
        let task = self.tasks.create(TaskKind::Sync)?;
        let mut id = String::new();
        task.update(|s| {
            id = s.id.clone();
            s.phase = TaskPhase::Executing;
            s.progress.statements_total = texts.len() as u64;
        });
        let service = self.clone();
        let dialect = stored.target_dialect;
        let schema = stored.result.target.schema.clone();
        let ctx = ExecContext::new(&profile, dialect, Operation::Compare);
        tokio::spawn(async move {
            let run =
                Run { service: &service, task: &task, profile: &profile, dialect, schema: &schema, ctx };
            let result = run.execute_data(parts, password).await;
            service.metadata.cache().invalidate(&profile.id, Some(&schema));
            task.finish(result);
        });
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use datluma_core::schema::PrimaryKey;
    use datluma_core::{ColumnType, LogicalType};

    use super::*;

    fn col(name: &str, logical: LogicalType) -> Column {
        Column {
            name: name.into(),
            ordinal: 1,
            data_type: ColumnType { native: "x".into(), logical },
            nullable: true,
            default: None,
            comment: None,
            auto_increment: false,
            generated: None,
        }
    }

    fn table(name: &str, cols: Vec<Column>, pk: &[&str]) -> Table {
        Table {
            name: name.into(),
            columns: cols,
            primary_key: (!pk.is_empty())
                .then(|| PrimaryKey { name: None, columns: pk.iter().map(|s| s.to_string()).collect() }),
            ..Default::default()
        }
    }

    #[test]
    fn pairs_common_columns_and_requires_matching_key() {
        let int = LogicalType::Int { bits: 32 };
        let s = table(
            "t",
            vec![col("id", int.clone()), col("name", LogicalType::Text), col("only_src", LogicalType::Text)],
            &["id"],
        );
        let mut generated = col("g", LogicalType::Text);
        generated.generated = Some("x".into());
        let t = table(
            "T",
            vec![
                col("ID", int.clone()),
                col("NAME", LogicalType::Text),
                generated,
                col("only_tgt", LogicalType::Text),
            ],
            &["ID"],
        );
        let p = pair_tables(s.clone(), t).unwrap();
        assert_eq!(p.source_columns, ["id", "name"]);
        assert_eq!(p.target_columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["ID", "NAME"]);
        assert_eq!(p.key, [0]);
        assert_eq!(p.ignored, ["only_src", "only_tgt"]);
        let other_key = table("t", vec![col("id", int.clone()), col("name", LogicalType::Text)], &["name"]);
        assert!(pair_tables(s.clone(), other_key).is_err());
        assert!(pair_tables(table("t", vec![col("id", int)], &[]), s).is_err());
    }

    #[test]
    fn chunk_size_respects_parameter_limit() {
        assert_eq!(chunk_rows(1), 500);
        assert_eq!(chunk_rows(4), 250);
        assert_eq!(chunk_rows(5000), 1);
    }
}
