//! 经 SOCKS5 或 HTTP CONNECT 代理连接数据库。
//!
//! 和 SSH 隧道一样，在本机 `127.0.0.1` 上监听一个随机端口，每个进来的连接都经代理连到数据库，
//! 所以各驱动都不用改。代理没有常驻会话，同样的代理和目标地址共用一个监听端口。

use std::collections::HashMap;
use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine;
use datluma_core::{Error, Result, msg};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

/// 连接选项里代理相关的键，交给驱动前要去掉。
pub const OPTION_KEYS: [&str; 4] = ["proxy", "proxy_host", "proxy_port", "proxy_user"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProxyKind {
    Socks5,
    Http,
}

#[derive(Clone, PartialEq, Eq, Hash)]
pub struct ProxyConfig {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    /// 用户名和密码；不填用户名就不认证。
    pub user: Option<String>,
    pub password: String,
}

impl std::fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let user = self.user.as_deref().map(|u| format!("{u}@")).unwrap_or_default();
        write!(f, "{:?} {user}{}:{}", self.kind, self.host, self.port)
    }
}

trait Io: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Io for T {}

impl ProxyConfig {
    /// 从连接选项读出代理配置；没开代理时为 None。`secret` 是代理密码。
    pub fn from_options(
        options: &std::collections::BTreeMap<String, String>,
        secret: Option<String>,
    ) -> Result<Option<ProxyConfig>> {
        let get = |k: &str| options.get(k).map(|v| v.trim()).filter(|v| !v.is_empty());
        let kind = match get("proxy") {
            None | Some("none") => return Ok(None),
            Some(k) if k.eq_ignore_ascii_case("socks5") => ProxyKind::Socks5,
            Some(k) if k.eq_ignore_ascii_case("http") => ProxyKind::Http,
            Some(other) => return Err(Error::invalid(msg!("proxy.bad_kind", value = other))),
        };
        let host = get("proxy_host").ok_or_else(|| Error::invalid(msg!("proxy.host_required")))?.to_string();
        let port = match get("proxy_port") {
            None if kind == ProxyKind::Socks5 => 1080,
            None => 8080,
            Some(v) => v
                .parse::<u16>()
                .ok()
                .filter(|p| *p != 0)
                .ok_or_else(|| Error::invalid(msg!("proxy.bad_port", value = v)))?,
        };
        let user = get("proxy_user").map(str::to_string);
        Ok(Some(ProxyConfig { kind, host, port, user, password: secret.unwrap_or_default() }))
    }

    /// 经代理连到 `target`。
    async fn connect(&self, target: (&str, u16)) -> Result<Box<dyn Io>> {
        let fail = |e: &dyn std::fmt::Display| {
            Error::connect(msg!("proxy.connect_failed", host = &self.host, error = e.to_string()))
        };
        let socket = TcpStream::connect((self.host.as_str(), self.port)).await.map_err(|e| fail(&e))?;
        let _ = socket.set_nodelay(true);
        match self.kind {
            ProxyKind::Socks5 => {
                use tokio_socks::Error as SocksError;
                use tokio_socks::tcp::Socks5Stream;
                let stream = match &self.user {
                    Some(user) => {
                        Socks5Stream::connect_with_password_and_socket(socket, target, user, &self.password)
                            .await
                    }
                    None => Socks5Stream::connect_with_socket(socket, target).await,
                };
                match stream {
                    Ok(s) => Ok(Box::new(s)),
                    Err(SocksError::PasswordAuthFailure(_) | SocksError::NoAcceptableAuthMethods) => {
                        Err(Error::connect(msg!("proxy.auth_failed", host = &self.host)))
                    }
                    Err(e) => Err(Error::connect(msg!(
                        "proxy.refused",
                        host = &self.host,
                        target = format!("{}:{}", target.0, target.1),
                        reason = e.to_string()
                    ))),
                }
            }
            ProxyKind::Http => {
                let mut socket = socket;
                self.http_connect(&mut socket, target).await?;
                Ok(Box::new(socket))
            }
        }
    }

