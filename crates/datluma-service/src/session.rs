//! 会话（设计文档 5.3 节）：每个 SQL 编辑器标签页独占一个连接，由一个后台任务（actor）持有。
//! 执行是拉取式的：调用方每调用一次 `next` 取一个事件，结果集按批读取，读多少取多少。
//! 每条语句执行前都经过 `Policy`；需要确认时脚本停下，调用方确认后用 `confirmed = true` 重新提交。
//! 一次请求（`ExecRequest`）可以只执行光标所在的语句、失败后继续，或只生成执行计划。
//! 每条语句执行完（成功、失败、被拒绝或被取消）记一条历史；执行计划和等待确认而没有执行的语句不记。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use datluma_core::{Error, Msg, Result, Row, Value, msg};
use datluma_dialect::{ChangeStatement, Compat, Dialect, Family, SqlStatement, Variant, may_change_schema};
use datluma_driver::{CancelHandle, ColumnMeta, Connection, ExecEvent};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

use crate::history::{HistoryLog, NewHistory};
use crate::mask::{MaskedColumn, Masker};
use crate::metadata::MetadataCache;
use crate::operator::Operator;
use crate::policy::{Decision, ExecContext, Operation, Outcome, Policy, StatementInfo, StatementKind, ask};
use crate::profile::{Profile, driver_name, variant_code};

pub type SessionId = u64;

/// 执行过程中依次产生的事件，由 `SessionManager::next` 逐个取出。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionEvent {
    /// 开始执行第 `index` 条语句（从 0 开始），这次提交共 `total` 条；`start`/`end` 是它在提交的 SQL 中的字节偏移。
    /// 调用方据此区分最后一条：前面语句的结果要取完，后面的语句才能执行。
    StatementStart {
        index: usize,
        total: usize,
        start: usize,
        end: usize,
        info: StatementInfo,
    },
    ResultStart {
        columns: Vec<ColumnMeta>,
    },
    Rows {
        rows: Vec<Row>,
    },
    ResultEnd,
    Affected {
        count: u64,
    },
    Message {
        text: String,
    },
    StatementEnd {
        index: usize,
        elapsed_ms: u64,
    },
    /// 这条语句需要确认；脚本停在这里，后面的语句都没有执行。`start`/`end` 是它的字节范围。
    ConfirmRequired {
        index: usize,
        start: usize,
        end: usize,
        reason: Msg,
    },
    /// 这条语句失败（或被拒绝、被取消）。除非请求了 `continue_on_error`，脚本停在这里。
    /// `offset` 是数据库报告的出错位置换算成的、在提交的 SQL 中的字节偏移；没有位置时省略。
    Failed {
        index: usize,
        error: Error,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        offset: Option<usize>,
    },
    /// 整个脚本结束。之后 `next` 返回 None。
    Done,
}

/// 会话的当前状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub profile_id: String,
    pub variant: Variant,
    /// 兼容模式（人大金仓、openGauss 可能是 Oracle 模式），编辑器据此选语法和拆分规则。
    pub compat: Compat,
    pub autocommit: bool,
    /// 手动提交模式下，是否有尚未提交的修改。
    pub in_transaction: bool,
    /// 是否正在执行脚本。
    pub busy: bool,
    /// 连接已断开；要先 `reconnect` 才能继续执行。
    pub broken: bool,
    /// 当前 schema（MySQL 系为当前库）；读不到时为 None。
    pub schema: Option<String>,
}

/// 一次执行请求。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecRequest {
    pub sql: String,
    /// 已确认第一条语句：它需要确认时直接执行。后面需要确认的语句仍会停下，每条都要单独确认。
    pub confirmed: bool,
    /// 某条语句失败或被策略拒绝后，继续执行后面的语句。需要确认、被取消、连接断开时仍然停下。
    pub continue_on_error: bool,
    /// 只执行这个字节偏移所在的那条语句：落在两条语句之间时取前一条，在第一条之前时取第一条。
    pub cursor: Option<usize>,
    /// 只生成执行计划，不执行语句。要执行的语句只能有一条（可以用 `cursor` 选出）。
    pub explain: bool,
}

impl ExecRequest {
    pub fn new(sql: impl Into<String>) -> Self {
        Self { sql: sql.into(), ..Self::default() }
    }
}

/// 光标所在的语句（规则见 `ExecRequest::cursor`）。没有语句时返回 None。
pub fn statement_at(statements: Vec<SqlStatement>, cursor: usize) -> Option<SqlStatement> {
    let first = statements.first().cloned();
    statements.into_iter().rev().find(|s| s.start <= cursor).or(first)
}

/// 一条要执行的语句。生成执行计划时 `texts` 是方言生成的几条语句，事件都归在这一条下面。
struct Step {
    index: usize,
    start: usize,
    end: usize,
    texts: Vec<String>,
}

/// 按请求选出要执行的语句。
fn plan(dialect: &Dialect, req: &ExecRequest) -> Result<Vec<Step>> {
    let mut statements = dialect.split(&req.sql);
    if let Some(cursor) = req.cursor {
        statements = statement_at(statements, cursor).into_iter().collect();
    }
    if req.explain {
        let [st] = statements.as_slice() else {
            return Err(Error::invalid(msg!("session.explain_single")));
        };
        let texts = dialect.explain(&st.text);
        if texts.is_empty() {
            return Err(Error::invalid(msg!("session.explain_unsupported")));
        }
        return Ok(vec![Step { index: 0, start: st.start, end: st.end, texts }]);
    }
    Ok(statements
        .into_iter()
        .enumerate()
        .map(|(index, st)| Step { index, start: st.start, end: st.end, texts: vec![st.text] })
        .collect())
}

/// 数据库报告的出错位置（语句内从 1 开始的字符偏移；openGauss 5.0 及以前是字节偏移）换算成提交的 SQL 中的
/// 字节偏移。执行计划的语句是生成的，位置对不上编辑器，不换算。
fn error_offset(error: &Error, step: &Step, in_bytes: bool) -> Option<usize> {
    let Error::Sql { position: Some(p), .. } = error else { return None };
    let [text] = step.texts.as_slice() else { return None };
    let n = (*p as usize).checked_sub(1)?;
    let byte = if in_bytes {
        (0..=n.min(text.len())).rev().find(|&b| text.is_char_boundary(b)).unwrap_or(0)
    } else {
        text.char_indices().nth(n).map_or(text.len(), |(b, _)| b)
    };
    Some(step.start + byte)
}

/// 读取当前 schema：取结果第一行第一列。
/// GoldenDB 回收站带来的两种情况，在消息里说明（见 `recycle.rs`）：删表、清空表报 3822（回收站里的旧副本有同名检查约束），
/// 清空表成功（旧表连同原约束名进了回收站，留下的表上检查约束被改成系统名）。
fn recyclebin_hint(dialect: &Dialect, keyword: &str, error: Option<&Error>) -> Option<String> {
    if !dialect.recyclebin_collides() {
        return None;
    }
    match (keyword, error) {
        ("DROP" | "TRUNCATE", Some(Error::Sql { code, .. })) if code == "3822" => {
            Some(msg!("session.recyclebin_conflict").current())
        }
        ("TRUNCATE", None) => Some(msg!("session.truncate_renames_checks").current()),
        _ => None,
    }
}

/// Db2 的执行计划表默认没有建（SQL0219N：要求的解释表不存在）。建表要用户自己决定，这里只说明怎么建。
fn missing_db2_explain_tables(dialect: &Dialect, error: &Error) -> bool {
    dialect.family() == Family::Db2 && matches!(error, Error::Sql { code, .. } if code == "-219")
}

/// Db2 删列、改类型后表待重组（SQL0668N 原因码 7）：能读不能写，说明怎么重组。
fn db2_reorg_pending(dialect: &Dialect, error: &Error) -> bool {
    dialect.family() == Family::Db2
        && matches!(error, Error::Sql { code, message, .. } if code == "-668" && message.contains("\"7\""))
}

async fn query_schema(conn: &mut Box<dyn Connection>, dialect: &Dialect) -> Result<Option<String>> {
    let mut stream = conn.execute(dialect.current_schema_sql(), &[]).await?;
    let mut out = None;
    while let Some(ev) = stream.next(10).await? {
        if let ExecEvent::Rows(rows) = ev
            && out.is_none()
        {
            out = rows.into_iter().next().and_then(|r| r.into_iter().next()).and_then(|v| match v {
                Value::String(s) => Some(s),
                _ => None,
            });
        }
    }
    Ok(out)
}

