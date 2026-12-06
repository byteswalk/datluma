//! 迁移的执行（M5b 设计文档 3.2、3.3、第 5 节）：按迁移记录依次建表、迁数据（按表并行）、建索引和约束、
//! 调整序列和自增、校验；每一步之后保存记录，继续时从记录的步骤接着做。

use std::sync::{Arc, Mutex};
use std::time::Instant;

use datluma_core::{Error, Result, Value, msg};
use datluma_dialect::migrate::StatementKind;
use datluma_dialect::migrate::data::{TableRead, identity_reset_sql, sequence_next_sql, sequence_restart_sql};
use datluma_dialect::{Compat, Dialect, Family};
use datluma_driver::{Connection, ExecEvent};
use serde::Serialize;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use super::copy::{clears, copy_table};
use super::record::{
    Adjustment, MigrationPhase, MigrationRecord, Mismatch, TableCopy, TableState, Verify, now_ms,
};
use super::values::{key_text, normalize, to_target};
use crate::design::Run;
use crate::import::exec;
use crate::policy::{ExecContext, report};
use crate::profile::Profile;
use crate::service::Service;
use crate::task::{TaskFailure, TaskHandle};

/// 任务状态中的迁移进度（`TaskStatus::migration`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MigrationProgress {
    pub record: String,
    pub phase: MigrationPhase,
    pub tables: Vec<TableView>,
    /// 按正在搬运的表合计速度估计的剩余时间（还没有速度、或没有行数估计时为空）。
    pub remaining_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TableView {
    pub source: String,
    pub target: String,
    pub state: TableState,
    pub rows: u64,
    pub skipped: u64,
    pub estimate: Option<u64>,
    pub elapsed_ms: u64,
    /// 每秒行数：搬运中按这一轮算，完成后按总用时算。
    pub rate: Option<u64>,
    /// 按行数估计和当前速度算的剩余时间。
    pub remaining_ms: Option<u64>,
    pub error: Option<String>,
    pub verify: Option<Verify>,
}

/// 执行中共用的上下文（每张表的搬运在各自的任务中进行，所以都是可以复制的）。
#[derive(Clone)]
pub(crate) struct Ctx {
    pub service: Arc<Service>,
    pub task: TaskHandle,
    pub record: Arc<Mutex<MigrationRecord>>,
    pub source: Profile,
    pub target: Profile,
    pub source_dialect: Dialect,
    pub target_dialect: Dialect,
    pub source_password: String,
    pub target_password: String,
    /// 目标库上写入的策略上下文。
    pub exec: ExecContext,
}

fn lock_error() -> Error {
    Error::internal(msg!("internal.lock_poisoned", lock = "migration"))
}

impl Ctx {
    pub fn with<R>(&self, f: impl FnOnce(&mut MigrationRecord) -> R) -> Result<R> {
        Ok(f(&mut *self.record.lock().map_err(|_| lock_error())?))
    }

    pub fn snapshot(&self) -> Result<MigrationRecord> {
        self.with(|r| r.clone())
    }

    /// 保存记录，并更新任务状态中的进度。
    pub fn save(&self) -> Result<()> {
        let r = self.with(|r| {
            r.updated_at = now_ms();
            r.clone()
        })?;
        self.service.migrations.save(&r)?;
        self.task.update(|s| s.migration = Some(progress(&r)));
        Ok(())
    }

    pub fn source_schema(&self) -> Result<String> {
        self.with(|r| r.plan.source.schema.clone())
    }

    pub fn target_schema(&self) -> Result<String> {
        self.with(|r| r.plan.target.schema.clone())
    }

    pub async fn connect_source(&self) -> Result<Box<dyn Connection>> {
        let (mut c, _) = self.service.registry.connect(&self.source, self.source_password.clone()).await?;
        if let Some(sql) = self.source_dialect.schema_switch_sql(&self.source_schema()?) {
            exec(&mut c, &sql, &[]).await?;
        }
        Ok(c)
    }

    pub async fn connect_target(&self) -> Result<Box<dyn Connection>> {
        let (mut c, _) = self.service.registry.connect(&self.target, self.target_password.clone()).await?;
        if let Some(sql) = self.target_dialect.schema_switch_sql(&self.target_schema()?) {
            exec(&mut c, &sql, &[]).await?;
        }
        // SQLite：表按并行顺序写入，子表可能先于父表，写入时关闭外键（源数据本身满足外键）
        for sql in self.target_dialect.design_prelude() {
            exec(&mut c, sql, &[]).await?;
        }
        Ok(c)
    }