    /// 发 `CONNECT`，读到响应头结束，状态码 200 才算通。
    async fn http_connect(&self, socket: &mut TcpStream, target: (&str, u16)) -> Result<()> {
        let addr = if target.0.contains(':') {
            format!("[{}]:{}", target.0, target.1)
        } else {
            format!("{}:{}", target.0, target.1)
        };
        let mut req = format!("CONNECT {addr} HTTP/1.1\r\nHost: {addr}\r\n");
        if let Some(user) = &self.user {
            let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{}", self.password));
            req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
        }
        req.push_str("\r\n");
        let fail = |e: std::io::Error| {
            Error::connect(msg!("proxy.connect_failed", host = &self.host, error = e.to_string()))
        };
        socket.write_all(req.as_bytes()).await.map_err(fail)?;
        // 逐字节读到空行为止，不多读：后面的字节属于数据库协议
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            if head.len() > 16 * 1024 {
                break;
            }
            let b = socket.read_u8().await.map_err(fail)?;
            head.push(b);
        }
        let head = String::from_utf8_lossy(&head);
        let status_line = head.lines().next().unwrap_or_default().trim().to_string();
        let code = status_line.split_whitespace().nth(1).unwrap_or_default();
        match code {
            "200" => Ok(()),
            // 按规范是 407；tinyproxy 等回 401
            "401" | "407" => Err(Error::connect(msg!("proxy.auth_failed", host = &self.host))),
            _ => Err(Error::connect(msg!(
                "proxy.refused",
                host = &self.host,
                target = addr,
                reason = status_line
            ))),
        }
    }
}

/// 代理配置和目标地址。
type ForwardKey = (ProxyConfig, (String, u16));

struct Forwarder {
    local: SocketAddr,
    accept: JoinHandle<()>,
}

/// 代理转发表，由驱动注册表持有。
#[derive(Default)]
pub struct Forwarders {
    map: Mutex<HashMap<ForwardKey, Forwarder>>,
}

impl Forwarders {
    /// 取（必要时建立）经代理到 `target` 的本机端口。新建时先试连一次，让代理的错误在这里报出来，
    /// 而不是变成驱动看到的“连接被重置”。
    pub async fn open(
        &self,
        proxy: &ProxyConfig,
        target: (&str, u16),
        timeout: Duration,
    ) -> Result<SocketAddr> {
        let key = (proxy.clone(), (target.0.to_string(), target.1));
        let mut map = self.map.lock().await;
        if let Some(f) = map.get(&key) {
            if !f.accept.is_finished() {
                return Ok(f.local);
            }
            map.remove(&key);
        }
        tokio::time::timeout(timeout, proxy.connect(target)).await.map_err(|_| {
            Error::connect(msg!("proxy.timeout", host = &proxy.host, seconds = timeout.as_secs()))
        })??;
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| Error::connect(msg!("ssh.listen_failed", error = e)))?;
        let local =
            listener.local_addr().map_err(|e| Error::connect(msg!("ssh.listen_failed", error = e)))?;
        let accept = tokio::spawn(accept_loop(listener, proxy.clone(), key.1.clone()));
        tracing::info!("代理转发已建立：{proxy:?} → {}:{}，本机 {local}", target.0, target.1);
        map.insert(key, Forwarder { local, accept });
        Ok(local)
    }
}