/// 执行一条不关心结果的语句，取完全部事件。
async fn run_quiet(conn: &mut Box<dyn Connection>, sql: &str) -> Result<()> {
    let mut stream = conn.execute(sql, &[]).await?;
    while stream.next(100).await?.is_some() {}
    Ok(())
}

/// 改动集执行失败的那一条（M2a）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApplyFailure {
    /// 在改动集中的序号。
    pub index: usize,
    pub error: Error,
}

/// 改动集的执行结果：全部成功时 `failed` 为 None，`applied` 是执行的语句数；失败时已整体回滚。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApplyOutcome {
    pub applied: usize,
    pub failed: Option<ApplyFailure>,
}

enum Command {
    Execute {
        req: ExecRequest,
        reply: oneshot::Sender<Result<()>>,
    },
    /// 在一个事务里执行表数据编辑生成的语句（M2a）。
    Apply {
        statements: Vec<ChangeStatement>,
        reply: oneshot::Sender<Result<ApplyOutcome>>,
    },
    /// 切换当前 schema；`None` 只重新读取。
    Schema {
        set: Option<String>,
        reply: oneshot::Sender<Result<()>>,
    },
    Next {
        max_rows: usize,
        reply: oneshot::Sender<Result<Option<SessionEvent>>>,
    },
    SetAutocommit {
        on: bool,
        reply: oneshot::Sender<Result<()>>,
    },
    Commit {
        reply: oneshot::Sender<Result<()>>,
    },
    Rollback {
        reply: oneshot::Sender<Result<()>>,
    },
    Replace {
        conn: Box<dyn Connection>,
        dialect: Dialect,
        reply: oneshot::Sender<Result<()>>,
    },
    Close {
        commit: bool,
        reply: oneshot::Sender<Result<()>>,
    },
}

struct Handle {
    tx: mpsc::Sender<Command>,
    cancel: Arc<Mutex<CancelHandle>>,
    stop: Arc<AtomicBool>,
    info: Arc<Mutex<SessionInfo>>,
    /// 打开会话的操作者：别人看不到，也用不了。
    owner: String,
}

/// 管理全部会话。会话之间互不影响，每个会话的命令按顺序处理。
pub struct SessionManager {
    policy: Arc<dyn Policy>,
    metadata: Arc<MetadataCache>,
    history: HistoryLog,
    next_id: AtomicU64,
    sessions: Mutex<HashMap<SessionId, Handle>>,
}

fn gone() -> Error {
    Error::internal(msg!("session.task_gone"))
}

impl SessionManager {
    pub fn new(policy: Arc<dyn Policy>, metadata: Arc<MetadataCache>, history: HistoryLog) -> Self {
        Self { policy, metadata, history, next_id: AtomicU64::new(1), sessions: Mutex::new(HashMap::new()) }
    }

    /// 执行策略（后台任务也要先问它）。
    pub(crate) fn policy(&self) -> Arc<dyn Policy> {
        self.policy.clone()
    }

    fn handle<T>(&self, id: SessionId, f: impl FnOnce(&Handle) -> T) -> Result<T> {
        let sessions = self
            .sessions
            .lock()
            .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "sessions")))?;
        let me = Operator::current().id;
        sessions
            .get(&id)
            .filter(|h| h.owner == me)
            .map(f)
            .ok_or_else(|| Error::not_found(msg!("noun.session", id = id)))
    }

    /// 用一个已建立的连接创建会话（连接由调用方通过 `DriverRegistry::connect` 建立）。
    pub fn open(&self, profile: &Profile, conn: Box<dyn Connection>, dialect: Dialect) -> Result<SessionId> {
        let profile_id = profile.id.as_str();
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let info = Arc::new(Mutex::new(SessionInfo {
            id,
            profile_id: profile_id.to_string(),
            variant: dialect.variant(),
            compat: dialect.compat(),
            autocommit: true,
            in_transaction: false,
            busy: false,
            broken: false,
            schema: None,
        }));
        let cancel = Arc::new(Mutex::new(conn.cancel_handle()));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel(16);
        let actor = Actor {
            conn: Some(conn),
            ctx: ExecContext::new(profile, dialect, Operation::Editor),
            owner: Owner {
                name: profile.input.name.clone(),
                driver: driver_name(profile.input.driver).to_string(),
            },
            policy: self.policy.clone(),
            metadata: self.metadata.clone(),
            history: self.history.clone(),
            info: info.clone(),
            cancel: cancel.clone(),
            stop: stop.clone(),
            rx,
        };
        tokio::spawn(actor.run());
        self.sessions
            .lock()
            .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "sessions")))?
            .insert(id, Handle { tx, cancel, stop, info, owner: Operator::current().id });
        Ok(id)
    }

    async fn call<T>(
        &self,
        id: SessionId,
        make: impl FnOnce(oneshot::Sender<Result<T>>) -> Command,
    ) -> Result<T> {
        let tx = self.handle(id, |h| h.tx.clone())?;
        let (reply, rx) = oneshot::channel();
        tx.send(make(reply)).await.map_err(|_| gone())?;
        rx.await.map_err(|_| gone())?
    }

    pub fn info(&self, id: SessionId) -> Result<SessionInfo> {
        self.handle(id, |h| {
            h.info
                .lock()
                .map(|i| i.clone())
                .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "session_info")))
        })?
    }

    pub fn list(&self) -> Result<Vec<SessionInfo>> {
        let sessions = self
            .sessions
            .lock()
            .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "sessions")))?;
        let me = Operator::current().id;
        let mut out: Vec<SessionInfo> = sessions
            .values()
            .filter(|h| h.owner == me)
            .filter_map(|h| h.info.lock().ok().map(|i| i.clone()))
            .collect();
        out.sort_by_key(|i| i.id);
        Ok(out)
    }

    /// 提交一段 SQL（可以有多条语句）。之后用 `next` 取事件，直到 `Done`。会话正忙时报 `Busy`。
    pub async fn execute(&self, id: SessionId, sql: &str, confirmed: bool) -> Result<()> {
        self.submit(id, ExecRequest { confirmed, ..ExecRequest::new(sql) }).await
    }

    /// 提交一次执行请求。请求不合法（如执行计划给了多条语句）时直接报错，不产生事件。
    pub async fn submit(&self, id: SessionId, req: ExecRequest) -> Result<()> {
        // 会话正忙时这次提交不生效，不能清掉那次执行的取消
        if !self.info(id)?.busy {
            self.handle(id, |h| h.stop.store(false, Ordering::SeqCst))?;
        }
        self.call(id, |reply| Command::Execute { req, reply }).await
    }

    /// 在一个事务里执行表数据编辑的语句（M2a 设计文档第 5 节）：每条必须恰好影响 1 行，否则整体回滚。
    /// 会话正在执行（如还有没读完的结果）时报 `Busy`；会话已经在手动事务中时报 `invalid`。
    pub async fn apply(&self, id: SessionId, statements: Vec<ChangeStatement>) -> Result<ApplyOutcome> {
        self.call(id, |reply| Command::Apply { statements, reply }).await
    }

    /// 切换当前 schema，成功后会话信息中的 `schema` 随之更新。
    pub async fn set_schema(&self, id: SessionId, schema: &str) -> Result<()> {
        let set = Some(schema.to_string());
        self.call(id, |reply| Command::Schema { set, reply }).await
    }

    /// 重新读取当前 schema。
    pub async fn refresh_schema(&self, id: SessionId) -> Result<()> {
        self.call(id, |reply| Command::Schema { set: None, reply }).await
    }

    /// 取下一个事件；`max_rows` 是一个 `Rows` 事件最多包含的行数。没有在执行的脚本时返回 None。
    pub async fn next(&self, id: SessionId, max_rows: usize) -> Result<Option<SessionEvent>> {
        self.call(id, |reply| Command::Next { max_rows: max_rows.max(1), reply }).await
    }

    /// 取消正在执行的语句，后面的语句不再执行。可以在会话忙碌时调用；没有在执行时什么也不做。
    pub async fn cancel(&self, id: SessionId) -> Result<()> {
        // 数据已被驱动读完时数据库层面的取消没有效果，语句会正常结束，要靠这个标记停下
        self.handle(id, |h| h.stop.store(true, Ordering::SeqCst))?;
        let cancel = self.handle(id, |h| h.cancel.clone())?;
        let handle = cancel
            .lock()
            .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "cancel_handle")))?
            .clone();
        handle.cancel().await
    }

    pub async fn set_autocommit(&self, id: SessionId, on: bool) -> Result<()> {
        self.call(id, |reply| Command::SetAutocommit { on, reply }).await
    }

    pub async fn commit(&self, id: SessionId) -> Result<()> {
        self.call(id, |reply| Command::Commit { reply }).await
    }

    pub async fn rollback(&self, id: SessionId) -> Result<()> {
        self.call(id, |reply| Command::Rollback { reply }).await
    }

    /// 换上一个新建立的连接（连接断开后由用户确认重连）。原连接上未提交的修改已经丢失。
    pub async fn replace_connection(
        &self,
        id: SessionId,
        conn: Box<dyn Connection>,
        dialect: Dialect,
    ) -> Result<()> {
        self.call(id, |reply| Command::Replace { conn, dialect, reply }).await
    }

    /// 关闭会话。有未提交的修改时按 `commit` 提交或回滚。
    pub async fn close(&self, id: SessionId, commit: bool) -> Result<()> {
        // 下面的移除不看所有者，先确认
        self.handle(id, |_| ())?;
        let result = self.call(id, |reply| Command::Close { commit, reply }).await;
        self.sessions
            .lock()
            .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "sessions")))?
            .remove(&id);
        result
    }

    /// 关闭某个操作者的全部会话（先取消正在执行的语句，未提交的修改回滚），返回关闭的个数。
    /// 审计版在账号被禁用、改密码或会话被吊销时调用，免得他的数据库连接一直占着。
    pub async fn close_owned_by(&self, owner: &str) -> usize {
        let ids: Vec<SessionId> = match self.sessions.lock() {
            Ok(s) => s.iter().filter(|(_, h)| h.owner == owner).map(|(id, _)| *id).collect(),
            Err(_) => return 0,
        };
        let op = Operator { id: owner.to_string(), name: owner.to_string(), ip: None };
        for &id in &ids {
            Operator::scope(op.clone(), async {
                let _ = self.cancel(id).await;
                let _ = self.close(id, false).await;
            })
            .await;
        }
        ids.len()
    }
}