    /// 把目标库上一条语句（或一张表的摘要）的结果告诉策略。
    pub async fn report(&self, sql: &str, result: &Result<u64>) {
        report(&self.service.sessions.policy(), &self.exec, sql, result).await;
    }

    fn run(&self) -> Run<'_> {
        Run {
            service: &self.service,
            task: &self.task,
            profile: &self.target,
            dialect: self.target_dialect,
            schema: "",
            ctx: self.exec.clone(),
        }
    }
}

pub fn progress(r: &MigrationRecord) -> MigrationProgress {
    let tables: Vec<TableView> = r
        .copies
        .iter()
        .filter_map(|c| {
            let p = r.tables.get(&c.source)?;
            let live = p.run_started.map(|(at, rows)| (at.elapsed().as_millis() as u64, rows));
            let (rate, remaining_ms) = speed(p.state, p.rows, p.estimate, p.elapsed_ms, live);
            Some(TableView {
                source: c.source.clone(),
                target: c.target.clone(),
                state: p.state,
                rows: p.rows,
                skipped: p.skipped,
                estimate: p.estimate,
                elapsed_ms: p.elapsed_ms + live.map_or(0, |(ms, _)| ms),
                rate,
                remaining_ms,
                error: p.error.clone(),
                verify: p.verify.clone(),
            })
        })
        .collect();
    let remaining_ms = overall_remaining(&tables);
    MigrationProgress { record: r.id.clone(), phase: r.phase, tables, remaining_ms }
}

/// 一张表的速度（行/秒）和剩余时间。`live` 是这一轮已用的毫秒数和开始时的行数；不足 1 秒或还没写入时不算速度。
pub(crate) fn speed(
    state: TableState,
    rows: u64,
    estimate: Option<u64>,
    elapsed_ms: u64,
    live: Option<(u64, u64)>,
) -> (Option<u64>, Option<u64>) {
    match (state, live) {
        (TableState::Copying, Some((ms, start_rows))) => {
            let done = rows.saturating_sub(start_rows);
            if ms < 1000 || done == 0 {
                return (None, None);
            }
            let rate = done * 1000 / ms;
            let remaining = estimate
                .filter(|_| rate > 0)
                .map(|e| e.saturating_sub(rows) * 1000 / rate.max(1));
            (Some(rate.max(1)), remaining)
        }
        (TableState::Done, _) if elapsed_ms >= 1000 && rows > 0 => (Some(rows * 1000 / elapsed_ms), None),
        _ => (None, None),
    }
}

/// 整体剩余时间：没迁完的表按行数估计合计剩余行数，除以正在搬运的表的速度之和（并行时各表同时进行）。
pub(crate) fn overall_remaining(tables: &[TableView]) -> Option<u64> {
    let rate: u64 = tables.iter().filter(|t| t.state == TableState::Copying).filter_map(|t| t.rate).sum();
    if rate == 0 {
        return None;
    }
    let mut left = 0u64;
    for t in tables.iter().filter(|t| matches!(t.state, TableState::Pending | TableState::Copying)) {
        left += t.estimate?.saturating_sub(t.rows);
    }
    Some(left * 1000 / rate)
}

/// 查询结果的第一行第一列。
pub(crate) async fn scalar(
    conn: &mut Box<dyn Connection>,
    sql: &str,
    params: &[Value],
) -> Result<Option<Value>> {
    let mut stream = conn.execute(sql, params).await?;
    let mut out = None;
    while let Some(ev) = stream.next(10).await? {
        if let (ExecEvent::Rows(rows), None) = (ev, &out) {
            out = rows.into_iter().next().and_then(|r| r.into_iter().next());
        }
    }
    Ok(out)
}

pub(crate) fn as_u64(v: Option<Value>) -> u64 {
    match v {
        Some(Value::Int(n)) => n.max(0) as u64,
        Some(Value::UInt(n)) => n,
        Some(Value::Decimal(s) | Value::String(s)) => {
            s.trim().split('.').next().and_then(|x| x.parse().ok()).unwrap_or(0)
        }
        Some(Value::Float(f)) => f.max(0.0) as u64,
        _ => 0,
    }
}

