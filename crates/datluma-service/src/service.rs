//! 服务层入口：把本地库、密码、驱动、会话、元数据组装在一起，供 API 层调用。

use std::path::Path;
use std::sync::Arc;

use datluma_core::{Lang, Result, set_default_lang};
use datluma_dialect::{Dialect, OpsQuery, Variant};

use crate::connimport::{self, ImportFile, ImportOutcome, PreviewRow};
use crate::export::ExportManager;
use crate::history::HistoryLog;
use crate::metadata::{MetadataCache, MetadataService};
use crate::migrate::MigrationRecords;
use crate::model::ModelStore;
use crate::policy::{DefaultPolicy, Policy};
use crate::profile::{Profile, ProfileInput};
use crate::registry::{DriverRegistry, ServerSummary};
use crate::secret::{Secrets, ssh_secret_name};
use crate::session::{SessionId, SessionInfo, SessionManager};
use crate::source::{CredentialSource, ProfileSource};
use crate::store::Store;
use crate::task::TaskManager;

/// 界面语言设置：`auto`（跟随系统）、`zh-CN`、`en`。
pub const LANG_SETTING: &str = "ui.lang";

pub struct Service {
    pub store: Arc<Store>,
    pub secrets: Arc<Secrets>,
    pub registry: Arc<DriverRegistry>,
    pub sessions: SessionManager,
    pub metadata: MetadataService,
    /// 导出任务（M1c3）。
    pub exports: ExportManager,
    /// 导入和执行 SQL 文件的任务、上传的文件（M2b）。
    pub tasks: TaskManager,
    /// 打开的模型（M4a）。
    pub models: ModelStore,
    /// 迁移记录（M5b）。
    pub migrations: MigrationRecords,
    /// 历史数据归档的记录（备份做深 T5）。
    pub(crate) archives: crate::archive::ArchiveRecords,
    /// 数据比对的结果，同步时取用。
    pub(crate) data_diffs: crate::datacompare::DataDiffs,
    pub(crate) history: HistoryLog,
    credentials: Arc<dyn CredentialSource>,
    profiles: Arc<dyn ProfileSource>,
}

impl Service {
    /// 打开数据目录下的本地库，检测系统钥匙串，使用默认执行策略。
    pub fn open(data_dir: &Path) -> Result<Self> {
        let store = Arc::new(Store::open(data_dir)?);
        let secrets = Arc::new(Secrets::detect(store.clone()));
        let registry = Arc::new(DriverRegistry::new(store.clone()));
        let service = Self::with_parts(store, secrets, registry, Arc::new(DefaultPolicy));
        service.apply_lang_setting()?;
        service.exports.set_dir(data_dir.join("exports"));
        service.tasks.set_dirs(data_dir.join("tasks"), data_dir.join("imports"));
        service.migrations.set_dir(data_dir.join("migrations"));
        service.archives.set_dir(data_dir.join("archives"));
        Ok(service)
    }

    /// 按设置 `ui.lang` 设定进程的默认语言。
    pub fn apply_lang_setting(&self) -> Result<()> {
        let value = self.store.setting(LANG_SETTING)?;
        set_default_lang(value.as_deref().and_then(Lang::from_setting));
        Ok(())
    }

    /// 指定各个组成部分，供测试和团队版替换策略使用。历史由后台线程写入。
    pub fn with_parts(
        store: Arc<Store>,
        secrets: Arc<Secrets>,
        registry: Arc<DriverRegistry>,
        policy: Arc<dyn Policy>,
    ) -> Self {
        let history = HistoryLog::start(store.clone());
        Self::with_history(store, secrets, registry, policy, history)
    }

    /// 同 `with_parts`，另外指定历史的写法（测试中用 `HistoryLog::inline` 写完立即可查）。
    pub fn with_history(
        store: Arc<Store>,
        secrets: Arc<Secrets>,
        registry: Arc<DriverRegistry>,
        policy: Arc<dyn Policy>,
        history: HistoryLog,
    ) -> Self {
        let (credentials, profiles) = (secrets.clone(), store.clone());
        Self::with_sources(store, secrets, registry, policy, history, credentials, profiles)
    }

    /// 同 `with_history`，另外指定凭据和连接配置的来源（审计版用）。
    pub fn with_sources(
        store: Arc<Store>,
        secrets: Arc<Secrets>,
        registry: Arc<DriverRegistry>,
        policy: Arc<dyn Policy>,
        history: HistoryLog,
        credentials: Arc<dyn CredentialSource>,
        profiles: Arc<dyn ProfileSource>,
    ) -> Self {
        let cache = Arc::new(MetadataCache::new());
        registry.set_credentials(credentials.clone());
        Self {
            sessions: SessionManager::new(policy, cache.clone(), history.clone()),
            metadata: MetadataService::new(registry.clone(), credentials.clone(), cache),
            exports: ExportManager::default(),
            tasks: TaskManager::default(),
            models: ModelStore::default(),
            migrations: MigrationRecords::default(),
            archives: Default::default(),
            data_diffs: Default::default(),
            history,
            store,
            secrets,
            registry,
            credentials,
            profiles,
        }
    }

