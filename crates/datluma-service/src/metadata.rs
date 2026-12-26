//! 元数据浏览（设计文档 5.3、6.4 节）：每个连接配置一个小连接池（默认 2 个连接），不会被编辑器里正在跑的
//! 长查询堵住；查询结果按（连接配置、查询种类、参数）缓存，手动刷新或执行 DDL 后失效。
//! 有数据库这一层的驱动（SQL Server）按库分开连接池和缓存（`Profile::scope`），查询在连接的初始库中执行。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use datluma_core::schema::{Routine, Sequence, Synonym, Table, View};
use datluma_core::{Error, Result, msg};
use datluma_dialect::Dialect;
use datluma_dialect::meta::{
    self, MetaArgs, MetaKey, MetaQuery, MetaRows, ObjectInfo, SchemaInfo, TableRows,
};
use datluma_driver::{Connection, collect_all};
use tokio::sync::Semaphore;

use crate::policy::ObjectRef;
use crate::profile::{Profile, scope_of};
use crate::registry::DriverRegistry;
use crate::source::CredentialSource;

const SEARCH_LIMIT: usize = 500;

/// 全库查找的一条结果：`column` 为空时是表。
#[derive(Debug, Clone, serde::Serialize)]
pub struct SearchHit {
    pub table: String,
    pub column: Option<String>,
    pub comment: Option<String>,
}

/// 每个连接配置用于浏览元数据的最大连接数。
pub const METADATA_POOL_SIZE: usize = 2;

/// （`Profile::scope`、查询种类、参数）。
type CacheKey = (String, MetaKey, MetaArgs);

/// 元数据查询结果的缓存。
#[derive(Default)]
pub struct MetadataCache {
    entries: Mutex<HashMap<CacheKey, Arc<MetaRows>>>,
}

impl MetadataCache {
    pub fn new() -> Self {
        Self::default()
    }

    fn get(&self, key: &CacheKey) -> Option<Arc<MetaRows>> {
        self.entries.lock().ok()?.get(key).cloned()
    }

    pub(crate) fn put(&self, key: CacheKey, rows: Arc<MetaRows>) {
        if let Ok(mut e) = self.entries.lock() {
            e.insert(key, rows);
        }
    }

    /// 丢掉一条缓存的查询结果（这个连接配置的所有库中的，下次重新查询）。
    pub fn forget(&self, profile_id: &str, key: MetaKey, args: &MetaArgs) {
        if let Ok(mut e) = self.entries.lock() {
            e.retain(|(p, k, a), _| !(scope_of(p, profile_id) && *k == key && a == args));
        }
    }

    pub fn len(&self) -> usize {
        self.entries.lock().map(|e| e.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 让某个连接配置的缓存失效：给出 schema 时只清这个 schema 下的查询（以及 schema 列表），否则全部清掉。
    /// schema 名不区分大小写比较（未加引号的名字在各库中的大小写规则不同）。
    pub fn invalidate(&self, profile_id: &str, schema: Option<&str>) {
        let Ok(mut e) = self.entries.lock() else { return };
        e.retain(|(p, key, args), _| {
            if !scope_of(p, profile_id) {
                return true;
            }
            match schema {
                None => false,
                Some(s) => {
                    let same = args.schema.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(s));
                    !(same || matches!(key, MetaKey::Schemas | MetaKey::Catalogs))
                }
            }
        });
    }

    /// DDL 执行后调用：对象都带 schema 时只清这些 schema，否则（如 `DROP TABLE t`）清掉整个连接配置的缓存。
    pub fn invalidate_objects(&self, profile_id: &str, objects: &[ObjectRef]) {
        if objects.is_empty() || objects.iter().any(|o| o.schema.is_none()) {
            self.invalidate(profile_id, None);
        } else {
            for o in objects {
                self.invalidate(profile_id, o.schema.as_deref());
            }
        }
    }
}

struct Pool {
    permits: Semaphore,
    idle: Mutex<Vec<(Box<dyn Connection>, Dialect)>>,
}

/// 在元数据连接上执行一条查询，取回全部行。
async fn query(
    conn: &mut dyn Connection,
    q: &MetaQuery,
    dialect: &Dialect,
    key: MetaKey,
    args: &MetaArgs,
) -> Result<MetaRows> {
    let mut stream = conn.execute(&q.sql, &q.params).await?;
    let events = collect_all(stream.as_mut(), 1000).await?;
    MetaRows::from_events(events).map(|r| dialect.adapt_rows(key, args, r))
}

/// 达梦的错误码：-2106 视图不存在，-2207 带别名的列不存在，-2111 不带别名的列不存在。
fn missing_in_catalog(code: &str) -> bool {
    matches!(code, "-2106" | "-2207" | "-2111")
}

pub struct MetadataService {
    registry: Arc<DriverRegistry>,
    credentials: Arc<dyn CredentialSource>,
    cache: Arc<MetadataCache>,
    pools: Mutex<HashMap<String, Arc<Pool>>>,
}

impl MetadataService {
    pub fn new(
        registry: Arc<DriverRegistry>,
        credentials: Arc<dyn CredentialSource>,
        cache: Arc<MetadataCache>,
    ) -> Self {
        Self { registry, credentials, cache, pools: Mutex::new(HashMap::new()) }
    }