/// 依次执行各步。已经做完的步骤跳过；出错（含取消）时记录已保存，可以继续。
pub(crate) async fn run(ctx: &Ctx) -> Result<()> {
    let phase = ctx.with(|r| r.phase)?;
    if phase <= MigrationPhase::Structure {
        statements(ctx, 1).await?;
        set_phase(ctx, MigrationPhase::Data)?;
    }
    if phase <= MigrationPhase::Data {
        data(ctx).await?;
        set_phase(ctx, MigrationPhase::Constraints)?;
    }
    if phase <= MigrationPhase::Constraints {
        statements(ctx, 2).await?;
        set_phase(ctx, MigrationPhase::Sequences)?;
    }
    if phase <= MigrationPhase::Sequences {
        adjust(ctx).await?;
        set_phase(ctx, MigrationPhase::Verify)?;
    }
    if phase <= MigrationPhase::Verify {
        verify(ctx).await?;
        set_phase(ctx, MigrationPhase::Done)?;
    }
    // 有搬运失败的表时没有完成，修改后可以继续
    ctx.with(|r| r.finished = !r.tables.values().any(|t| t.state == TableState::Failed))?;
    ctx.save()
}

fn set_phase(ctx: &Ctx, phase: MigrationPhase) -> Result<()> {
    ctx.with(|r| r.phase = phase)?;
    ctx.save()
}

/// 执行某一步的语句：已成功的跳过；建表失败的表，依赖它的语句跳过；失败的语句记下后继续。
async fn statements(ctx: &Ctx, phase: u8) -> Result<()> {
    let todo: Vec<usize> = ctx.with(|r| {
        r.statements
            .iter()
            .enumerate()
            .filter(|(i, s)| s.phase == phase && !r.done.contains(i))
            .map(|(i, _)| i)
            .collect()
    })?;
    if todo.is_empty() {
        return Ok(());
    }
    let mut conn = ctx.connect_target().await?;
    ctx.task.set_cancel(Some(conn.cancel_handle()))?;
    let run = ctx.run();
    let result = async {
        for i in todo {
            if ctx.task.cancelled() {
                return Err(Error::Cancelled);
            }
            let (s, blocked) = ctx.with(|r| {
                let s = r.statements[i].clone();
                let blocked = s.requires.iter().any(|t| r.failed_tables.contains(t));
                (s, blocked)
            })?;
            if blocked {
                ctx.task.update(|st| st.progress.statements_done += 1);
                continue;
            }
            match run.sql(&mut conn, &s.sql).await {
                Ok(_) => {
                    ctx.with(|r| {
                        r.done.insert(i);
                        r.statement_errors.remove(&i);
                    })?;
                    ctx.task.update(|st| st.progress.statements_done += 1);
                }
                Err(e) => {
                    if ctx.task.cancelled() {
                        return Err(Error::Cancelled);
                    }
                    ctx.with(|r| {
                        if matches!(s.kind, StatementKind::CreateTable | StatementKind::DropTable) {
                            r.failed_tables.insert(s.object.clone());
                            if let Some(t) = r.tables.get_mut(&s.object) {
                                t.state = TableState::Skipped;
                                t.error = Some(e.to_string());
                            }
                        }
                        r.statement_errors.insert(i, e.to_string());
                    })?;
                    let failure =
                        TaskFailure { index: i as u64, line: i as u64 + 1, error: e, text: s.sql.clone() };
                    ctx.task.fail(failure, s.sql.clone());
                    ctx.task.update(|st| {
                        st.progress.statements_done += 1;
                        st.progress.statements_failed += 1;
                    });
                }
            }
            ctx.save()?;
        }
        Ok(())
    }
    .await;
    let _ = ctx.task.set_cancel(None);
    let _ = conn.close().await;
    result
}

