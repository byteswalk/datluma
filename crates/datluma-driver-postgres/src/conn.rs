use async_trait::async_trait;
use datluma_core::{Result, Value};
use datluma_driver::{CancelHandle, ColumnMeta, Connection, ExecStream, ServerInfo};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::task::JoinHandle;
use tokio_postgres::{Client, NoTls};

use crate::error::map_err;
use crate::exec::PgExec;
use crate::types::{PgParam, SpecialTypes, is_tick_candidate};

pub struct PgConnection {
    pub(crate) client: Client,
    pub(crate) notices: UnboundedReceiver<String>,
    pub(crate) conn_task: JoinHandle<()>,
    pub(crate) autocommit: bool,
    pub(crate) in_tx: bool,
    /// 加密连接时的 TLS 连接器；取消请求也要用它建立连接（服务器可能只接受加密连接）。
    pub(crate) tls: Option<tokio_postgres_rustls::MakeRustlsConnect>,
    pub(crate) lob_limit: usize,
    /// 人大金仓 SQL Server 模式特有格式的类型（time、datetime2、tinyint、bit、money），第一次遇到候选类型时查出。
    pub(crate) tick_types: Option<SpecialTypes>,
}

impl PgConnection {
    /// 按发送函数名查出 SQL Server 模式特有格式的类型。查询失败（不是人大金仓、事务已出错）时当作没有。
    /// 写 pg_catalog.text：V9R4 的 SQL Server 模式里 text 是 sys 下的类型，结果列读不出字符串。
    async fn load_tick_types(&self) -> SpecialTypes {
        let sql = format!(
            "SELECT t.oid, t.typsend::pg_catalog.text FROM pg_catalog.pg_type t WHERE t.typsend::pg_catalog.text IN ({})",
            SpecialTypes::SEND_FUNCTIONS
        );
        match self.client.query(&sql, &[]).await {
            Ok(rows) => SpecialTypes::from_rows(
                rows.iter()
                    .filter_map(|r| Some((r.try_get::<_, u32>(0).ok()?, r.try_get::<_, String>(1).ok()?))),
            ),
            Err(_) => SpecialTypes::default(),
        }
    }

    /// 手动提交模式下，在第一条语句前开启事务。写 START TRANSACTION：人大金仓的 SQL Server 模式不认单独的 BEGIN。
    async fn ensure_tx(&mut self) -> Result<()> {
        if !self.autocommit && !self.in_tx {
            self.client.batch_execute("START TRANSACTION").await.map_err(map_err)?;
            self.in_tx = true;
        }
        Ok(())
    }

    async fn end_tx(&mut self, sql: &str) -> Result<()> {
        if self.in_tx {
            self.client.batch_execute(sql).await.map_err(map_err)?;
            self.in_tx = false;
        }
        Ok(())
    }
}

#[async_trait]
impl Connection for PgConnection {
    async fn execute<'a>(
        &'a mut self,
        sql: &'a str,
        params: &'a [Value],
    ) -> Result<Box<dyn ExecStream + 'a>> {
        self.ensure_tx().await?;
        let stmt = self.client.prepare(sql).await.map_err(map_err)?;
        let candidate = stmt.columns().iter().map(|c| c.type_()).chain(stmt.params()).any(is_tick_candidate);
        if candidate && self.tick_types.is_none() {
            self.tick_types = Some(self.load_tick_types().await);
        }
        let ticks = self.tick_types.clone().unwrap_or_default();
        let pg_params: Vec<PgParam<'_>> = params.iter().map(|v| PgParam(v, &ticks)).collect();
        // &PgParam 实现了 ToSql，因而也实现了 BorrowToSql；它是 Send，可以跨 await 持有
        let args = || pg_params.iter();
        if stmt.columns().is_empty() {
            let n = self.client.execute_raw(&stmt, args()).await.map_err(map_err)?;
            Ok(Box::new(PgExec::affected(&mut self.notices, n)))
        } else {
            let columns =
                stmt.columns().iter().map(|c| ColumnMeta::new(c.name(), c.type_().name())).collect();
            let rows = self.client.query_raw(&stmt, args()).await.map_err(map_err)?;
            Ok(Box::new(PgExec::rows(&mut self.notices, columns, rows, self.lob_limit, ticks.clone())))
        }
    }

    fn set_lob_limit(&mut self, bytes: usize) {
        self.lob_limit = bytes;
    }

    fn cancel_handle(&self) -> CancelHandle {
        let token = self.client.cancel_token();
        let tls = self.tls.clone();
        CancelHandle::new(move || {
            let (token, tls) = (token.clone(), tls.clone());
            async move {
                match tls {
                    Some(t) => token.cancel_query(t).await,
                    None => token.cancel_query(NoTls).await,
                }
                .map_err(map_err)
            }
        })
    }

    async fn set_autocommit(&mut self, on: bool) -> Result<()> {
        if on {
            self.end_tx("COMMIT").await?;
        }
        self.autocommit = on;
        Ok(())
    }

    async fn commit(&mut self) -> Result<()> {
        self.end_tx("COMMIT").await
    }

    async fn rollback(&mut self) -> Result<()> {
        self.end_tx("ROLLBACK").await
    }

    async fn ping(&mut self) -> Result<()> {
        self.client.batch_execute("SELECT 1").await.map_err(map_err)
    }

    async fn server_info(&mut self) -> Result<ServerInfo> {
        let row = self.client.query_one("SELECT version()", &[]).await.map_err(map_err)?;
        Ok(ServerInfo { product: "PostgreSQL".into(), version: row.get(0) })
    }

    async fn close(self: Box<Self>) -> Result<()> {
        let this = *self;
        drop(this.client);
        // 连接任务在 Client 释放后会自行结束
        let _ = this.conn_task.await;
        Ok(())
    }
}