    pub fn profiles(&self) -> Result<Vec<Profile>> {
        self.profiles.list()
    }

    pub fn profile(&self, id: &str) -> Result<Profile> {
        self.profiles.get(id)
    }

    /// 连接的密码：没有保存时为空。所有建连路径都从这里取。
    pub(crate) async fn password(&self, profile_id: &str) -> Result<String> {
        Ok(self.credentials.password(profile_id).await?.unwrap_or_default())
    }

    /// 在某个库中工作的连接配置（SQL Server 的表设计器、导入、比对、迁移等，M6b 设计文档第 6 节）：没给库名时就是连接配置本身。
    pub(crate) fn scoped_profile(&self, id: &str, catalog: Option<&str>) -> Result<Profile> {
        Ok(self.profile(id)?.in_catalog(catalog))
    }

    /// 新建连接配置；给出密码时一并保存。
    pub fn create_profile(&self, input: ProfileInput, password: Option<&str>) -> Result<Profile> {
        self.create_profile_with_ssh(input, password, None)
    }

    /// 同 `create_profile`，另外保存 SSH 密码或私钥口令。
    pub fn create_profile_with_ssh(
        &self,
        input: ProfileInput,
        password: Option<&str>,
        ssh_secret: Option<&str>,
    ) -> Result<Profile> {
        let p = self.store.create_profile(input)?;
        let saved = password
            .map_or(Ok(()), |pw| self.secrets.set(&p.id, pw))
            .and_then(|_| ssh_secret.map_or(Ok(()), |s| self.secrets.set_app(&ssh_secret_name(&p.id), s)));
        if let Err(e) = saved {
            // 密码存不进去时不留下半成品配置
            self.secrets.delete(&p.id)?;
            self.store.delete_profile(&p.id)?;
            return Err(e);
        }
        Ok(p)
    }

    /// 设置（`Some`）或清除（`None`）保存的 SSH 密码或私钥口令。
    pub async fn set_ssh_secret(&self, id: &str, secret: Option<&str>) -> Result<()> {
        self.store.profile(id)?;
        match secret {
            Some(s) => self.secrets.set_app(&ssh_secret_name(id), s)?,
            None => self.secrets.delete_app(&ssh_secret_name(id))?,
        }
        self.metadata.forget(id).await
    }

    /// 预览从其他工具导入的连接（不含密码）。
    pub fn preview_connection_import(&self, files: &[ImportFile]) -> Result<Vec<PreviewRow>> {
        let candidates = connimport::parse(files)?;
        Ok(connimport::preview(&candidates, &self.profile_names()?))
    }

    /// 导入预览里选中的连接（`indices` 是预览行的 `index`）。单个连接失败不影响其他的。
    pub fn import_connections(&self, files: &[ImportFile], indices: &[usize]) -> Result<ImportOutcome> {
        let candidates = connimport::parse(files)?;
        let names = connimport::unique_names(&candidates, &self.profile_names()?);
        let mut out = ImportOutcome { created: Vec::new(), failed: Vec::new() };
        for (i, (c, (name, _))) in candidates.into_iter().zip(names).enumerate() {
            if !indices.contains(&i) {
                continue;
            }
            if let Some(why) = c.skip {
                out.failed.push((name, why));
                continue;
            }
            let input = ProfileInput { name: name.clone(), ..c.input };
            let pw = c.password.as_deref().filter(|p| !p.is_empty());
            let ssh = c.ssh_secret.as_deref().filter(|p| !p.is_empty());
            match self.create_profile_with_ssh(input, pw, ssh) {
                Ok(p) => out.created.push(p),
                Err(e) => out.failed.push((name, e.to_msg())),
            }
        }
        Ok(out)
    }

    fn profile_names(&self) -> Result<Vec<String>> {
        Ok(self.store.list_profiles()?.into_iter().map(|p| p.input.name).collect())
    }

    /// 忘记记住的 SSH 主机指纹（服务器重装、换了密钥之后）。
    pub fn forget_ssh_host_key(&self, host: &str, port: u16) -> Result<()> {
        self.store.set_setting(&crate::tunnel::host_key_setting(host, port), None)
    }