/// 迁数据：没有完成的表按并行数同时搬运。某张表失败只标记这张表；取消时等正在搬运的表停下后返回。
/// 目标表已有外键时（清空后导入、追加）：先按引用方在前的顺序清空，再按 [`waves`] 一批批写入，被引用的表先写。
async fn data(ctx: &Ctx) -> Result<()> {
    let (copies, has_last, parallel) = ctx.with(|r| {
        let mut copies = Vec::new();
        let mut has_last = Vec::new();
        for c in &r.copies {
            let Some(t) = r.tables.get(&c.source) else { continue };
            if matches!(t.state, TableState::Pending | TableState::Copying | TableState::Failed) {
                copies.push(c.clone());
                has_last.push((t.state, t.last_key.is_some()));
            }
        }
        (copies, has_last, r.plan.data.parallel.clamp(1, 4))
    })?;
    let waves = waves(&copies);
    let ordered = waves.len() > 1;
    let mut skip = vec![false; copies.len()];
    if ordered {
        let order: Vec<usize> = waves.iter().rev().flat_map(|w| w.iter().rev().copied()).collect();
        let to_clear: Vec<usize> =
            order.into_iter().filter(|&i| clears(&copies[i], has_last[i].0, has_last[i].1)).collect();
        if !to_clear.is_empty() {
            let (td, ts) = (ctx.target_dialect, ctx.target_schema()?);
            let mut tgt = ctx.connect_target().await?;
            for i in to_clear {
                if ctx.task.cancelled() {
                    break;
                }
                let c = &copies[i];
                let sql = format!("DELETE FROM {}", td.qualified(Some(&ts), &c.target));
                let result = exec(&mut tgt, &sql, &[]).await;
                ctx.report(&sql, &result).await;
                if let Err(e) = result {
                    skip[i] = true;
                    let _ = ctx.with(|r| {
                        if let Some(t) = r.tables.get_mut(&c.source) {
                            t.state = TableState::Failed;
                            t.error = Some(e.to_string());
                        }
                    });
                }
            }
            let _ = tgt.close().await;
            ctx.save()?;
        }
    }
    let sem = Arc::new(Semaphore::new(parallel));
    let mut cancelled = ctx.task.cancelled();
    for wave in waves {
        if cancelled {
            break;
        }
        let mut set = JoinSet::new();
        for i in wave {
            if skip[i] {
                continue;
            }
            let permit = sem.clone().acquire_owned().await.map_err(|_| lock_error())?;
            if ctx.task.cancelled() {
                break;
            }
            let (ctx, c) = (ctx.clone(), copies[i].clone());
            set.spawn(async move {
                let _permit = permit;
                let started = Instant::now();
                let _ = ctx.with(|r| {
                    if let Some(t) = r.tables.get_mut(&c.source) {
                        t.run_started = Some((started, t.rows));
                    }
                });
                let result = copy_table(&ctx, &c, ordered).await;
                let rows = ctx.with(|r| r.tables.get(&c.source).map_or(0, |t| t.rows)).unwrap_or(0);
                let summary = format!("-- copy {} -> {}", c.source, c.target);
                ctx.report(&summary, &result.as_ref().map(|_| rows).map_err(Clone::clone)).await;
                let _ = ctx.with(|r| {
                    if let Some(t) = r.tables.get_mut(&c.source) {
                        t.elapsed_ms += started.elapsed().as_millis() as u64;
                        t.run_started = None;
                        match &result {
                            Ok(()) => {
                                t.state = TableState::Done;
                                t.error = None;
                            }
                            // 取消时保持"迁移中"，继续时从断点接着做
                            Err(Error::Cancelled) => {}
                            Err(e) => {
                                t.state = TableState::Failed;
                                t.error = Some(e.to_string());
                            }
                        }
                    }
                });
                let _ = ctx.save();
                result
            });
        }
        cancelled |= ctx.task.cancelled();
        while let Some(r) = set.join_next().await {
            if matches!(r, Ok(Err(Error::Cancelled))) {
                cancelled = true;
            }
        }
    }
    if cancelled { Err(Error::Cancelled) } else { Ok(()) }
}

/// 按外键把要搬运的表分批（下标）：每批只引用前面批次中的表，同一批内可以并行。
/// 引用不在这次搬运中的表的不算；互相引用（环）的表放在最后一批。没有外键时只有一批。
fn waves(copies: &[TableCopy]) -> Vec<Vec<usize>> {
    let index: std::collections::HashMap<&str, usize> =
        copies.iter().enumerate().map(|(i, c)| (c.source.as_str(), i)).collect();
    let deps: Vec<Vec<usize>> = copies
        .iter()
        .enumerate()
        .map(|(i, c)| {
            c.parents.iter().filter_map(|p| index.get(p.as_str()).copied()).filter(|&j| j != i).collect()
        })
        .collect();
    let mut placed = vec![false; copies.len()];
    let mut waves = Vec::new();
    loop {
        let wave: Vec<usize> =
            (0..copies.len()).filter(|&i| !placed[i] && deps[i].iter().all(|&j| placed[j])).collect();
        if wave.is_empty() {
            break;
        }
        for &i in &wave {
            placed[i] = true;
        }
        waves.push(wave);
    }
    let rest: Vec<usize> = (0..copies.len()).filter(|&i| !placed[i]).collect();
    if !rest.is_empty() {
        waves.push(rest);
    }
    waves
}

