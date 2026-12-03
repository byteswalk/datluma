//! SSH 隧道：数据库在跳板机后面时，先连 SSH，再经 direct-tcpip 通道转发到数据库。
//!
//! 每个隧道在本机 `127.0.0.1` 上监听一个随机端口，驱动连这个端口即可，所以各驱动（含 Oracle 原生客户端、
//! JDBC 桥接）都不用改。同样的 SSH 配置和目标地址共用一条 SSH 会话；会话断了下次连接时重建，
//! 闲置一段时间（没有转发中的连接）后关闭。
//!
//! 主机指纹按首次信任处理：第一次连上时记下指纹（设置项 `ssh.host_key.<主机>:<端口>`），以后不一致就拒绝连接。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

use datluma_core::{Error, Result, msg};
use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate};
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

use crate::store::Store;

/// 连接选项里 SSH 相关的键，交给驱动前要去掉。
pub const OPTION_KEYS: [&str; 6] = ["ssh", "ssh_host", "ssh_port", "ssh_user", "ssh_auth", "ssh_key"];

/// 没有转发中的连接、闲置超过这个时长的隧道会被关闭。
const IDLE_CLOSE: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, PartialEq, Eq, Hash)]
pub enum SshAuth {
    Password(String),
    /// 私钥文件，可带口令。
    Key {
        path: PathBuf,
        passphrase: Option<String>,
    },
}

/// 一个 SSH 隧道的配置：跳板机和数据库地址。
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub auth: SshAuth,
}

impl std::fmt::Debug for SshConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let auth = match &self.auth {
            SshAuth::Password(_) => "password".to_string(),
            SshAuth::Key { path, .. } => format!("key {}", path.display()),
        };
        write!(f, "{}@{}:{} ({auth})", self.user, self.host, self.port)
    }
}

impl SshConfig {
    /// 从连接选项读出 SSH 配置；没开 SSH 时为 None。`secret` 是 SSH 密码或私钥口令。
    /// `local_files` 为假（页面和服务不在同一台机器）时不允许用私钥文件：路径指的是服务端机器上的文件。
    pub fn from_options(
        options: &std::collections::BTreeMap<String, String>,
        secret: Option<String>,
        local_files: bool,
    ) -> Result<Option<SshConfig>> {
        let get = |k: &str| options.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
        if !get("ssh").is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
            return Ok(None);
        }
        let host = get("ssh_host").ok_or_else(|| Error::invalid(msg!("ssh.host_required")))?.to_string();
        let port = match get("ssh_port") {
            None => 22,
            Some(v) => v
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| Error::invalid(msg!("ssh.bad_port", value = v)))?,
        };
        let user = get("ssh_user").ok_or_else(|| Error::invalid(msg!("ssh.user_required")))?.to_string();
        let auth = match get("ssh_auth").unwrap_or("password") {
            "password" => SshAuth::Password(secret.unwrap_or_default()),
            "key" => {
                if !local_files {
                    return Err(Error::invalid(msg!("ssh.key_desktop_only")));
                }
                let path = get("ssh_key").ok_or_else(|| Error::invalid(msg!("ssh.key_required")))?;
                SshAuth::Key { path: PathBuf::from(path), passphrase: secret.filter(|s| !s.is_empty()) }
            }
            other => return Err(Error::invalid(msg!("ssh.bad_auth", value = other))),
        };
        Ok(Some(SshConfig { host, port, user, auth }))
    }

    fn host_key_setting(&self) -> String {
        host_key_setting(&self.host, self.port)
    }
}

/// 记住的主机指纹所在的设置项。
pub fn host_key_setting(host: &str, port: u16) -> String {
    format!("ssh.host_key.{}:{port}", host.trim().to_ascii_lowercase())
}

/// 打开的隧道：本机监听地址和 SSH 服务器的指纹。
#[derive(Debug, Clone)]
pub struct Opened {
    pub local: SocketAddr,
    pub fingerprint: String,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    ssh: SshConfig,
    target: (String, u16),
}

struct Tunnel {
    handle: Arc<Handle<Client>>,
    local: SocketAddr,
    fingerprint: String,
    accept: JoinHandle<()>,
    active: Arc<AtomicUsize>,
    last_used: Arc<StdMutex<Instant>>,
}

impl Tunnel {
    fn alive(&self) -> bool {
        !self.handle.is_closed() && !self.accept.is_finished()
    }

    fn idle_for(&self) -> Duration {
        if self.active.load(Ordering::Relaxed) > 0 {
            return Duration::ZERO;
        }
        self.last_used.lock().map(|t| t.elapsed()).unwrap_or_default()
    }