    pub fn cache(&self) -> &Arc<MetadataCache> {
        &self.cache
    }

    fn pool(&self, profile_id: &str) -> Result<Arc<Pool>> {
        let mut pools =
            self.pools.lock().map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "pools")))?;
        Ok(pools
            .entry(profile_id.to_string())
            .or_insert_with(|| {
                Arc::new(Pool { permits: Semaphore::new(METADATA_POOL_SIZE), idle: Mutex::new(Vec::new()) })
            })
            .clone())
    }

    /// 关闭某个连接配置（所有库）的元数据连接并清掉缓存（连接配置被修改或删除时调用）。
    pub async fn forget(&self, profile_id: &str) -> Result<()> {
        let pools: Vec<Arc<Pool>> = {
            let mut all = self
                .pools
                .lock()
                .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "pools")))?;
            let keys: Vec<String> = all.keys().filter(|k| scope_of(k, profile_id)).cloned().collect();
            keys.iter().filter_map(|k| all.remove(k)).collect()
        };
        for pool in pools {
            let idle: Vec<_> = pool.idle.lock().map(|mut v| v.drain(..).collect()).unwrap_or_default();
            for (conn, _) in idle {
                let _ = conn.close().await;
            }
        }
        self.cache.invalidate(profile_id, None);
        Ok(())
    }

    /// 执行一条元数据查询（先查缓存）。该方言没有这种查询时返回 None。
    pub async fn rows(
        &self,
        profile: &Profile,
        key: MetaKey,
        args: &MetaArgs,
    ) -> Result<Option<Arc<MetaRows>>> {
        let result = self.run(profile, key, args, |d| d.meta_query(key, args)).await;
        // 旧版 DM8 没有某个系统视图或视图里没有某一列，改用不依赖它的查询
        let (Err(Error::Sql { code, .. }), Some(fallback)) = (&result, key.fallback()) else { return result };
        if !missing_in_catalog(code) {
            return result;
        }
        match self.run(profile, key, args, |d| d.meta_query(fallback, args)).await? {
            Some(rows) => {
                tracing::warn!(query = key.as_str(), "系统视图缺失，已改用简化查询");
                Ok(Some(rows))
            }
            None => result,
        }
    }

    /// 执行 `build` 生成的查询，按（连接配置、`key`、`args`）缓存。`build` 返回 None 时不执行，返回 None。
    pub(crate) async fn run(
        &self,
        profile: &Profile,
        key: MetaKey,
        args: &MetaArgs,
        build: impl FnOnce(&Dialect) -> Result<Option<MetaQuery>>,
    ) -> Result<Option<Arc<MetaRows>>> {
        let cache_key = (profile.scope(), key, args.clone());
        if let Some(rows) = self.cache.get(&cache_key) {
            return Ok(Some(rows));
        }
        let pool = self.pool(&profile.scope())?;
        let _permit =
            pool.permits.acquire().await.map_err(|_| Error::internal(msg!("metadata.pool_closed")))?;
        let idle = pool
            .idle
            .lock()
            .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "pool")))?
            .pop();
        let reused = idle.is_some();
        let (mut conn, mut dialect) = match idle {
            Some(c) => c,
            None => {
                let password = self.credentials.password(&profile.id).await?.unwrap_or_default();
                self.registry.connect(profile, password).await?
            }
        };
        let Some(q) = build(&dialect)? else {
            pool.idle
                .lock()
                .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "pool")))?
                .push((conn, dialect));
            return Ok(None);
        };
        let mut result = query(conn.as_mut(), &q, &dialect, key, args).await;
        // 数据库重启过：池里留着的连接都已断开。丢掉它们，新建一个连接再试一次，用户不用手动刷新
        if reused && matches!(result, Err(Error::Connect { .. })) {
            let _ = conn.close().await;
            let stale: Vec<_> = pool
                .idle
                .lock()
                .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "pool")))?
                .drain(..)
                .collect();
            for (c, _) in stale {
                let _ = c.close().await;
            }
            let password = self.credentials.password(&profile.id).await?.unwrap_or_default();
            (conn, dialect) = self.registry.connect(profile, password).await?;
            result = query(conn.as_mut(), &q, &dialect, key, args).await;
        }
        match result {
            Ok(rows) => {
                pool.idle
                    .lock()
                    .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "pool")))?
                    .push((conn, dialect));
                let rows = Arc::new(rows);
                self.cache.put(cache_key, rows.clone());
                Ok(Some(rows))
            }
            Err(e) => {
                // 连接断开时丢弃这个连接，下次重新建立；其他错误（如权限不足）连接仍可复用
                if matches!(e, Error::Connect { .. }) {
                    let _ = conn.close().await;
                } else {
                    pool.idle
                        .lock()
                        .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "pool")))?
                        .push((conn, dialect));
                }
                Err(e)
            }
        }
    }

    async fn rows_or_empty(&self, profile: &Profile, key: MetaKey, args: &MetaArgs) -> Result<Arc<MetaRows>> {
        Ok(self.rows(profile, key, args).await?.unwrap_or_default())
    }

    /// 连接的方言（取一次连接上的识别结果）。
    pub async fn dialect(&self, profile: &Profile) -> Result<Dialect> {
        let pool = self.pool(&profile.scope())?;
        if let Some((_, d)) = pool
            .idle
            .lock()
            .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "pool")))?
            .last()
        {
            return Ok(*d);
        }
        let _permit =
            pool.permits.acquire().await.map_err(|_| Error::internal(msg!("metadata.pool_closed")))?;
        let password = self.credentials.password(&profile.id).await?.unwrap_or_default();
        let (conn, dialect) = self.registry.connect(profile, password).await?;
        pool.idle
            .lock()
            .map_err(|_| Error::internal(msg!("internal.lock_poisoned", lock = "pool")))?
            .push((conn, dialect));
        Ok(dialect)
    }

    /// 数据库列表（只有 SQL Server 有这一层，其他驱动返回空）。
    pub async fn catalogs(&self, profile: &Profile, filter: Option<&str>) -> Result<Vec<SchemaInfo>> {
        let args = MetaArgs { filter: filter.map(Into::into), ..Default::default() };
        match self.rows(profile, MetaKey::Catalogs, &args).await? {
            Some(rows) => meta::schemas(&rows),
            None => Ok(vec![]),
        }
    }

    pub async fn schemas(&self, profile: &Profile, filter: Option<&str>) -> Result<Vec<SchemaInfo>> {
        let args = MetaArgs { filter: filter.map(Into::into), ..Default::default() };
        meta::schemas(&*self.rows_or_empty(profile, MetaKey::Schemas, &args).await?)
    }

    /// 全库查找：schema 下名称或注释含 `q` 的表和列，不分大小写，最多 `SEARCH_LIMIT` 条。
    pub async fn search(&self, profile: &Profile, schema: &str, q: &str) -> Result<Vec<SearchHit>> {
        let needle = q.trim().to_lowercase();
        if needle.is_empty() {
            return Ok(vec![]);
        }
        let hit = |name: &str, comment: Option<&str>| {
            name.to_lowercase().contains(&needle)
                || comment.is_some_and(|c| c.to_lowercase().contains(&needle))
        };
        let args = MetaArgs { schema: Some(schema.into()), ..Default::default() };
        let mut out = Vec::new();
        for r in self.rows_or_empty(profile, MetaKey::Tables, &args).await?.iter() {
            let (table, comment) = (r.name("name"), r.text("comment"));
            if hit(&table, comment.as_deref()) {
                out.push(SearchHit { table, column: None, comment });
            }
        }
        for r in self.rows_or_empty(profile, MetaKey::Columns, &args).await?.iter() {
            let (column, comment) = (r.name("name"), r.text("comment"));
            if hit(&column, comment.as_deref()) {
                out.push(SearchHit { table: r.name("table_name"), column: Some(column), comment });
            }
        }
        out.truncate(SEARCH_LIMIT);
        Ok(out)
    }

    /// 对象树中某个 schema 下的表、视图或物化视图列表。
    pub async fn objects(
        &self,
        profile: &Profile,
        schema: &str,
        key: MetaKey,
        filter: Option<&str>,
    ) -> Result<Vec<ObjectInfo>> {
        if !matches!(key, MetaKey::Tables | MetaKey::Views | MetaKey::MaterializedViews) {
            return Err(Error::invalid(msg!("metadata.not_object_list", key = format!("{key:?}"))));
        }
        let args =
            MetaArgs { schema: Some(schema.into()), filter: filter.map(Into::into), ..Default::default() };
        meta::objects(key, &*self.rows_or_empty(profile, key, &args).await?)
    }

    /// 表明细：给出 `table` 时只取这一张，否则取整个 schema（六条查询）。
    pub async fn tables(&self, profile: &Profile, schema: &str, table: Option<&str>) -> Result<Vec<Table>> {
        let args =
            MetaArgs { schema: Some(schema.into()), table: table.map(Into::into), ..Default::default() };
        let mut rows = Vec::with_capacity(6);
        for key in MetaKey::TABLE_DETAIL {
            rows.push(self.rows_or_empty(profile, key, &args).await?);
        }
        let [tables, columns, keys, checks, indexes, triggers]: [Arc<MetaRows>; 6] =
            rows.try_into().map_err(|_| Error::internal(msg!("metadata.table_detail_count")))?;
        let rows = TableRows {
            tables: (*tables).clone(),
            columns: (*columns).clone(),
            keys: (*keys).clone(),
            checks: (*checks).clone(),
            indexes: (*indexes).clone(),
            triggers: (*triggers).clone(),
        };
        let dialect = self.dialect(profile).await?;
        let mut out = meta::tables(&dialect, &rows)?;
        // GoldenDB 的分布方式只在 SHOW CREATE TABLE 里，逐表取
        if dialect.variant() == datluma_dialect::Variant::GoldenDb {
            for t in &mut out {
                let Some(q) = dialect.ddl_query(datluma_dialect::DdlKind::Table, schema, &t.name)? else {
                    continue;
                };
                let args = MetaArgs {
                    schema: Some(schema.into()),
                    name: Some(t.name.clone()),
                    kind: Some(datluma_dialect::DdlKind::Table.as_str().into()),
                    ..Default::default()
                };
                let rows = self.run(profile, MetaKey::Ddl, &args, |_| Ok(Some(q))).await?.unwrap_or_default();
                t.distribution =
                    datluma_dialect::ddl_text(&rows).and_then(|d| dialect.distribution_from_ddl(&d));
            }
        }
        Ok(out)
    }

    /// 视图或物化视图（含列）。
    pub async fn views(&self, profile: &Profile, schema: &str, key: MetaKey) -> Result<Vec<View>> {
        let args = MetaArgs { schema: Some(schema.into()), ..Default::default() };
        let views = self.rows_or_empty(profile, key, &args).await?;
        let columns = self.rows_or_empty(profile, MetaKey::Columns, &args).await?;
        meta::views(&self.dialect(profile).await?, key, &views, &columns)
    }

    pub async fn sequences(&self, profile: &Profile, schema: &str) -> Result<Vec<Sequence>> {
        let args = MetaArgs { schema: Some(schema.into()), ..Default::default() };
        let rows = self.rows(profile, MetaKey::Sequences, &args).await?;
        rows.map_or(Ok(vec![]), |r| meta::sequences(&r))
    }

    pub async fn routines(&self, profile: &Profile, schema: &str) -> Result<Vec<Routine>> {
        let args = MetaArgs { schema: Some(schema.into()), ..Default::default() };
        meta::routines(&*self.rows_or_empty(profile, MetaKey::Routines, &args).await?)
    }

    pub async fn synonyms(&self, profile: &Profile, schema: &str) -> Result<Vec<Synonym>> {
        let args = MetaArgs { schema: Some(schema.into()), ..Default::default() };
        let rows = self.rows(profile, MetaKey::Synonyms, &args).await?;
        rows.map_or(Ok(vec![]), |r| meta::synonyms(&r))
    }

    /// 视图定义（`ViewDefinition`）或程序源码（`RoutineSource`，需要 `kind`）。
    pub async fn source(
        &self,
        profile: &Profile,
        schema: &str,
        key: MetaKey,
        name: &str,
        kind: Option<&str>,
    ) -> Result<Option<String>> {
        if !matches!(key, MetaKey::ViewDefinition | MetaKey::RoutineSource) {
            return Err(Error::invalid(msg!("metadata.not_source", key = format!("{key:?}"))));
        }
        let args = MetaArgs {
            schema: Some(schema.into()),
            name: Some(name.into()),
            kind: kind.map(Into::into),
            ..Default::default()
        };
        match self.rows(profile, key, &args).await? {
            Some(rows) => meta::source_text(key, &rows),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_view_or_column_uses_the_basic_query() {
        assert!(["-2106", "-2207", "-2111"].into_iter().all(missing_in_catalog));
        // 权限不足要照原样报出来
        assert!(!missing_in_catalog("-5504"));
    }

    fn args(schema: &str) -> MetaArgs {
        MetaArgs { schema: Some(schema.into()), ..Default::default() }
    }

    fn filled() -> MetadataCache {
        let c = MetadataCache::new();
        let rows = Arc::new(MetaRows::default());
        c.put(("p".into(), MetaKey::Schemas, MetaArgs::default()), rows.clone());
        c.put(("p".into(), MetaKey::Tables, args("HR")), rows.clone());
        c.put(("p".into(), MetaKey::Columns, args("hr")), rows.clone());
        c.put(("p".into(), MetaKey::Tables, args("SALES")), rows.clone());
        c.put(("q".into(), MetaKey::Tables, args("HR")), rows);
        c
    }

    #[tokio::test]
    async fn a_dropped_pooled_connection_is_replaced_without_an_error() {
        let (service, id, log, _dir) = crate::compare::tests::service();
        let profile = service.profile(&id).unwrap();
        let args = MetaArgs::default();
        // 假驱动认得的查询，返回一个结果集
        let query = |_: &Dialect| {
            Ok(Some(MetaQuery {
                key: MetaKey::Schemas,
                sql: "SELECT current_schema()".into(),
                params: vec![],
            }))
        };
        service.metadata.run(&profile, MetaKey::Schemas, &args, query).await.unwrap();
        // 数据库重启：池里的连接断开，缓存也清掉，下一次查询要走连接
        log.lock().unwrap().push("restart".into());
        service.metadata.cache().invalidate(&id, None);
        service
            .metadata
            .run(&profile, MetaKey::Schemas, &args, query)
            .await
            .expect("应自动重连，不报连接断开");
        let connects = log.lock().unwrap().iter().filter(|l| *l == "connect").count();
        assert_eq!(connects, 2, "断开后只新建一个连接");
    }

    #[test]
    fn invalidate_by_schema_is_case_insensitive_and_drops_schema_list() {
        let c = filled();
        c.invalidate("p", Some("hr"));
        assert_eq!(c.len(), 2, "只剩 p/SALES 和 q/HR");
        assert!(c.get(&("p".into(), MetaKey::Tables, args("SALES"))).is_some());
        assert!(c.get(&("q".into(), MetaKey::Tables, args("HR"))).is_some());
        c.invalidate("p", None);
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn ddl_without_schema_clears_the_whole_profile() {
        let c = filled();
        c.invalidate_objects("p", &[ObjectRef { schema: Some("SALES".into()), name: "t".into() }]);
        assert_eq!(c.len(), 3);
        c.invalidate_objects("p", &[ObjectRef { schema: None, name: "t".into() }]);
        assert_eq!(c.len(), 1);
        c.invalidate_objects("q", &[]);
        assert!(c.is_empty());
    }
}