/// 调整自增列和序列：自增推到当前最大值之后，序列推到源序列的位置。出错只记下。
async fn adjust(ctx: &Ctx) -> Result<()> {
    let (copies, sequences, source_schema, target_schema) = ctx.with(|r| {
        let copies: Vec<TableCopy> = r
            .copies
            .iter()
            .filter(|c| {
                c.identity.is_some() && r.tables.get(&c.source).is_some_and(|t| t.state == TableState::Done)
            })
            .cloned()
            .collect();
        (copies, r.sequences.clone(), r.plan.source.schema.clone(), r.plan.target.schema.clone())
    })?;
    if copies.is_empty() && sequences.is_empty() {
        return Ok(());
    }
    let (sd, td) = (ctx.source_dialect, ctx.target_dialect);
    let mut tgt = ctx.connect_target().await?;
    let mut src = if sequences.is_empty() { None } else { Some(ctx.connect_source().await?) };
    let mut out = Vec::new();
    for c in &copies {
        let column = c.identity.as_deref().unwrap_or_default();
        if let Some(sql) = identity_reset_sql(&td, &target_schema, &c.target, column)? {
            let result = exec(&mut tgt, &sql, &[]).await;
            ctx.report(&sql, &result).await;
            let error = result.err().map(|e| e.to_string());
            out.push(Adjustment { object: format!("{}.{column}", c.target), sql, error });
        }
    }
    for (name, seq) in &sequences {
        let (Some(conn), Some(q)) = (src.as_mut(), sequence_next_sql(&sd, &source_schema, name)?) else {
            continue;
        };
        let next = match scalar(conn, &q, &[]).await {
            Ok(v) => as_u64(v),
            Err(e) => {
                out.push(Adjustment { object: seq.name.clone(), sql: q, error: Some(e.to_string()) });
                continue;
            }
        };
        for sql in sequence_restart_sql(&td, &target_schema, seq, &next.max(1).to_string())? {
            let result = exec(&mut tgt, &sql, &[]).await;
            ctx.report(&sql, &result).await;
            let error = result.err().map(|e| e.to_string());
            let failed = error.is_some();
            out.push(Adjustment { object: seq.name.clone(), sql, error });
            if failed {
                break;
            }
        }
    }
    let _ = tgt.close().await;
    if let Some(c) = src {
        let _ = c.close().await;
    }
    ctx.with(|r| r.adjustments = out)?;
    ctx.save()
}

/// 校验：每张迁完的表比对行数；设了抽样时按主键取最前和最后各一半逐值比对。
async fn verify(ctx: &Ctx) -> Result<()> {
    let (copies, sample) = ctx.with(|r| {
        let copies: Vec<TableCopy> = r
            .copies
            .iter()
            .filter(|c| r.tables.get(&c.source).is_some_and(|t| t.state == TableState::Done))
            .cloned()
            .collect();
        (copies, r.plan.data.sample)
    })?;
    if copies.is_empty() {
        return Ok(());
    }
    let mut src = ctx.connect_source().await?;
    let mut tgt = ctx.connect_target().await?;
    let result = async {
        for c in &copies {
            if ctx.task.cancelled() {
                return Err(Error::Cancelled);
            }
            let v = verify_table(ctx, c, &mut src, &mut tgt, sample).await?;
            ctx.with(|r| {
                if let Some(t) = r.tables.get_mut(&c.source) {
                    t.verify = Some(v);
                }
            })?;
            ctx.save()?;
        }
        Ok(())
    }
    .await;
    let _ = src.close().await;
    let _ = tgt.close().await;
    result
}

/// 抽样比对中不一致的处至多记这么多。
const MAX_MISMATCHES: usize = 20;