struct Actor {
    /// 断开后仍保留（关闭时尝试回滚）；`Replace` 换成新连接。
    conn: Option<Box<dyn Connection>>,
    ctx: ExecContext,
    owner: Owner,
    policy: Arc<dyn Policy>,
    metadata: Arc<MetadataCache>,
    history: HistoryLog,
    info: Arc<Mutex<SessionInfo>>,
    cancel: Arc<Mutex<CancelHandle>>,
    /// 调用方要求取消：当前语句结束后不再执行后面的语句。
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<Command>,
}

/// 会话所属的连接配置，写历史用。
struct Owner {
    name: String,
    driver: String,
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn reply<T>(tx: oneshot::Sender<Result<T>>, value: Result<T>) {
    // 调用方已经不等结果（如请求被中断）时丢弃
    let _ = tx.send(value);
}

fn is_disconnect(e: &Error) -> bool {
    matches!(e, Error::Connect { .. })
}

impl Actor {
    fn update(&self, f: impl FnOnce(&mut SessionInfo)) {
        if let Ok(mut i) = self.info.lock() {
            f(&mut i);
        }
    }

    fn snapshot(&self) -> SessionInfo {
        self.info.lock().map(|i| i.clone()).unwrap_or_else(|p| p.into_inner().clone())
    }

    fn note_error<T>(&self, r: &Result<T>) {
        if let Err(e) = r
            && is_disconnect(e)
        {
            self.update(|i| i.broken = true);
        }
    }

    /// 空闲时的命令循环。
    async fn run(mut self) {
        while let Some(cmd) = self.rx.recv().await {
            match cmd {
                Command::Execute { req, reply: tx } => {
                    if self.snapshot().broken || self.conn.is_none() {
                        reply(tx, Err(Error::connect(msg!("session.broken_reconnect"))));
                        continue;
                    }
                    let steps = match plan(&self.ctx.dialect, &req) {
                        Ok(s) => s,
                        Err(e) => {
                            reply(tx, Err(e));
                            continue;
                        }
                    };
                    reply(tx, Ok(()));
                    self.update(|i| i.busy = true);
                    let closed = self.run_script(steps, &req).await;
                    self.update(|i| i.busy = false);
                    if let Some((commit, tx)) = closed {
                        reply(tx, self.close(commit).await);
                        return;
                    }
                }
                Command::Apply { statements, reply: tx } => {
                    self.update(|i| i.busy = true);
                    let r = self.apply(statements).await;
                    self.update(|i| i.busy = false);
                    self.note_error(&r);
                    reply(tx, r);
                }
                Command::Next { reply: tx, .. } => reply(tx, Ok(None)),
                Command::Schema { set, reply: tx } => {
                    let r = self.schema(set.as_deref()).await;
                    self.note_error(&r);
                    reply(tx, r);
                }
                Command::SetAutocommit { on, reply: tx } => {
                    let r = match self.conn.as_mut() {
                        // GBase 8a 接受 autocommit=0、BEGIN 和 ROLLBACK，但修改都已立即提交，回滚不生效
                        Some(_) if !on && self.ctx.dialect.variant() == Variant::Gbase8a => {
                            Err(Error::invalid(msg!("session.no_rollback", product = "GBase 8a")))
                        }
                        Some(c) => c.set_autocommit(on).await,
                        None => Err(Error::connect(msg!("session.disconnected"))),
                    };
                    if r.is_ok() {
                        // 切回自动提交时驱动会提交未提交的修改
                        self.update(|i| {
                            i.autocommit = on;
                            if on {
                                i.in_transaction = false;
                            }
                        });
                    }
                    self.note_error(&r);
                    reply(tx, r);
                }
                Command::Commit { reply: tx } => {
                    let r = match self.conn.as_mut() {
                        Some(c) => c.commit().await,
                        None => Err(Error::connect(msg!("session.disconnected"))),
                    };
                    if r.is_ok() {
                        self.update(|i| i.in_transaction = false);
                    }
                    self.note_error(&r);
                    reply(tx, r);
                }
                Command::Rollback { reply: tx } => {
                    let r = match self.conn.as_mut() {
                        Some(c) => c.rollback().await,
                        None => Err(Error::connect(msg!("session.disconnected"))),
                    };
                    if r.is_ok() {
                        self.update(|i| i.in_transaction = false);
                    }
                    self.note_error(&r);
                    reply(tx, r);
                }
                Command::Replace { conn, dialect, reply: tx } => {
                    if let Some(old) = self.conn.take() {
                        let _ = old.close().await;
                    }
                    if let Ok(mut c) = self.cancel.lock() {
                        *c = conn.cancel_handle();
                    }
                    self.conn = Some(conn);
                    self.ctx.dialect = dialect;
                    self.update(|i| {
                        i.broken = false;
                        i.autocommit = true;
                        i.in_transaction = false;
                        i.variant = dialect.variant();
                    });
                    // 新连接回到登录时的默认 schema
                    let _ = self.schema(None).await;
                    reply(tx, Ok(()));
                }
                Command::Close { commit, reply: tx } => {
                    reply(tx, self.close(commit).await);
                    return;
                }
            }
        }
        // 管理器被丢弃：尽量回滚并断开
        let _ = self.close(false).await;
    }

    /// 切换（`set` 为 Some 时）并重新读取当前 schema。
    async fn schema(&mut self, set: Option<&str>) -> Result<()> {
        let Some(conn) = self.conn.as_mut() else { return Err(Error::connect(msg!("session.disconnected"))) };
        if let Some(name) = set {
            run_quiet(conn, &self.ctx.dialect.set_schema_sql(name)).await?;
        }
        let schema = query_schema(conn, &self.ctx.dialect).await?;
        self.update(|i| i.schema = schema);
        Ok(())
    }