async fn accept_loop(listener: TcpListener, proxy: ProxyConfig, target: (String, u16)) {
    loop {
        let mut socket = match listener.accept().await {
            Ok((s, _)) => s,
            Err(e) => {
                tracing::warn!("代理转发接受连接失败：{e}");
                continue;
            }
        };
        let _ = socket.set_nodelay(true);
        let (proxy, target) = (proxy.clone(), target.clone());
        tokio::spawn(async move {
            match proxy.connect((&target.0, target.1)).await {
                Ok(mut remote) => {
                    if let Err(e) = tokio::io::copy_bidirectional(&mut socket, &mut remote).await {
                        tracing::debug!("代理转发结束：{e}");
                    }
                }
                Err(e) => tracing::warn!("经代理连接 {}:{} 失败：{e:?}", target.0, target.1),
            }
        });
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
    fn reads_proxy_options() {
        assert!(ProxyConfig::from_options(&opts(&[]), None).unwrap().is_none());
        assert!(ProxyConfig::from_options(&opts(&[("proxy", "none")]), None).unwrap().is_none());
        let c = ProxyConfig::from_options(&opts(&[("proxy", "socks5"), ("proxy_host", " p ")]), None)
            .unwrap()
            .unwrap();
        assert_eq!(
            (c.kind, c.host.as_str(), c.port, c.user.as_deref()),
            (ProxyKind::Socks5, "p", 1080, None)
        );
        let c = ProxyConfig::from_options(
            &opts(&[("proxy", "HTTP"), ("proxy_host", "p"), ("proxy_port", "3128"), ("proxy_user", "u")]),
            Some("pw".into()),
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            (c.kind, c.port, c.user.as_deref(), c.password.as_str()),
            (ProxyKind::Http, 3128, Some("u"), "pw")
        );
        assert!(!format!("{c:?}").contains("pw"));
        for bad in [
            opts(&[("proxy", "socks4"), ("proxy_host", "p")]),
            opts(&[("proxy", "socks5")]),
            opts(&[("proxy", "http"), ("proxy_host", "p"), ("proxy_port", "0")]),
        ] {
            assert!(matches!(ProxyConfig::from_options(&bad, None), Err(Error::Invalid { .. })));
        }
    }

    /// 本机起一个只认 CONNECT 的假代理，后面接一个回显服务，检查转发和认证。
    #[tokio::test]
    async fn http_connect_forwards_and_checks_auth() {
        let echo = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let (mut s, _) = echo.accept().await.unwrap();
                tokio::spawn(async move {
                    let (mut r, mut w) = s.split();
                    let _ = tokio::io::copy(&mut r, &mut w).await;
                });
            }
        });
        let proxy = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_port = proxy.local_addr().unwrap().port();
        let want = format!("Basic {}", base64::engine::general_purpose::STANDARD.encode("u:pw"));
        tokio::spawn(async move {
            loop {
                let (mut s, _) = proxy.accept().await.unwrap();
                let want = want.clone();
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        head.push(s.read_u8().await.unwrap());
                    }
                    let head = String::from_utf8(head).unwrap();
                    if !head.contains(&want) {
                        s.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n").await.unwrap();
                        return;
                    }
                    let target = head.split_whitespace().nth(1).unwrap().to_string();
                    let mut up = TcpStream::connect(target).await.unwrap();
                    s.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n").await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
                });
            }
        });
        let cfg = |pw: &str| ProxyConfig {
            kind: ProxyKind::Http,
            host: "127.0.0.1".into(),
            port: proxy_port,
            user: Some("u".into()),
            password: pw.into(),
        };
        let f = Forwarders::default();
        let err = f.open(&cfg("bad"), ("127.0.0.1", echo_port), Duration::from_secs(5)).await.unwrap_err();
        assert!(format!("{err:?}").contains("proxy.auth_failed"), "{err:?}");
        let local = f.open(&cfg("pw"), ("127.0.0.1", echo_port), Duration::from_secs(5)).await.unwrap();
        let again = f.open(&cfg("pw"), ("127.0.0.1", echo_port), Duration::from_secs(5)).await.unwrap();
        assert_eq!(local, again);
        let mut c = TcpStream::connect(local).await.unwrap();
        c.write_all(b"ping").await.unwrap();
        let mut buf = [0u8; 4];
        c.read_exact(&mut buf).await.unwrap();
        assert_eq!(&buf, b"ping");
    }
}