    fn close(&self) {
        self.accept.abort();
        let handle = self.handle.clone();
        tokio::spawn(async move {
            let _ = handle.disconnect(russh::Disconnect::ByApplication, "", "").await;
        });
    }
}

/// 隧道表，由驱动注册表持有。
pub struct Tunnels {
    store: Arc<Store>,
    map: Mutex<HashMap<Key, Tunnel>>,
}

impl Tunnels {
    pub fn new(store: Arc<Store>) -> Self {
        Self { store, map: Mutex::new(HashMap::new()) }
    }

    /// 取（必要时建立）到 `target` 的隧道。
    pub async fn open(&self, ssh: &SshConfig, target: (&str, u16), timeout: Duration) -> Result<Opened> {
        let key = Key { ssh: ssh.clone(), target: (target.0.to_string(), target.1) };
        let mut map = self.map.lock().await;
        // 顺便关掉闲置太久的
        map.retain(|k, t| {
            let keep = k == &key || (t.alive() && t.idle_for() < IDLE_CLOSE);
            if !keep {
                t.close();
            }
            keep
        });
        if let Some(t) = map.get(&key) {
            if t.alive() {
                if let Ok(mut last) = t.last_used.lock() {
                    *last = Instant::now();
                }
                return Ok(Opened { local: t.local, fingerprint: t.fingerprint.clone() });
            }
            if let Some(t) = map.remove(&key) {
                t.close();
            }
        }
        let tunnel =
            tokio::time::timeout(timeout, self.start(ssh, key.target.clone())).await.map_err(|_| {
                Error::connect(msg!("ssh.timeout", host = &ssh.host, seconds = timeout.as_secs()))
            })??;
        let opened = Opened { local: tunnel.local, fingerprint: tunnel.fingerprint.clone() };
        map.insert(key, tunnel);
        Ok(opened)
    }

    async fn start(&self, ssh: &SshConfig, target: (String, u16)) -> Result<Tunnel> {
        let expected = self.store.setting(&ssh.host_key_setting())?;
        let seen = Arc::new(StdMutex::new(None));
        let client = Client { expected: expected.clone(), seen: seen.clone() };
        let config = Arc::new(client::Config {
            keepalive_interval: Some(Duration::from_secs(30)),
            keepalive_max: 3,
            nodelay: true,
            ..Default::default()
        });
        let connected = client::connect(config, (ssh.host.as_str(), ssh.port), client).await;
        let fingerprint = seen.lock().ok().and_then(|s| s.clone());
        let mut handle = match connected {
            Ok(h) => h,
            Err(e) => {
                // 指纹不符时 russh 只报“未知密钥”，这里换成说清楚的提示
                if let (Some(want), Some(got)) = (&expected, &fingerprint)
                    && want != got
                {
                    return Err(Error::connect(msg!(
                        "ssh.host_key_changed",
                        host = &ssh.host,
                        expected = want,
                        actual = got
                    )));
                }
                return Err(Error::connect(msg!("ssh.connect_failed", host = &ssh.host, error = e)));
            }
        };
        let fingerprint = fingerprint.unwrap_or_default();
        let ok = match &ssh.auth {
            SshAuth::Password(pw) => handle.authenticate_password(&ssh.user, pw).await,
            SshAuth::Key { path, passphrase } => {
                let key = russh::keys::load_secret_key(path, passphrase.as_deref()).map_err(|e| {
                    Error::invalid(msg!("ssh.key_load_failed", path = path.display(), error = e))
                })?;
                let hash = handle.best_supported_rsa_hash().await.ok().flatten().flatten();
                handle
                    .authenticate_publickey(&ssh.user, PrivateKeyWithHashAlg::new(Arc::new(key), hash))
                    .await
            }
        }
        .map_err(|e| Error::connect(msg!("ssh.connect_failed", host = &ssh.host, error = e)))?;
        if !ok.success() {
            return Err(Error::connect(msg!("ssh.auth_failed", user = &ssh.user, host = &ssh.host)));
        }
        // 认证通过后才记住指纹：首次信任
        if expected.is_none() {
            self.store.set_setting(&ssh.host_key_setting(), Some(&fingerprint))?;
        }
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| Error::connect(msg!("ssh.listen_failed", error = e)))?;
        let local =
            listener.local_addr().map_err(|e| Error::connect(msg!("ssh.listen_failed", error = e)))?;
        let handle = Arc::new(handle);
        let active = Arc::new(AtomicUsize::new(0));
        let last_used = Arc::new(StdMutex::new(Instant::now()));
        let accept =
            tokio::spawn(accept_loop(listener, handle.clone(), target, active.clone(), last_used.clone()));
        tracing::info!("SSH 隧道已建立：{}@{}:{} → {local}", ssh.user, ssh.host, ssh.port);
        Ok(Tunnel { handle, local, fingerprint, accept, active, last_used })
    }
}