    /// 执行改动集：临时关闭自动提交，逐条执行（先经过执行策略，影响行数必须为 1），
    /// 全部成功才提交，否则回滚。预览就是用户的确认，策略要求确认的语句直接执行；策略拒绝的语句算失败。
    /// 每条执行过的语句都写一条历史（预览形式的 SQL）；回滚时它们都记为失败。
    async fn apply(&mut self, statements: Vec<ChangeStatement>) -> Result<ApplyOutcome> {
        let state = self.snapshot();
        if state.broken {
            return Err(Error::connect(msg!("session.broken_reconnect")));
        }
        if state.in_transaction || !state.autocommit {
            return Err(Error::invalid(msg!("changes.in_transaction")));
        }
        // GBase 8a 回滚不生效：不开事务，先逐条确认修改、删除只命中一行，都确认了才写
        let no_rollback = self.ctx.dialect.variant() == Variant::Gbase8a;
        let Actor { conn, ctx, owner, policy, history, info: shared, .. } = self;
        let Some(conn) = conn.as_mut() else { return Err(Error::connect(msg!("session.disconnected"))) };
        if no_rollback {
            for st in &statements {
                let Some((sql, params)) = &st.guard else { continue };
                let n = count_rows(conn, sql, params).await?;
                if n != 1 {
                    let error = if n == 0 {
                        Error::invalid(msg!("changes.conflict", n = st.index + 1))
                    } else {
                        Error::invalid(msg!("changes.not_unique", n = st.index + 1, count = n))
                    };
                    return Ok(ApplyOutcome {
                        applied: 0,
                        failed: Some(ApplyFailure { index: st.index, error }),
                    });
                }
            }
        } else {
            conn.set_autocommit(false).await?;
        }
        let schema = shared.lock().ok().and_then(|i| i.schema.clone());
        let ctx = &ExecContext { operation: Operation::DataEdit, schema, ..ctx.clone() };
        let mut done: Vec<NewHistory> = Vec::new();
        let mut failed: Option<ApplyFailure> = None;
        for st in &statements {
            let at = now_ms();
            let started = Instant::now();
            let (info, decision) = ask(policy, ctx, &st.sql).await;
            let result: Result<u64> = async {
                if let Some(e) = decision.into_error() {
                    return Err(e);
                }
                let mut stream = conn.execute(&st.sql, &st.params).await?;
                let mut affected = 0;
                while let Some(ev) = stream.next(100).await? {
                    if let ExecEvent::Affected(n) = ev {
                        affected += n;
                    }
                }
                match affected {
                    1 => Ok(1),
                    0 => Err(Error::invalid(msg!("changes.conflict", n = st.index + 1))),
                    n => Err(Error::invalid(msg!("changes.not_unique", n = st.index + 1, count = n))),
                }
            }
            .await;
            let outcome = match &result {
                Ok(_) => Outcome::Succeeded { affected: Some(1) },
                Err(Error::Cancelled) => Outcome::Cancelled,
                Err(e) => Outcome::Failed { message: e.to_string() },
            };
            policy
                .after_execute(ctx, &info, &st.sql, &outcome, Some(started.elapsed().as_millis() as u64))
                .await;
            done.push(NewHistory {
                source: None,
                at,
                profile_id: ctx.profile_id.clone(),
                profile_name: owner.name.clone(),
                driver: owner.driver.clone(),
                variant: Some(variant_code(ctx.dialect.variant())),
                schema: state.schema.clone(),
                sql: st.preview.clone(),
                elapsed_ms: Some(started.elapsed().as_millis() as u64),
                rows: result.as_ref().ok().copied(),
                error: result.as_ref().err().map(ToString::to_string),
            });
            if let Err(error) = result {
                failed = Some(ApplyFailure { index: st.index, error });
                break;
            }
        }
        if no_rollback {
            // 出错前的语句已经生效，历史照实记
            let applied = done.iter().filter(|h| h.error.is_none()).count();
            for h in done {
                history.record(h);
            }
            return Ok(ApplyOutcome { applied, failed });
        }
        let end = if failed.is_none() { conn.commit().await } else { conn.rollback().await };
        // 恢复自动提交；提交或回滚已经结束了事务
        let restore = conn.set_autocommit(true).await;
        if failed.is_some() {
            let rolled_back = msg!("changes.rolled_back").current();
            for h in done.iter_mut().filter(|h| h.error.is_none()) {
                h.error = Some(rolled_back.clone());
            }
        }
        for h in done {
            history.record(h);
        }
        end?;
        restore?;
        Ok(ApplyOutcome { applied: if failed.is_none() { statements.len() } else { 0 }, failed })
    }