    /// 把连接移进分组（`folder` 为空表示移出）。
    pub fn move_profiles(&self, ids: &[String], folder: Option<&str>) -> Result<()> {
        self.store.move_profiles(ids, folder)
    }

    /// 分组改名；新名字为空等于解散分组。
    pub fn rename_folder(&self, from: &str, to: &str) -> Result<()> {
        self.store.rename_folder(from, to)
    }

    /// 修改连接配置。已建立的元数据连接和缓存作废；已打开的编辑器会话不受影响。
    pub async fn update_profile(&self, id: &str, input: ProfileInput) -> Result<Profile> {
        let p = self.store.update_profile(id, input)?;
        self.metadata.forget(id).await?;
        Ok(p)
    }

    /// 设置（`Some`）或清除（`None`）保存的密码。
    pub async fn set_password(&self, id: &str, password: Option<&str>) -> Result<()> {
        self.store.profile(id)?;
        match password {
            Some(pw) => self.secrets.set(id, pw)?,
            None => self.secrets.delete(id)?,
        }
        self.metadata.forget(id).await
    }

    pub async fn delete_profile(&self, id: &str) -> Result<()> {
        self.store.profile(id)?;
        self.secrets.delete(id)?;
        self.secrets.delete_app(&ssh_secret_name(id))?;
        self.metadata.forget(id).await?;
        self.store.delete_profile(id)
    }

    /// 测试一个（可能尚未保存的）连接配置。
    pub async fn test_connection(&self, input: ProfileInput, password: &str) -> Result<ServerSummary> {
        self.test_connection_with_ssh(input, password, None, None).await
    }

    /// 同 `test_connection`，另外带上 SSH 密码或私钥口令。编辑已有连接、SSH 密码框留空时，
    /// `existing` 给出它的 id，用保存的 SSH 密码。
    pub async fn test_connection_with_ssh(
        &self,
        input: ProfileInput,
        password: &str,
        ssh_secret: Option<&str>,
        existing: Option<&str>,
    ) -> Result<ServerSummary> {
        let ssh_secret = self.ssh_secret_for(ssh_secret, existing).await?;
        let p = Profile { id: String::new(), input, variant: None, folder: None };
        self.registry.test_connection(&p, password.to_string(), ssh_secret).await
    }

    /// 对话框带来的 SSH 密码；留空时用已保存连接的。
    async fn ssh_secret_for(&self, given: Option<&str>, existing: Option<&str>) -> Result<Option<String>> {
        match (given.filter(|s| !s.is_empty()), existing) {
            (Some(s), _) => Ok(Some(s.to_string())),
            (None, Some(id)) => self.credentials.ssh_secret(id).await,
            (None, None) => Ok(None),
        }
    }

    /// 新建/编辑连接时"数据库"下拉的候选：用（可能尚未保存的）连接配置临时连一次列出。
    /// 编辑已有连接、密码框留空（表示沿用原密码）时，`existing` 给出它的 id，用保存的密码。
    pub async fn list_databases(
        &self,
        input: ProfileInput,
        password: &str,
        ssh_secret: Option<&str>,
        existing: Option<&str>,
    ) -> Result<Vec<String>> {
        let ssh_secret = self.ssh_secret_for(ssh_secret, existing).await?;
        let password = match existing {
            Some(id) if password.is_empty() => self.password(id).await?,
            _ => password.to_string(),
        };
        let p = Profile { id: String::new(), input, variant: None, folder: None };
        self.registry.list_databases(&p, password, ssh_secret).await
    }

    /// 连接可用的运维查询（M1c3）：按上次连接时识别出的变体选模板，没连接过时按驱动。不需要连接数据库。
    pub fn ops(&self, profile_id: &str) -> Result<&'static [OpsQuery]> {
        let p = self.profile(profile_id)?;
        let variant = p.variant.unwrap_or_else(|| Variant::base(p.input.driver));
        Ok(Dialect::new(variant).ops_queries())
    }

    /// 为编辑器标签页打开一个会话（独占一个连接）。
    pub async fn open_session(&self, profile_id: &str) -> Result<SessionInfo> {
        let p = self.profile(profile_id)?;
        let password = self.password(profile_id).await?;
        let (conn, dialect) = self.registry.connect(&p, password).await?;
        let id = self.sessions.open(&p, conn, dialect)?;
        // 读不到当前 schema 不影响使用，工具栏显示为未选择
        let _ = self.sessions.refresh_schema(id).await;
        self.sessions.info(id)
    }

    /// 连接断开后，经用户确认重新连接。
    pub async fn reconnect_session(&self, id: SessionId) -> Result<SessionInfo> {
        let info = self.sessions.info(id)?;
        let p = self.profile(&info.profile_id)?;
        let password = self.password(&p.id).await?;
        let (conn, dialect) = self.registry.connect(&p, password).await?;
        self.sessions.replace_connection(id, conn, dialect).await?;
        self.sessions.info(id)
    }
}

