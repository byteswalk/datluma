//! 测试用的假驱动：按 SQL 文本给出预设的结果，并记录收到的调用。
//!
//! - `ROWS n`：返回一个结果集，n 行，每行一个整数；
//! - `FAIL`：SQL 错误；`FAILAT n`：带出错位置 n 的 SQL 错误；`DISCONNECT`：连接错误；
//! - `SELECT current_schema()`：当前 schema（初始为 public），`SET search_path TO "x"` 切换它；
//! - `SELECT COUNT(*) …`：一行一列的 3（表设计器重建时核对行数）；
//! - `SLEEP`：一直等到被取消，然后返回 `Cancelled`；
//! - 参数中有文本 `FAIL` 时报 SQL 错误，有 `SLEEP` 时同 `SLEEP`（导入测试用）；
//! - 其他：影响 1 行。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use datluma_core::{Error, Result, Value};
use datluma_driver::{
    CancelHandle, Capabilities, ColumnMeta, ConnectParams, Connection, Driver, DriverId, ExecEvent,
    ExecStream, ServerInfo,
};
use tokio::sync::Notify;

use crate::policy::{Decision, ExecContext, Operation, Outcome, Policy, StatementInfo};

pub type Log = Arc<Mutex<Vec<String>>>;

/// 测试用策略：`block` 指定的功能要走工单，其余放行；记下收到的执行结果。
#[derive(Default)]
pub struct SpyPolicy {
    pub block: Option<Operation>,
    pub reported: Mutex<Vec<(String, Operation)>>,
    /// 要遮掩的列。
    pub masked: Vec<crate::mask::MaskedColumn>,
}

#[async_trait]
impl Policy for SpyPolicy {
    async fn before_execute(&self, ctx: &ExecContext, _: &StatementInfo, _: &str) -> Decision {
        if self.block == Some(ctx.operation) {
            Decision::RequireTicket { reason: datluma_core::msg!("policy.ticket_required") }
        } else {
            Decision::Allow
        }
    }

    async fn after_execute(
        &self,
        ctx: &ExecContext,
        _: &StatementInfo,
        sql: &str,
        _: &Outcome,
        _: Option<u64>,
    ) {
        self.reported.lock().unwrap().push((sql.to_string(), ctx.operation));
    }

    async fn masked_columns(&self, _: &ExecContext) -> Vec<crate::mask::MaskedColumn> {
        self.masked.clone()
    }
}

pub struct FakeDriver {
    pub log: Log,
}

#[async_trait]
impl Driver for FakeDriver {
    fn id(&self) -> DriverId {
        DriverId::Postgres
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            catalogs: true,
            schemas: true,
            transactional_ddl: true,
            cancel: true,
            explain: false,
            multiple_result_sets: false,
        }
    }

    async fn connect(&self, p: &ConnectParams) -> Result<Box<dyn Connection>> {
        if p.password == "wrong" {
            return Err(Error::Auth { message: "密码错误".into() });
        }
        self.log.lock().unwrap().push("connect".into());
        Ok(Box::new(FakeConn::new(self.log.clone())))
    }
}

pub struct FakeConn {
    log: Log,
    /// 建立时日志里已有几条 `restart`：之后再多出来，说明"服务器重启过"，这个连接已断开。
    born: usize,
    schema: String,
    cancelled: Arc<AtomicBool>,
    wake: Arc<Notify>,
}

/// 日志里的 `restart` 条数：测试往日志里加一条就相当于数据库重启，之前建立的连接都会断开。
fn restarts(log: &Log) -> usize {
    log.lock().unwrap().iter().filter(|l| *l == "restart").count()
}

impl FakeConn {
    pub fn new(log: Log) -> Self {
        let born = restarts(&log);
        Self {
            log,
            born,
            schema: "public".into(),
            cancelled: Arc::new(AtomicBool::new(false)),
            wake: Arc::new(Notify::new()),
        }
    }
}

struct FakeStream {
    events: VecDeque<ExecEvent>,
    rows_left: i64,
    next_value: i64,
    sleep: Option<(Arc<AtomicBool>, Arc<Notify>)>,
}

#[async_trait]
impl ExecStream for FakeStream {
    async fn next(&mut self, max_rows: usize) -> Result<Option<ExecEvent>> {
        if let Some((flag, wake)) = &self.sleep {
            while !flag.swap(false, Ordering::SeqCst) {
                wake.notified().await;
            }
            self.sleep = None;
            return Err(Error::Cancelled);
        }
        if let Some(ev) = self.events.pop_front() {
            return Ok(Some(ev));
        }
        if self.rows_left > 0 {
            let n = (max_rows as i64).min(self.rows_left);
            let rows = (0..n).map(|k| vec![Value::Int(self.next_value + k)]).collect();
            self.next_value += n;
            self.rows_left -= n;
            if self.rows_left == 0 {
                self.events.push_back(ExecEvent::ResultEnd);
            }
            return Ok(Some(ExecEvent::Rows(rows)));
        }
        Ok(None)
    }
}