    /// 关闭连接；有未提交的修改时按 `commit` 提交或回滚。
    async fn close(&mut self, commit: bool) -> Result<()> {
        let Some(mut conn) = self.conn.take() else { return Ok(()) };
        let state = self.snapshot();
        let mut result = Ok(());
        if state.in_transaction && !state.broken {
            result = if commit { conn.commit().await } else { conn.rollback().await };
        }
        let closed = conn.close().await;
        result.and(closed)
    }
}

/// 执行计数查询，取第一行第一列。
async fn count_rows(conn: &mut Box<dyn Connection>, sql: &str, params: &[Value]) -> Result<u64> {
    let mut stream = conn.execute(sql, params).await?;
    let mut n = None;
    while let Some(ev) = stream.next(10).await? {
        if let ExecEvent::Rows(rows) = ev
            && n.is_none()
        {
            n = rows.first().and_then(|r| r.first()).cloned();
        }
    }
    match n {
        Some(Value::Int(v)) => Ok(u64::try_from(v).unwrap_or(0)),
        Some(Value::Decimal(d)) | Some(Value::String(d)) => Ok(d.parse().unwrap_or(0)),
        _ => Err(Error::internal(msg!("driver.no_result", sql = sql))),
    }
}

/// 执行期间等来的请求。
enum Req {
    Next(usize, oneshot::Sender<Result<Option<SessionEvent>>>),
    Close(bool, oneshot::Sender<Result<()>>),
}

fn busy() -> Error {
    Error::Busy { message: msg!("session.busy") }
}

/// 执行期间处理命令：`Next` 时队列里有事件就直接交出，队列空了才把请求交给执行循环去取数据；
/// 其他命令一律报 `Busy`。管理器被丢弃时按回滚关闭。
async fn take_request(rx: &mut mpsc::Receiver<Command>, queue: &mut VecDeque<SessionEvent>) -> Req {
    loop {
        let Some(cmd) = rx.recv().await else {
            let (tx, _) = oneshot::channel();
            return Req::Close(false, tx);
        };
        match cmd {
            Command::Next { max_rows, reply: tx } => match queue.pop_front() {
                Some(ev) => reply(tx, Ok(Some(ev))),
                None => return Req::Next(max_rows, tx),
            },
            Command::Close { commit, reply: tx } => return Req::Close(commit, tx),
            Command::Execute { reply: tx, .. } => reply(tx, Err(busy())),
            Command::Apply { reply: tx, .. } => reply(tx, Err(busy())),
            Command::SetAutocommit { reply: tx, .. }
            | Command::Schema { reply: tx, .. }
            | Command::Commit { reply: tx }
            | Command::Rollback { reply: tx }
            | Command::Replace { reply: tx, .. } => reply(tx, Err(busy())),
        }
    }
}

/// 驱动事件转成会话事件，同时累计影响行数和取回的行数（写历史用）。
fn convert(ev: ExecEvent, affected: &mut Option<u64>, fetched: &mut Option<u64>) -> SessionEvent {
    match ev {
        ExecEvent::ResultStart { columns } => {
            fetched.get_or_insert(0);
            SessionEvent::ResultStart { columns }
        }
        ExecEvent::Rows(rows) => {
            *fetched = Some(fetched.unwrap_or(0) + rows.len() as u64);
            SessionEvent::Rows { rows }
        }
        ExecEvent::ResultEnd => SessionEvent::ResultEnd,
        ExecEvent::Affected(count) => {
            *affected = Some(affected.unwrap_or(0) + count);
            SessionEvent::Affected { count }
        }
        ExecEvent::Message(text) => SessionEvent::Message { text },
    }
}

impl Actor {
    /// 依次执行选出的语句，按 `Next` 请求逐个交出事件。执行中途会话被关闭时返回关闭请求。
    async fn run_script(
        &mut self,
        steps: Vec<Step>,
        req: &ExecRequest,
    ) -> Option<(bool, oneshot::Sender<Result<()>>)> {
        let Actor { conn, ctx, owner, policy, metadata, history, info, stop: cancelled, rx, .. } = self;
        let conn = conn.as_mut()?;
        let set = |f: &dyn Fn(&mut SessionInfo)| {
            if let Ok(mut i) = info.lock() {
                f(&mut i);
            }
        };
        // 记一条历史。当前 schema 取执行这条语句之前的（USE 等语句执行后才更新）
        let record =
            |step: &Step, at: i64, elapsed_ms: Option<u64>, rows: Option<u64>, error: Option<&Error>| {
                if req.explain {
                    return;
                }
                history.record(NewHistory {
                    source: None,
                    at,
                    profile_id: ctx.profile_id.clone(),
                    profile_name: owner.name.clone(),
                    driver: owner.driver.clone(),
                    variant: Some(variant_code(ctx.dialect.variant())),
                    schema: info.lock().ok().and_then(|i| i.schema.clone()),
                    sql: step.texts[0].clone(),
                    elapsed_ms,
                    rows,
                    error: error.map(|e| e.to_string()),
                });
            };
        let mut queue: VecDeque<SessionEvent> = VecDeque::new();
        // 一个等着数据的 Next 请求：队列空时由执行循环取数据后回复
        let mut pending: Option<(usize, oneshot::Sender<Result<Option<SessionEvent>>>)> = None;

        let total = steps.len();
        // 遮掩规则：第一次出结果集时取一次，整段脚本共用
        let mut rules: Option<Vec<MaskedColumn>> = None;
        'script: for step in steps {
            let index = step.index;
            // 执行计划按生成的语句（EXPLAIN …）分类：它不修改数据，不需要确认
            let schema = info.lock().ok().and_then(|i| i.schema.clone());
            let ctx = &ExecContext { schema, ..ctx.clone() };
            let (stmt, decision) = ask(policy, ctx, &step.texts[0]).await;
            let start = SessionEvent::StatementStart {
                index,
                total,
                start: step.start,
                end: step.end,
                info: stmt.clone(),
            };
            match decision {
                Decision::Allow => {}
                // 确认只对第一条（就是刚确认的那条）有效
                Decision::Confirm { .. } if req.confirmed && index == 0 => {}
                Decision::Confirm { reason } => {
                    queue.push_back(SessionEvent::ConfirmRequired {
                        index,
                        start: step.start,
                        end: step.end,
                        reason,
                    });
                    break 'script;
                }
                blocked @ (Decision::Deny { .. } | Decision::RequireTicket { .. }) => {
                    let error = blocked.into_error().expect("不能执行的判定");
                    record(&step, now_ms(), None, None, Some(&error));
                    // 先发开始事件，调用方才知道被拒绝的是哪一段
                    queue.push_back(start);
                    queue.push_back(SessionEvent::Failed { index, error, offset: None });
                    if req.continue_on_error {
                        continue 'script;
                    }
                    break 'script;
                }
            }
            queue.push_back(start);
            // 惰性执行：调用方取走前面的事件、再来要数据时才真正开始执行。这样 StatementStart 能先送到，
            // 调用方在语句执行期间随时可以取消
            loop {
                let (m, tx) = match pending.take() {
                    Some(p) => p,
                    None => match take_request(rx, &mut queue).await {
                        Req::Next(m, tx) => (m, tx),
                        Req::Close(commit, tx) => return Some((commit, tx)),
                    },
                };
                match queue.pop_front() {
                    Some(ev) => reply(tx, Ok(Some(ev))),
                    None => {
                        pending = Some((m, tx));
                        break;
                    }
                }
            }
            let started = Instant::now();
            let at = now_ms();
            let mut affected = None;
            let mut fetched = None;
            let mut result: Result<()> = Ok(());
            for text in &step.texts {
                let mut masker: Option<Masker> = None;
                result = match conn.execute(text, &[]).await {
                    Err(e) => Err(e),
                    Ok(mut stream) => loop {
                        let (max_rows, tx) = match pending.take() {
                            Some((m, tx)) => match queue.pop_front() {
                                Some(ev) => {
                                    reply(tx, Ok(Some(ev)));
                                    continue;
                                }
                                None => (m, tx),
                            },
                            None => match take_request(rx, &mut queue).await {
                                Req::Next(m, tx) => (m, tx),
                                Req::Close(commit, tx) => return Some((commit, tx)),
                            },
                        };
                        match stream.next(max_rows).await {
                            Ok(Some(mut ev)) => {
                                match &mut ev {
                                    ExecEvent::ResultStart { columns } => {
                                        if rules.is_none() {
                                            rules = Some(policy.masked_columns(ctx).await);
                                        }
                                        let r = rules.as_deref().unwrap_or_default();
                                        masker = Masker::plan(&ctx.dialect, text, columns, r);
                                    }
                                    ExecEvent::Rows(rows) => {
                                        if let Some(m) = &masker {
                                            m.apply(rows);
                                        }
                                    }
                                    _ => {}
                                }
                                reply(tx, Ok(Some(convert(ev, &mut affected, &mut fetched))))
                            }
                            Ok(None) => {
                                pending = Some((max_rows, tx));
                                break Ok(());
                            }
                            Err(e) => {
                                pending = Some((max_rows, tx));
                                break Err(e);
                            }
                        }
                    },
                };
                if result.is_err() {
                    break;
                }
            }
            // SQL Server 的执行计划打开了会话级开关，无论成败都要关掉，否则之后的语句都只返回计划
            if req.explain
                && let Some(cleanup) = ctx.dialect.explain_cleanup()
                && let Ok(mut stream) = conn.execute(cleanup, &[]).await
            {
                while let Ok(Some(_)) = stream.next(100).await {}
            }
            let outcome = match &result {
                Ok(()) => Outcome::Succeeded { affected },
                Err(Error::Cancelled) => Outcome::Cancelled,
                Err(e) => Outcome::Failed { message: e.to_string() },
            };
            let elapsed_ms = started.elapsed().as_millis() as u64;
            policy.after_execute(ctx, &stmt, &step.texts[0], &outcome, Some(elapsed_ms)).await;
            record(&step, at, Some(elapsed_ms), affected.or(fetched), result.as_ref().err());
            match result {
                Ok(()) => {
                    if let Some(hint) = recyclebin_hint(&ctx.dialect, &stmt.keyword, None) {
                        queue.push_back(SessionEvent::Message { text: hint });
                    }
                    queue.push_back(SessionEvent::StatementEnd { index, elapsed_ms });
                    if stmt.kind == StatementKind::Ddl {
                        metadata.invalidate_objects(&ctx.profile_id, &stmt.objects);
                    }
                    let autocommit = info.lock().map(|i| i.autocommit).unwrap_or(true);
                    match (stmt.kind, stmt.keyword.as_str()) {
                        (StatementKind::Dml, _) if !autocommit => set(&|i| i.in_transaction = true),
                        (StatementKind::Tcl, "COMMIT" | "ROLLBACK") => set(&|i| i.in_transaction = false),
                        _ => {}
                    }
                    if may_change_schema(&stmt.keyword)
                        && let Ok(schema) = query_schema(conn, &ctx.dialect).await
                    {
                        set(&|i| i.schema = schema.clone());
                    }
                }
                Err(error) => {
                    let disconnected = is_disconnect(&error);
                    if disconnected {
                        set(&|i| i.broken = true);
                    }
                    let stop = disconnected || matches!(error, Error::Cancelled) || !req.continue_on_error;
                    let offset = error_offset(&error, &step, ctx.dialect.error_position_in_bytes());
                    if let Some(hint) = recyclebin_hint(&ctx.dialect, &stmt.keyword, Some(&error)) {
                        queue.push_back(SessionEvent::Message { text: hint });
                    }
                    if req.explain && missing_db2_explain_tables(&ctx.dialect, &error) {
                        queue.push_back(SessionEvent::Message {
                            text: msg!("session.db2_explain_tables").current(),
                        });
                    }
                    if db2_reorg_pending(&ctx.dialect, &error) {
                        queue.push_back(SessionEvent::Message {
                            text: msg!("session.db2_reorg_pending").current(),
                        });
                    }
                    queue.push_back(SessionEvent::Failed { index, error, offset });
                    if stop {
                        break 'script;
                    }
                }
            }
            if cancelled.load(Ordering::SeqCst) {
                break 'script;
            }
        }
        queue.push_back(SessionEvent::Done);