#[cfg(test)]
mod tests {
    use datluma_core::Error;
    use datluma_dialect::Variant;

    use super::*;
    use crate::fake::{FakeDriver, Log};
    use crate::profile::tests::input;
    use crate::secret::SecretBackend;
    use crate::session::SessionEvent;

    fn service() -> (Service, Log) {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
        secrets.init_vault("master").unwrap();
        let log: Log = Arc::default();
        let registry = Arc::new(DriverRegistry::with_drivers(
            store.clone(),
            vec![Box::new(FakeDriver { log: log.clone() })],
        ));
        (Service::with_parts(store, secrets, registry, Arc::new(DefaultPolicy)), log)
    }

    #[tokio::test]
    async fn profile_lifecycle_keeps_password_with_profile() {
        let (s, _) = service();
        let p = s.create_profile(input("pg"), Some("secret")).unwrap();
        assert_eq!(s.secrets.get(&p.id).unwrap().as_deref(), Some("secret"));
        assert_eq!(s.profiles().unwrap().len(), 1);
        s.set_password(&p.id, Some("new")).await.unwrap();
        assert_eq!(s.secrets.get(&p.id).unwrap().as_deref(), Some("new"));
        s.set_password(&p.id, None).await.unwrap();
        assert_eq!(s.secrets.get(&p.id).unwrap(), None);
        s.delete_profile(&p.id).await.unwrap();
        assert!(matches!(s.profile(&p.id), Err(Error::NotFound { .. })));
        assert!(matches!(s.set_password(&p.id, Some("x")).await, Err(Error::NotFound { .. })));
    }

    #[tokio::test]
    async fn locked_vault_keeps_no_half_created_profile() {
        let (s, _) = service();
        s.secrets.lock().unwrap();
        assert!(matches!(s.create_profile(input("pg"), Some("pw")), Err(Error::Locked)));
        assert!(s.profiles().unwrap().is_empty());
        // 不保存密码时可以创建
        s.create_profile(input("pg"), None).unwrap();
    }

    struct FixedCredential;

    #[async_trait::async_trait]
    impl CredentialSource for FixedCredential {
        async fn password(&self, _: &str) -> Result<Option<String>> {
            Ok(Some("pw".into()))
        }
    }

    #[tokio::test]
    async fn sessions_use_the_configured_credential_source() {
        let store = Arc::new(Store::open_in_memory().unwrap());
        let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
        let log: Log = Arc::default();
        let registry =
            Arc::new(DriverRegistry::with_drivers(store.clone(), vec![Box::new(FakeDriver { log })]));
        let s = Service::with_sources(
            store.clone(),
            secrets,
            registry,
            Arc::new(DefaultPolicy),
            HistoryLog::off(),
            Arc::new(FixedCredential),
            store.clone(),
        );
        // 密码库没有初始化，也没有存密码；假驱动只接受 pw
        let p = s.store.create_profile(input("pg")).unwrap();
        s.open_session(&p.id).await.unwrap();
    }

    #[tokio::test]
    async fn test_connection_and_session_round_trip() {
        let (s, log) = service();
        let summary = s.test_connection(input("pg"), "pw").await.unwrap();
        assert_eq!((summary.variant, summary.version_code), (Variant::Postgres, Some(170000)));
        assert!(matches!(s.test_connection(input("pg"), "wrong").await, Err(Error::Auth { .. })));

        let p = s.create_profile(input("pg"), Some("pw")).unwrap();
        assert_eq!(p.variant, None);
        let info = s.open_session(&p.id).await.unwrap();
        assert_eq!(
            s.store.profile(&p.id).unwrap().variant,
            Some(Variant::Postgres),
            "连接时记下识别出的变体"
        );
        assert_eq!((info.profile_id.as_str(), info.autocommit), (p.id.as_str(), true));
        s.sessions.execute(info.id, "ROWS 1", false).await.unwrap();
        let mut last = None;
        while let Some(ev) = s.sessions.next(info.id, 10).await.unwrap() {
            last = Some(ev);
        }
        assert_eq!(last, Some(SessionEvent::Done));
        let reconnected = s.reconnect_session(info.id).await.unwrap();
        assert!(!reconnected.broken);
        s.sessions.close(info.id, false).await.unwrap();
        let log = log.lock().unwrap();
        assert_eq!(
            log.iter().filter(|l| *l == "connect").count(),
            3,
            "测试连接、会话、重连各一次（密码错误的那次没连上）：{log:?}"
        );
    }
}