async fn verify_table(
    ctx: &Ctx,
    c: &TableCopy,
    src: &mut Box<dyn Connection>,
    tgt: &mut Box<dyn Connection>,
    sample: u64,
) -> Result<Verify> {
    let (sd, td) = (ctx.source_dialect, ctx.target_dialect);
    let (ss, ts) = (ctx.source_schema()?, ctx.target_schema()?);
    let key_names: Vec<String> = c.key.iter().map(|&i| c.source_columns[i].clone()).collect();
    let target_names: Vec<String> = c.target_columns.iter().map(|x| x.name.clone()).collect();
    let target_key: Vec<String> = c.key.iter().map(|&i| target_names[i].clone()).collect();
    let read = TableRead {
        schema: &ss,
        table: &c.source,
        columns: &c.source_columns,
        key: &key_names,
        filter: c.filter.as_deref(),
    };
    let target_read =
        TableRead { schema: &ts, table: &c.target, columns: &target_names, key: &target_key, filter: None };
    let source_rows = as_u64(scalar(src, &read.count(&sd), &[]).await?);
    let target_rows = as_u64(scalar(tgt, &target_read.count(&td), &[]).await?);
    let (base, skipped) = ctx
        .with(|r| r.tables.get(&c.source).map(|t| (t.base_rows.unwrap_or(0), t.skipped)).unwrap_or((0, 0)))?;
    let mut v = Verify {
        source_rows,
        target_rows,
        expected_rows: (base + source_rows).saturating_sub(skipped),
        sampled: 0,
        mismatches: vec![],
    };
    if sample == 0 || c.key.is_empty() {
        return Ok(v);
    }
    let mut rows = Vec::new();
    for (desc, n) in [(false, sample / 2), (true, sample - sample / 2)] {
        let sql = read.sample(&sd, desc, n);
        let mut stream = src.execute(&sql, &[]).await?;
        while let Some(ev) = stream.next(1000).await? {
            if let ExecEvent::Rows(r) = ev {
                rows.extend(r);
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    for row in rows {
        let key: Vec<Value> = c.key.iter().map(|&i| row[i].clone()).collect();
        if !seen.insert(key_text(&key)) {
            continue;
        }
        v.sampled += 1;
        let params: Vec<Value> = c
            .key
            .iter()
            .map(|&i| to_target(&row[i], &c.target_columns[i]))
            .collect::<Result<_>>()
            .unwrap_or_else(|_| key.clone());
        let sql = target_read.row(&td, &params);
        let mut stream = tgt.execute(&sql, &params).await?;
        let mut found = None;
        while let Some(ev) = stream.next(10).await? {
            if let (ExecEvent::Rows(r), None) = (ev, &found) {
                found = r.into_iter().next();
            }
        }
        drop(stream);
        let Some(target_row) = found else {
            if v.mismatches.len() < MAX_MISMATCHES {
                v.mismatches.push(Mismatch {
                    key: key_text(&key),
                    column: String::new(),
                    source: String::new(),
                    target: String::new(),
                });
            }
            continue;
        };
        let empty_is_null = td.family() == Family::Oracle || td.compat() == Compat::Oracle;
        for (i, col) in c.target_columns.iter().enumerate() {
            let (a, b) =
                (normalize(&row[i], col, empty_is_null), normalize(&target_row[i], col, empty_is_null));
            if a != b && v.mismatches.len() < MAX_MISMATCHES {
                v.mismatches.push(Mismatch {
                    key: key_text(&key),
                    column: col.name.clone(),
                    source: a,
                    target: b,
                });
            }
        }
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use datluma_dialect::Variant;
    use datluma_dialect::migrate::MigrationStatement;

    use super::*;
    use crate::compare::tests::service;
    use crate::migrate::record::tests::record;
    use crate::task::{TaskKind, TaskState};

    fn view(state: TableState, rows: u64, estimate: Option<u64>, rate: Option<u64>) -> TableView {
        TableView {
            source: String::new(),
            target: String::new(),
            state,
            rows,
            skipped: 0,
            estimate,
            elapsed_ms: 0,
            rate,
            remaining_ms: None,
            error: None,
            verify: None,
        }
    }

    #[test]
    fn speed_and_remaining_time() {
        // 续传：这一轮从 40 万行开始，4 秒写了 20 万行 → 5 万行/秒，还剩 40 万行 → 8 秒
        let s = speed(TableState::Copying, 600_000, Some(1_000_000), 0, Some((4_000, 400_000)));
        assert_eq!(s, (Some(50_000), Some(8_000)));
        // 不足 1 秒、还没写入时不估计
        assert_eq!(speed(TableState::Copying, 10, Some(100), 0, Some((500, 0))), (None, None));
        assert_eq!(speed(TableState::Copying, 0, Some(100), 0, Some((5_000, 0))), (None, None));
        // 没有行数估计：只有速度
        assert_eq!(speed(TableState::Copying, 3_000, None, 0, Some((3_000, 0))), (Some(1_000), None));
        // 实际行数超过估计：剩余 0
        assert_eq!(speed(TableState::Copying, 200, Some(100), 0, Some((2_000, 0))).1, Some(0));
        // 完成后按总用时
        assert_eq!(speed(TableState::Done, 90_000, Some(90_000), 3_000, None), (Some(30_000), None));
        assert_eq!(speed(TableState::Pending, 0, Some(10), 0, None), (None, None));

        // 整体：两张表并行（各 1 万行/秒），剩余 3 万 + 1 万 + 等待中的 6 万 = 10 万行 → 5 秒
        let tables = vec![
            view(TableState::Copying, 10_000, Some(40_000), Some(10_000)),
            view(TableState::Copying, 20_000, Some(30_000), Some(10_000)),
            view(TableState::Pending, 0, Some(60_000), None),
            view(TableState::Done, 5_000, Some(5_000), Some(9_000)),
        ];
        assert_eq!(overall_remaining(&tables), Some(5_000));
        // 还没有速度，或有表没有行数估计：不估计
        assert_eq!(overall_remaining(&tables[2..]), None);
        let mut unknown = tables.clone();
        unknown[2].estimate = None;
        assert_eq!(overall_remaining(&unknown), None);
    }

    #[tokio::test]
    async fn statements_skip_dependents_and_resume_retries_failures() {
        let (s, profile, log, dir) = service();
        s.migrations.set_dir(dir.path().join("migrations"));
        let profile = s.profile(&profile).unwrap();
        let st = |phase, kind, object: &str, requires: &[&str], sql: &str| MigrationStatement {
            phase,
            kind,
            object: object.into(),
            requires: requires.iter().map(|r| r.to_string()).collect(),
            sql: sql.into(),
        };
        let mut r = record("c3");
        r.phase = MigrationPhase::Structure;
        r.tables = BTreeMap::new();
        r.statements = vec![
            st(1, StatementKind::CreateTable, "a", &[], "FAIL"),
            st(1, StatementKind::CreateTable, "b", &[], "CREATE TABLE b"),
            st(1, StatementKind::Comment, "a", &["a"], "COMMENT ON a"),
            st(2, StatementKind::Index, "b", &["b"], "FAIL"),
            st(2, StatementKind::ForeignKey, "b", &["b", "a"], "ALTER TABLE b ADD FK"),
            st(2, StatementKind::Unique, "b", &["b"], "ALTER TABLE b ADD UNIQUE"),
        ];
        let task = s.tasks.create(TaskKind::Migrate).unwrap();
        let dialect = Dialect::new(Variant::Postgres);
        let exec = ExecContext::new(&profile, dialect, crate::policy::Operation::Migrate);
        let ctx = Ctx {
            service: s.clone(),
            task: task.clone(),
            record: Arc::new(Mutex::new(r)),
            source: profile.clone(),
            target: profile,
            source_dialect: Dialect::new(Variant::Postgres),
            target_dialect: Dialect::new(Variant::Postgres),
            source_password: String::new(),
            target_password: String::new(),
            exec,
        };
        run(&ctx).await.unwrap();
        task.finish(Ok(()));
        let r = ctx.snapshot().unwrap();
        assert_eq!(r.phase, MigrationPhase::Done);
        assert!(r.finished);
        assert_eq!(r.done, [1, 5].into_iter().collect());
        assert_eq!(r.failed_tables, ["a".to_string()].into_iter().collect());
        assert_eq!(r.statement_errors.keys().copied().collect::<Vec<_>>(), [0, 3]);
        // 记录已保存
        assert_eq!(s.migrations.load("c3").unwrap().done, r.done);
        let st = s.tasks.status(&task_id(&ctx)).unwrap();
        assert_eq!(st.state, TaskState::Done);
        assert_eq!(st.migration.as_ref().map(|m| m.phase), Some(MigrationPhase::Done));
        let log = log.lock().unwrap().clone();
        assert!(
            log.iter().any(|l| l.contains("ADD UNIQUE")) && !log.iter().any(|l| l.contains("COMMENT ON a"))
        );
    }

    #[test]
    fn waves_put_parents_first() {
        let copy = |name: &str, parents: &[&str]| TableCopy {
            source: name.into(),
            target: name.into(),
            source_columns: vec!["id".into()],
            target_columns: vec![],
            key: vec![0],
            filter: None,
            identity: None,
            replace: true,
            append: false,
            parents: parents.iter().map(|p| p.to_string()).collect(),
        };
        // g → c → p，q 独立；r 引用不在这次迁移中的表；x、y 互相引用（环）
        let copies = vec![
            copy("g", &["c"]),
            copy("c", &["p", "c"]),
            copy("p", &[]),
            copy("q", &[]),
            copy("r", &["gone"]),
            copy("x", &["y"]),
            copy("y", &["x"]),
        ];
        let names = |w: &Vec<Vec<usize>>| {
            w.iter()
                .map(|l| l.iter().map(|&i| copies[i].source.as_str()).collect::<Vec<_>>())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&waves(&copies)), [vec!["p", "q", "r"], vec!["c"], vec!["g"], vec!["x", "y"]]);
        // 没有外键时只有一批，并行不受影响
        assert_eq!(waves(&copies[2..5]).len(), 1);
    }

    #[tokio::test]
    async fn replace_clears_children_first_and_copies_parents_first() {
        let (s, profile, log, dir) = service();
        s.migrations.set_dir(dir.path().join("migrations"));
        let profile = s.profile(&profile).unwrap();
        let copy = |name: &str, parents: &[&str]| TableCopy {
            source: name.into(),
            target: name.into(),
            source_columns: vec!["id".into()],
            target_columns: vec![],
            key: vec![0],
            filter: None,
            identity: None,
            replace: true,
            append: false,
            parents: parents.iter().map(|p| p.to_string()).collect(),
        };
        let mut r = record("f0");
        r.plan.data.parallel = 4;
        r.copies = vec![copy("kid", &["mid"]), copy("mid", &["top"]), copy("top", &[])];
        r.tables = r
            .copies
            .iter()
            .map(|c| {
                (c.source.clone(), crate::migrate::record::TableProgress::new(TableState::Pending, None))
            })
            .collect();
        let task = s.tasks.create(TaskKind::Migrate).unwrap();
        let dialect = Dialect::new(Variant::Postgres);
        let exec = ExecContext::new(&profile, dialect, crate::policy::Operation::Migrate);
        let ctx = Ctx {
            service: s.clone(),
            task: task.clone(),
            record: Arc::new(Mutex::new(r)),
            source: profile.clone(),
            target: profile,
            source_dialect: dialect,
            target_dialect: dialect,
            source_password: String::new(),
            target_password: String::new(),
            exec,
        };
        data(&ctx).await.unwrap();
        let log = log.lock().unwrap().clone();
        let at = |verb: &str, t: &str| {
            log.iter()
                .position(|l| {
                    l.starts_with(&format!("execute {verb}"))
                        && (l.contains(&format!(".{t} "))
                            || l.ends_with(&format!(".{t}"))
                            || l.contains(&format!(".\"{t}\"")))
                })
                .unwrap_or_else(|| panic!("没有 {verb} {t}：{log:#?}"))
        };
        assert!(at("DELETE", "kid") < at("DELETE", "mid") && at("DELETE", "mid") < at("DELETE", "top"));
        assert!(at("DELETE", "top") < at("SELECT", "top"));
        assert!(at("SELECT", "top") < at("SELECT", "mid") && at("SELECT", "mid") < at("SELECT", "kid"));
        assert_eq!(log.iter().filter(|l| l.starts_with("execute DELETE")).count(), 3);
        let r = ctx.snapshot().unwrap();
        assert!(r.tables.values().all(|t| t.state == TableState::Done), "{:?}", r.tables);
    }

    fn task_id(ctx: &Ctx) -> String {
        let mut id = String::new();
        ctx.task.update(|s| id = s.id.clone());
        id
    }
}