        // 交出剩下的事件，最后一个是 Done
        if let Some((_, tx)) = pending.take() {
            reply(tx, Ok(queue.pop_front()));
        }
        // 最后一个事件交出后立即返回，之后的命令（提交、回滚等）由空闲循环处理
        while !queue.is_empty() {
            let cmd = rx.recv().await?;
            match cmd {
                Command::Next { reply: tx, .. } => reply(tx, Ok(queue.pop_front())),
                Command::Close { commit, reply: tx } => return Some((commit, tx)),
                Command::Execute { reply: tx, .. } => reply(tx, Err(busy())),
                Command::Apply { reply: tx, .. } => reply(tx, Err(busy())),
                Command::SetAutocommit { reply: tx, .. }
                | Command::Schema { reply: tx, .. }
                | Command::Commit { reply: tx }
                | Command::Rollback { reply: tx }
                | Command::Replace { reply: tx, .. } => reply(tx, Err(busy())),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use datluma_dialect::Variant;

    use super::*;
    use crate::fake::{FakeConn, Log};
    use crate::history::HistoryQuery;
    use crate::policy::DefaultPolicy;
    use crate::profile::{Environment, ProfileInput};
    use crate::store::Store;

    fn manager() -> (SessionManager, Arc<MetadataCache>) {
        let cache = Arc::new(MetadataCache::new());
        (SessionManager::new(Arc::new(DefaultPolicy), cache.clone(), HistoryLog::off()), cache)
    }

    fn open(m: &SessionManager, env: Environment) -> (SessionId, Log) {
        let log: Log = Arc::default();
        let input = ProfileInput { environment: env, ..crate::profile::tests::input("开发库") };
        let profile = Profile { id: "p1".into(), input, variant: None, folder: None };
        let id =
            m.open(&profile, Box::new(FakeConn::new(log.clone())), Dialect::new(Variant::Postgres)).unwrap();
        (id, log)
    }

    #[tokio::test]
    async fn close_owned_by_only_closes_that_operators_sessions() {
        let (m, _) = manager();
        let as_op = |id: &str| Operator { id: id.into(), name: id.into(), ip: None };
        let (a1, log_a) = Operator::scope(as_op("alice"), async { open(&m, Environment::Dev) }).await;
        let (a2, _) = Operator::scope(as_op("alice"), async { open(&m, Environment::Dev) }).await;
        let (b, _) = Operator::scope(as_op("bob"), async { open(&m, Environment::Dev) }).await;
        assert_eq!(m.close_owned_by("alice").await, 2);
        assert!(log_a.lock().unwrap().iter().any(|l| l == "close"), "{:?}", log_a.lock().unwrap());
        Operator::scope(as_op("alice"), async {
            assert!(m.info(a1).is_err() && m.info(a2).is_err());
        })
        .await;
        Operator::scope(as_op("bob"), async { assert!(m.info(b).is_ok()) }).await;
        assert_eq!(m.close_owned_by("nobody").await, 0);
    }

    #[tokio::test]
    async fn apply_commits_or_rolls_back_as_a_whole() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let m = SessionManager::new(
            Arc::new(DefaultPolicy),
            Arc::new(MetadataCache::new()),
            HistoryLog::inline(store.clone()),
        );
        let (id, log) = open(&m, Environment::Prod);
        let st = |index: usize, sql: &str| ChangeStatement {
            index,
            sql: sql.into(),
            params: vec![],
            preview: format!("{sql} -- 预览"),
            guard: None,
        };
        let ok = m
            .apply(id, vec![st(1, "DELETE FROM t WHERE id = 2"), st(0, "UPDATE t SET a = 1 WHERE id = 1")])
            .await
            .unwrap();
        assert_eq!((ok.applied, ok.failed), (2, None));
        let tail: Vec<String> = log.lock().unwrap().iter().rev().take(5).rev().cloned().collect();
        assert_eq!(
            tail,
            [
                "autocommit false",
                "execute DELETE FROM t WHERE id = 2",
                "execute UPDATE t SET a = 1 WHERE id = 1",
                "commit",
                "autocommit true"
            ]
        );

        // 第二条没有影响任何行：整体回滚，两条都记为失败
        let bad = m
            .apply(
                id,
                vec![
                    st(0, "UPDATE t SET a = 1 WHERE id = 1"),
                    st(3, "UPDATE t SET zero_rows = 1 WHERE id = 9"),
                ],
            )
            .await
            .unwrap();
        let failed = bad.failed.unwrap();
        assert_eq!((bad.applied, failed.index), (0, 3));
        assert!(matches!(failed.error, Error::Invalid { .. }));
        assert!(log.lock().unwrap().ends_with(&["rollback".to_string(), "autocommit true".to_string()]));
        let info = m.info(id).unwrap();
        assert!(info.autocommit && !info.in_transaction && !info.busy);
        let items = store.history(&HistoryQuery::default()).unwrap();
        assert_eq!(items[0].entry.sql, "UPDATE t SET zero_rows = 1 WHERE id = 9 -- 预览");
        assert!(items[0].entry.error.is_some() && items[1].entry.error.is_some(), "回滚时都记为失败");
        assert_eq!(items[2].entry.error, None);

        // 手动事务中不能提交编辑
        m.set_autocommit(id, false).await.unwrap();
        assert!(matches!(m.apply(id, vec![]).await, Err(Error::Invalid { .. })));
    }

    #[tokio::test]
    async fn records_history_for_each_executed_statement() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let m = SessionManager::new(
            Arc::new(DefaultPolicy),
            Arc::new(MetadataCache::new()),
            HistoryLog::inline(store.clone()),
        );
        let (id, _) = open(&m, Environment::None);
        m.set_schema(id, "app").await.unwrap();
        let req =
            ExecRequest { continue_on_error: true, ..ExecRequest::new("ROWS 3; UPDATE t SET a = 1; FAIL") };
        m.submit(id, req).await.unwrap();
        drain(&m, id).await;
        let items = store.history(&HistoryQuery::default()).unwrap();
        let got: Vec<_> =
            items.iter().map(|i| (i.entry.sql.as_str(), i.entry.rows, i.entry.error.is_some())).collect();
        assert_eq!(
            got,
            [("FAIL", None, true), ("UPDATE t SET a = 1", Some(1), false), ("ROWS 3", Some(3), false)]
        );
        let e = &items[2].entry;
        assert_eq!(
            (
                e.profile_id.as_str(),
                e.profile_name.as_str(),
                e.driver.as_str(),
                e.variant.as_deref(),
                e.schema.as_deref()
            ),
            ("p1", "开发库", "postgres", Some("postgres"), Some("app"))
        );
        assert!(e.elapsed_ms.is_some() && e.at > 0);

        // 执行计划不记
        m.submit(id, ExecRequest { explain: true, ..ExecRequest::new("ROWS 1") }).await.unwrap();
        drain(&m, id).await;
        assert_eq!(store.history(&HistoryQuery::default()).unwrap().len(), 3);
    }

    #[tokio::test]
    async fn statements_waiting_for_confirmation_are_not_recorded() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let m = SessionManager::new(
            Arc::new(DefaultPolicy),
            Arc::new(MetadataCache::new()),
            HistoryLog::inline(store.clone()),
        );
        let (id, _) = open(&m, Environment::Prod);
        m.execute(id, "ROWS 1; DROP TABLE t", false).await.unwrap();
        drain(&m, id).await;
        let items = store.history(&HistoryQuery::default()).unwrap();
        assert_eq!(items.iter().map(|i| i.entry.sql.as_str()).collect::<Vec<_>>(), ["ROWS 1"]);
        // 确认后执行的会记
        m.execute(id, "DROP TABLE t", true).await.unwrap();
        drain(&m, id).await;
        assert_eq!(store.history(&HistoryQuery::default()).unwrap()[0].entry.sql, "DROP TABLE t");
    }