#[async_trait]
impl Connection for FakeConn {
    fn set_lob_limit(&mut self, bytes: usize) {
        self.log.lock().unwrap().push(format!("lob_limit {bytes}"));
    }

    async fn execute<'a>(
        &'a mut self,
        sql: &'a str,
        params: &'a [Value],
    ) -> Result<Box<dyn ExecStream + 'a>> {
        let sql = sql.trim();
        if restarts(&self.log) > self.born {
            return Err(Error::connect("连接已断开"));
        }
        self.log.lock().unwrap().push(format!("execute {sql}"));
        // 导出只接受查询语句：`SELECT ROWS n`、`SELECT SLEEP`、`SELECT FAIL` 与去掉 SELECT 的语句相同
        let sql = sql
            .strip_prefix("SELECT ")
            .filter(|s| s.starts_with("ROWS ") || matches!(*s, "SLEEP" | "FAIL"))
            .unwrap_or(sql);
        let mut stream = FakeStream { events: VecDeque::new(), rows_left: 0, next_value: 1, sleep: None };
        let param = |text: &str| params.iter().any(|p| matches!(p, Value::String(s) if s == text));
        if param("FAIL") {
            return Err(Error::Sql { code: "23505".into(), message: "重复的键".into(), position: None });
        }
        if param("SLEEP") {
            stream.sleep = Some((self.cancelled.clone(), self.wake.clone()));
            return Ok(Box::new(stream));
        }
        match sql {
            "FAIL" => {
                return Err(Error::Sql {
                    code: "42000".into(), message: "语法错误".into(), position: None
                });
            }
            "DISCONNECT" => return Err(Error::connect("连接中断")),
            "SELECT current_schema()" => {
                stream
                    .events
                    .push_back(ExecEvent::ResultStart { columns: vec![ColumnMeta::new("s", "text")] });
                stream.events.push_back(ExecEvent::Rows(vec![vec![Value::String(self.schema.clone())]]));
                stream.events.push_back(ExecEvent::ResultEnd);
            }
            _ if sql.starts_with("FAILAT ") => {
                return Err(Error::Sql {
                    code: "42601".into(),
                    message: "语法错误".into(),
                    position: sql[7..].parse().ok(),
                });
            }
            _ if sql.starts_with("SET search_path TO ") => {
                self.schema = sql[19..].trim_matches('"').to_string();
                stream.events.push_back(ExecEvent::Affected(0));
            }
            "SLEEP" => stream.sleep = Some((self.cancelled.clone(), self.wake.clone())),
            _ if sql.starts_with("SELECT COUNT(*) ") => {
                stream
                    .events
                    .push_back(ExecEvent::ResultStart { columns: vec![ColumnMeta::new("n", "int8")] });
                stream.events.push_back(ExecEvent::Rows(vec![vec![Value::Int(3)]]));
                stream.events.push_back(ExecEvent::ResultEnd);
            }
            // 表数据编辑的冲突：没有影响任何行
            _ if sql.contains("zero_rows") => stream.events.push_back(ExecEvent::Affected(0)),
            // `SELECT n FROM t LIMIT 3` 和 `ROWS 3` 一样，只是能当查询解析
            _ => match sql
                .strip_prefix("ROWS ")
                .or_else(|| sql.strip_prefix("SELECT n FROM t LIMIT "))
                .and_then(|n| n.parse::<i64>().ok())
            {
                Some(n) => {
                    stream
                        .events
                        .push_back(ExecEvent::ResultStart { columns: vec![ColumnMeta::new("n", "int4")] });
                    stream.rows_left = n;
                    if n == 0 {
                        stream.events.push_back(ExecEvent::ResultEnd);
                    }
                }
                None => stream.events.push_back(ExecEvent::Affected(1)),
            },
        }
        Ok(Box::new(stream))
    }

    fn cancel_handle(&self) -> CancelHandle {
        let (flag, wake, log) = (self.cancelled.clone(), self.wake.clone(), self.log.clone());
        CancelHandle::new(move || {
            let (flag, wake, log) = (flag.clone(), wake.clone(), log.clone());
            async move {
                log.lock().unwrap().push("cancel".into());
                flag.store(true, Ordering::SeqCst);
                wake.notify_one();
                Ok(())
            }
        })
    }

    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        self.log.lock().unwrap().push(format!("autocommit {on}"));
        Ok(())
    }

    async fn commit(&mut self) -> Result<()> {
        self.log.lock().unwrap().push("commit".into());
        Ok(())
    }

    async fn rollback(&mut self) -> Result<()> {
        self.log.lock().unwrap().push("rollback".into());
        Ok(())
    }

    async fn ping(&mut self) -> Result<()> {
        Ok(())
    }

    async fn server_info(&mut self) -> Result<ServerInfo> {
        Ok(ServerInfo { product: "PostgreSQL".into(), version: "PostgreSQL 17.0 (fake)".into() })
    }

    async fn close(self: Box<Self>) -> Result<()> {
        self.log.lock().unwrap().push("close".into());
        Ok(())
    }
}