async fn accept_loop(
    listener: TcpListener,
    handle: Arc<Handle<Client>>,
    target: (String, u16),
    active: Arc<AtomicUsize>,
    last_used: Arc<StdMutex<Instant>>,
) {
    loop {
        let (mut socket, peer) = match listener.accept().await {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("SSH 隧道接受连接失败：{e}");
                continue;
            }
        };
        if handle.is_closed() {
            return;
        }
        let _ = socket.set_nodelay(true);
        let (handle, target, active, last_used) =
            (handle.clone(), target.clone(), active.clone(), last_used.clone());
        tokio::spawn(async move {
            active.fetch_add(1, Ordering::Relaxed);
            let channel = handle
                .channel_open_direct_tcpip(
                    target.0.clone(),
                    target.1.into(),
                    peer.ip().to_string(),
                    peer.port().into(),
                )
                .await;
            match channel {
                Ok(channel) => {
                    let mut stream = channel.into_stream();
                    if let Err(e) = tokio::io::copy_bidirectional(&mut socket, &mut stream).await {
                        tracing::debug!("SSH 隧道转发结束：{e}");
                    }
                }
                Err(e) => tracing::warn!("SSH 服务器拒绝转发到 {}:{}：{e}", target.0, target.1),
            }
            active.fetch_sub(1, Ordering::Relaxed);
            if let Ok(mut last) = last_used.lock() {
                *last = Instant::now();
            }
        });
    }
}

struct Client {
    /// 记住的指纹；为 None 表示第一次连这台机器。
    expected: Option<String>,
    /// 这次看到的指纹，供连接失败时说明原因。
    seen: Arc<StdMutex<Option<String>>>,
}

impl client::Handler for Client {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let fp = match key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key.fingerprint(HashAlg::Sha256).to_string(),
            // 不支持主机证书
            PublicKeyOrCertificate::Certificate(_) => return Ok(false),
        };
        let ok = self.expected.as_deref().is_none_or(|want| want == fp);
        if let Ok(mut seen) = self.seen.lock() {
            *seen = Some(fp);
        }
        Ok(ok)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn opts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn reads_ssh_options() {
        assert!(SshConfig::from_options(&opts(&[]), None, true).unwrap().is_none());
        assert!(
            SshConfig::from_options(&opts(&[("ssh", "0"), ("ssh_host", "h")]), None, true).unwrap().is_none()
        );
        let c = SshConfig::from_options(
            &opts(&[("ssh", "1"), ("ssh_host", " jump "), ("ssh_user", "ops")]),
            Some("pw".into()),
            false,
        )
        .unwrap()
        .unwrap();
        assert_eq!((c.host.as_str(), c.port, c.user.as_str()), ("jump", 22, "ops"));
        assert!(c.auth == SshAuth::Password("pw".into()));
        let c = SshConfig::from_options(
            &opts(&[
                ("ssh", "1"),
                ("ssh_host", "j"),
                ("ssh_port", "2222"),
                ("ssh_user", "u"),
                ("ssh_auth", "key"),
                ("ssh_key", "/k"),
            ]),
            Some(String::new()),
            true,
        )
        .unwrap()
        .unwrap();
        assert_eq!(c.port, 2222);
        assert!(c.auth == SshAuth::Key { path: PathBuf::from("/k"), passphrase: None });
    }

    #[test]
    fn rejects_bad_ssh_options() {
        let err =
            |pairs: &[(&str, &str)], local| SshConfig::from_options(&opts(pairs), None, local).unwrap_err();
        assert!(matches!(err(&[("ssh", "1"), ("ssh_user", "u")], true), Error::Invalid { .. }));
        assert!(matches!(err(&[("ssh", "1"), ("ssh_host", "h")], true), Error::Invalid { .. }));
        assert!(matches!(
            err(&[("ssh", "1"), ("ssh_host", "h"), ("ssh_user", "u"), ("ssh_port", "0")], true),
            Error::Invalid { .. }
        ));
        // 浏览器版不能用私钥文件
        let key =
            [("ssh", "1"), ("ssh_host", "h"), ("ssh_user", "u"), ("ssh_auth", "key"), ("ssh_key", "/k")];
        assert!(matches!(err(&key, false), Error::Invalid { .. }));
        assert!(matches!(
            err(&[("ssh", "1"), ("ssh_host", "h"), ("ssh_user", "u"), ("ssh_auth", "agent")], true),
            Error::Invalid { .. }
        ));
    }

    #[test]
    fn host_key_setting_is_normalized() {
        assert_eq!(host_key_setting(" Jump.Example ", 22), "ssh.host_key.jump.example:22");
    }
}