    #[tokio::test]
    async fn sensitive_columns_are_masked_in_results() {
        let rule = crate::mask::MaskedColumn {
            schema: None,
            table: "t".into(),
            column: "n".into(),
            mask: crate::mask::MaskKind::Full,
        };
        let policy = crate::fake::SpyPolicy { masked: vec![rule], ..Default::default() };
        let m = SessionManager::new(Arc::new(policy), Arc::new(MetadataCache::new()), HistoryLog::off());
        let (id, _) = open(&m, Environment::Dev);
        m.execute(id, "ROWS 3", false).await.unwrap();
        let rows: Vec<Row> = drain(&m, id)
            .await
            .into_iter()
            .filter_map(|e| if let SessionEvent::Rows { rows } = e { Some(rows) } else { None })
            .flatten()
            .collect();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|r| r[0] == Value::String("******".into())), "{rows:?}");
    }

    /// 取完全部事件（每批最多 2 行）。
    async fn drain(m: &SessionManager, id: SessionId) -> Vec<SessionEvent> {
        let mut out = Vec::new();
        while let Some(ev) = m.next(id, 2).await.unwrap() {
            let done = ev == SessionEvent::Done;
            out.push(ev);
            if done {
                break;
            }
        }
        out
    }

    fn kinds(events: &[SessionEvent]) -> Vec<String> {
        events
            .iter()
            .map(|e| match e {
                SessionEvent::StatementStart { index, .. } => format!("start{index}"),
                SessionEvent::ResultStart { .. } => "result".into(),
                SessionEvent::Rows { rows } => format!("rows{}", rows.len()),
                SessionEvent::ResultEnd => "end".into(),
                SessionEvent::Affected { count } => format!("affected{count}"),
                SessionEvent::Message { .. } => "message".into(),
                SessionEvent::StatementEnd { index, .. } => format!("done{index}"),
                SessionEvent::ConfirmRequired { index, .. } => format!("confirm{index}"),
                SessionEvent::Failed { index, .. } => format!("failed{index}"),
                SessionEvent::Done => "DONE".into(),
            })
            .collect()
    }

    #[tokio::test]
    async fn pulls_rows_in_batches_across_statements() {
        let (m, _) = manager();
        let (id, _) = open(&m, Environment::None);
        let sql = "ROWS 5;\nUPDATE t SET a = 1 WHERE id = 1";
        m.execute(id, sql, false).await.unwrap();
        let events = drain(&m, id).await;
        assert_eq!(
            kinds(&events),
            [
                "start0",
                "result",
                "rows2",
                "rows2",
                "rows1",
                "end",
                "done0",
                "start1",
                "affected1",
                "done1",
                "DONE"
            ]
        );
        // 语句位置是字节偏移；每条都带上这次提交的语句总数
        assert!(matches!(&events[0], SessionEvent::StatementStart { total: 2, .. }));
        let SessionEvent::StatementStart { start, end, .. } = &events[7] else { panic!() };
        assert_eq!(&sql[*start..*end], "UPDATE t SET a = 1 WHERE id = 1");
        assert_eq!(m.next(id, 2).await.unwrap(), None, "脚本结束后没有事件");
        assert!(!m.info(id).unwrap().busy);
    }

    /// 语句在调用方取走 StatementStart、再来要数据时才执行，所以执行期间随时可以取消。
    #[tokio::test]
    async fn statement_runs_only_when_its_data_is_requested() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::None);
        m.execute(id, "ROWS 1; ROWS 2", false).await.unwrap();
        assert!(matches!(m.next(id, 5).await.unwrap(), Some(SessionEvent::StatementStart { index: 0, .. })));
        assert!(!log.lock().unwrap().iter().any(|l| l.starts_with("execute")), "取走开始事件时还没执行");
        assert!(matches!(m.next(id, 5).await.unwrap(), Some(SessionEvent::ResultStart { .. })));
        assert_eq!(log.lock().unwrap().iter().filter(|l| l.starts_with("execute")).count(), 1);
        drain(&m, id).await;
        assert_eq!(log.lock().unwrap().iter().filter(|l| l.starts_with("execute")).count(), 2);
    }

    #[tokio::test]
    async fn failure_stops_the_script() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::None);
        m.execute(id, "INSERT INTO t VALUES (1); FAIL; INSERT INTO t VALUES (2)", false).await.unwrap();
        let events = drain(&m, id).await;
        assert_eq!(kinds(&events), ["start0", "affected1", "done0", "start1", "failed1", "DONE"]);
        let SessionEvent::Failed { error, .. } = &events[4] else { panic!() };
        assert!(matches!(error, Error::Sql { code, .. } if code == "42000"));
        assert!(!log.lock().unwrap().iter().any(|l| l.contains("VALUES (2)")), "第三条没有执行");
    }

    #[tokio::test]
    async fn other_commands_are_busy_while_executing() {
        let (m, _) = manager();
        let (id, _) = open(&m, Environment::None);
        m.execute(id, "ROWS 3", false).await.unwrap();
        assert!(matches!(m.next(id, 1).await.unwrap(), Some(SessionEvent::StatementStart { .. })));
        assert!(m.info(id).unwrap().busy);
        assert!(matches!(m.commit(id).await, Err(Error::Busy { .. })));
        assert!(matches!(m.execute(id, "ROWS 1", false).await, Err(Error::Busy { .. })));
        drain(&m, id).await;
        m.commit(id).await.unwrap();
    }

    #[tokio::test]
    async fn production_requires_confirmation() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::Prod);
        let sql = "INSERT INTO t VALUES (1); DELETE FROM t; INSERT INTO t VALUES (2)";
        m.execute(id, sql, false).await.unwrap();
        let events = drain(&m, id).await;
        assert_eq!(kinds(&events), ["start0", "affected1", "done0", "confirm1", "DONE"]);
        let SessionEvent::ConfirmRequired { start, reason, .. } = &events[3] else { panic!() };
        assert!(reason.render(datluma_core::Lang::En).contains("WHERE"), "{reason:?}");
        assert!(!log.lock().unwrap().iter().any(|l| l.contains("DELETE")));
        // 确认后从这条重新提交
        m.execute(id, &sql[*start..], true).await.unwrap();
        assert_eq!(
            kinds(&drain(&m, id).await),
            ["start0", "affected1", "done0", "start1", "affected1", "done1", "DONE"]
        );
        assert!(log.lock().unwrap().iter().any(|l| l == "execute DELETE FROM t"));
    }

    #[tokio::test]
    async fn each_dangerous_statement_needs_its_own_confirmation() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::Prod);
        // 确认的是第一条；第二条仍要停下来确认
        m.execute(id, "DELETE FROM a; DELETE FROM b", true).await.unwrap();
        assert_eq!(kinds(&drain(&m, id).await), ["start0", "affected1", "done0", "confirm1", "DONE"]);
        assert!(!log.lock().unwrap().iter().any(|l| l == "execute DELETE FROM b"));
    }

    #[tokio::test]
    async fn cancel_while_waiting() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::None);
        m.execute(id, "SLEEP", false).await.unwrap();
        assert!(matches!(m.next(id, 2).await.unwrap(), Some(SessionEvent::StatementStart { .. })));
        let m = Arc::new(m);
        let fetch = {
            let m = m.clone();
            tokio::spawn(async move { m.next(id, 2).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        m.cancel(id).await.unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(5), fetch).await.unwrap().unwrap().unwrap();
        assert!(matches!(ev, Some(SessionEvent::Failed { error: Error::Cancelled, .. })), "{ev:?}");
        assert_eq!(m.next(id, 2).await.unwrap(), Some(SessionEvent::Done));
        assert!(log.lock().unwrap().contains(&"cancel".to_string()));
        // 取消后会话照常可用
        m.execute(id, "ROWS 1", false).await.unwrap();
        assert_eq!(kinds(&drain(&m, id).await).last().unwrap(), "DONE");
    }

    #[tokio::test]
    async fn manual_commit_tracks_pending_changes() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::None);
        m.set_autocommit(id, false).await.unwrap();
        m.execute(id, "SELECT 1", false).await.unwrap();
        drain(&m, id).await;
        assert!(!m.info(id).unwrap().in_transaction, "查询不算修改");
        m.execute(id, "UPDATE t SET a = 1 WHERE id = 1", false).await.unwrap();
        drain(&m, id).await;
        assert!(m.info(id).unwrap().in_transaction);
        m.commit(id).await.unwrap();
        assert!(!m.info(id).unwrap().in_transaction);
        m.execute(id, "DELETE FROM t WHERE id = 2", false).await.unwrap();
        drain(&m, id).await;
        // 关闭时有未提交的修改：按要求提交
        m.close(id, true).await.unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log.iter().filter(|l| *l == "commit").count(), 2, "{log:?}");
        assert_eq!(log.last().unwrap(), "close");
        assert!(matches!(m.info(id), Err(Error::NotFound { .. })));
    }

    #[tokio::test]
    async fn disconnect_marks_session_broken_until_replaced() {
        let (m, _) = manager();
        let (id, _) = open(&m, Environment::None);
        m.execute(id, "DISCONNECT", false).await.unwrap();
        let events = drain(&m, id).await;
        assert!(matches!(&events[1], SessionEvent::Failed { error: Error::Connect { .. }, .. }));
        assert!(m.info(id).unwrap().broken);
        assert!(matches!(m.execute(id, "ROWS 1", false).await, Err(Error::Connect { .. })), "不静默重连");
        let log: Log = Arc::default();
        m.replace_connection(id, Box::new(FakeConn::new(log)), Dialect::new(Variant::Postgres))
            .await
            .unwrap();
        assert!(!m.info(id).unwrap().broken);
        m.execute(id, "ROWS 1", false).await.unwrap();
        assert_eq!(kinds(&drain(&m, id).await).last().unwrap(), "DONE");
    }

    #[tokio::test]
    async fn ddl_invalidates_metadata_cache() {
        let (m, cache) = manager();
        let (id, _) = open(&m, Environment::None);
        cache.put(("p1".into(), datluma_dialect::meta::MetaKey::Tables, Default::default()), Arc::default());
        cache.put(("p2".into(), datluma_dialect::meta::MetaKey::Tables, Default::default()), Arc::default());
        m.execute(id, "SELECT 1", false).await.unwrap();
        drain(&m, id).await;
        assert_eq!(cache.len(), 2, "查询不影响缓存");
        m.execute(id, "CREATE TABLE t (id int)", false).await.unwrap();
        drain(&m, id).await;
        assert_eq!(cache.len(), 1, "DDL 后只清本连接配置的缓存");
    }

    #[tokio::test]
    async fn close_during_execution_rolls_back() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::None);
        m.set_autocommit(id, false).await.unwrap();
        m.execute(id, "UPDATE t SET a = 1 WHERE id = 1; ROWS 10", false).await.unwrap();
        for _ in 0..5 {
            m.next(id, 1).await.unwrap();
        }
        m.close(id, false).await.unwrap();
        let log = log.lock().unwrap();
        assert!(log.contains(&"rollback".to_string()) && log.last().unwrap() == "close", "{log:?}");
    }

    #[tokio::test]
    async fn continue_on_error_runs_the_rest() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::None);
        let req = ExecRequest {
            continue_on_error: true,
            ..ExecRequest::new("INSERT INTO t VALUES (1); FAIL; INSERT INTO t VALUES (2)")
        };
        m.submit(id, req).await.unwrap();
        let events = drain(&m, id).await;
        assert_eq!(
            kinds(&events),
            ["start0", "affected1", "done0", "start1", "failed1", "start2", "affected1", "done2", "DONE"]
        );
        assert!(log.lock().unwrap().iter().any(|l| l.contains("VALUES (2)")));
    }

    #[tokio::test]
    async fn continue_on_error_still_stops_on_cancel() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::None);
        m.submit(id, ExecRequest { continue_on_error: true, ..ExecRequest::new("SLEEP; ROWS 1") })
            .await
            .unwrap();
        assert!(matches!(m.next(id, 2).await.unwrap(), Some(SessionEvent::StatementStart { .. })));
        let m = Arc::new(m);
        let fetch = {
            let m = m.clone();
            tokio::spawn(async move { m.next(id, 2).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        m.cancel(id).await.unwrap();
        let ev = tokio::time::timeout(Duration::from_secs(5), fetch).await.unwrap().unwrap().unwrap();
        assert!(matches!(ev, Some(SessionEvent::Failed { error: Error::Cancelled, .. })), "{ev:?}");
        assert_eq!(m.next(id, 2).await.unwrap(), Some(SessionEvent::Done));
        assert!(!log.lock().unwrap().iter().any(|l| l == "execute ROWS 1"), "取消后不再执行后面的语句");
    }

    #[test]
    fn statement_at_cursor() {
        let d = Dialect::new(Variant::Postgres);
        let sql = "ROWS 1;\nROWS 2;\n\nROWS 3";
        let at = |c: usize| statement_at(d.split(sql), c).map(|s| s.text);
        assert_eq!(at(0).as_deref(), Some("ROWS 1"));
        assert_eq!(at(sql.find("ROWS 2").unwrap() + 2).as_deref(), Some("ROWS 2"));
        // 分号后面、空行上：取前一条
        assert_eq!(at(sql.find("ROWS 2").unwrap() + 7).as_deref(), Some("ROWS 2"));
        assert_eq!(at(sql.find("ROWS 3").unwrap() - 1).as_deref(), Some("ROWS 2"));
        assert_eq!(at(sql.find("ROWS 3").unwrap()).as_deref(), Some("ROWS 3"));
        assert_eq!(at(sql.len() + 5).as_deref(), Some("ROWS 3"));
        assert_eq!(at(0).as_deref(), statement_at(d.split("  ROWS 1"), 0).map(|s| s.text).as_deref());
        assert_eq!(statement_at(d.split("  \n "), 1), None);
    }

    #[tokio::test]
    async fn cursor_executes_one_statement() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::None);
        let sql = "ROWS 1;
UPDATE t SET a = 1 WHERE id = 1;
ROWS 3";
        let cursor = sql.find("UPDATE").unwrap() + 3;
        m.submit(id, ExecRequest { cursor: Some(cursor), ..ExecRequest::new(sql) }).await.unwrap();
        let events = drain(&m, id).await;
        assert_eq!(kinds(&events), ["start0", "affected1", "done0", "DONE"]);
        let SessionEvent::StatementStart { start, end, .. } = &events[0] else { panic!() };
        assert_eq!(&sql[*start..*end], "UPDATE t SET a = 1 WHERE id = 1", "范围仍是在提交的 SQL 中的偏移");
        assert_eq!(log.lock().unwrap().iter().filter(|l| l.starts_with("execute")).count(), 1);
    }

    #[tokio::test]
    async fn explain_runs_generated_statements_for_one_statement() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::Prod);
        let sql = "ROWS 1;\nDELETE FROM t";
        let req = ExecRequest { explain: true, ..ExecRequest::new(sql) };
        assert!(matches!(m.submit(id, req.clone()).await, Err(Error::Invalid { .. })), "多条语句");
        assert!(!m.info(id).unwrap().busy);
        // 生产库上的 DELETE 不带 WHERE：执行计划不执行语句，不需要确认
        let cursor = Some(sql.find("DELETE").unwrap());
        m.submit(id, ExecRequest { cursor, ..req }).await.unwrap();
        let events = drain(&m, id).await;
        assert_eq!(kinds(&events), ["start0", "affected1", "done0", "DONE"]);
        let SessionEvent::StatementStart { start, end, .. } = &events[0] else { panic!() };
        assert_eq!(&sql[*start..*end], "DELETE FROM t");
        let log = log.lock().unwrap();
        assert!(log.contains(&"execute EXPLAIN DELETE FROM t".to_string()), "{log:?}");
        assert!(!log.contains(&"execute DELETE FROM t".to_string()));
    }

    #[tokio::test]
    async fn sql_error_position_becomes_offset_in_submitted_sql() {
        let (m, _) = manager();
        let (id, _) = open(&m, Environment::None);
        // 语句内第 3 个字符；前面有中文，字节偏移与字符偏移不同
        let sql = "SELECT '数览';\nFAILAT 3";
        m.execute(id, sql, false).await.unwrap();
        let events = drain(&m, id).await;
        let Some(SessionEvent::Failed { offset, .. }) =
            events.iter().find(|e| matches!(e, SessionEvent::Failed { .. }))
        else {
            panic!("{events:?}")
        };
        assert_eq!(*offset, Some(sql.find("FAILAT").unwrap() + 2));
        // 没有位置时省略，序列化里也没有这个字段
        m.execute(id, "FAIL", false).await.unwrap();
        let events = drain(&m, id).await;
        let failed = events.iter().find(|e| matches!(e, SessionEvent::Failed { .. })).unwrap();
        assert!(matches!(failed, SessionEvent::Failed { offset: None, .. }));
        assert!(!serde_json::to_string(failed).unwrap().contains("offset"));
    }

    #[tokio::test]
    async fn tracks_current_schema() {
        let (m, _) = manager();
        let (id, log) = open(&m, Environment::None);
        assert_eq!(m.info(id).unwrap().schema, None, "打开时还没读取");
        m.refresh_schema(id).await.unwrap();
        assert_eq!(m.info(id).unwrap().schema.as_deref(), Some("public"));
        m.set_schema(id, "hr").await.unwrap();
        assert_eq!(m.info(id).unwrap().schema.as_deref(), Some("hr"));
        assert!(log.lock().unwrap().contains(&"execute SET search_path TO \"hr\"".to_string()));
        // 编辑器里执行的切换语句也会更新
        m.execute(id, "SET search_path TO \"sales\"", false).await.unwrap();
        drain(&m, id).await;
        assert_eq!(m.info(id).unwrap().schema.as_deref(), Some("sales"));
    }
}
