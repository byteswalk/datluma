//! SSH 隧道和代理的实库测试。设置下列环境变量时运行，否则直接通过：
//! - `DATLUMA_TEST_SSH`：跳板机，`用户@主机[:端口]`；
//! - `DATLUMA_TEST_SSH_KEY`：私钥文件（无口令）；
//! - `DATLUMA_TEST_SOCKS5`：SOCKS5 代理 `主机:端口`（不认证，如本机 `ssh -D`）；
//! - `DATLUMA_TEST_HTTP_PROXY`：HTTP 代理 `用户:密码@主机:端口`；
//! - `DATLUMA_TEST_PG_URL` / `DATLUMA_TEST_DM_URL`：数据库连接串。经隧道连接时数据库地址换成 `127.0.0.1`
//!   （从跳板机或代理看），端口不变，所以库要和 SSH 服务器、代理在同一台机器上。

use std::collections::BTreeMap;
use std::sync::Arc;

use datluma_core::Error;
use datluma_driver::ConnectParams;
use datluma_service::{
    DefaultPolicy, DriverRegistry, Environment, ProfileInput, SecretBackend, Secrets, Service, Store,
};

struct Jump {
    host: String,
    port: u16,
    user: String,
    key: String,
}

fn jump() -> Option<Jump> {
    let spec = std::env::var("DATLUMA_TEST_SSH").ok()?;
    let key = std::env::var("DATLUMA_TEST_SSH_KEY").ok()?;
    let (user, addr) = spec.split_once('@')?;
    let (host, port) = match addr.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().ok()?),
        None => (addr.to_string(), 22),
    };
    Some(Jump { host, port, user: user.to_string(), key })
}

fn service(dir: &std::path::Path) -> (Arc<Service>, Arc<Store>) {
    let store = Arc::new(Store::open(dir).unwrap());
    let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
    secrets.init_vault("测试主密码").unwrap();
    let registry = Arc::new(DriverRegistry::new(store.clone()));
    registry.allow_local_files(true);
    (Arc::new(Service::with_parts(store.clone(), secrets, registry, Arc::new(DefaultPolicy))), store)
}

fn input(j: &Jump, url: &str, user: &str) -> (ProfileInput, String) {
    let (driver, p) = ConnectParams::from_url(url).unwrap();
    let mut options: BTreeMap<String, String> = p.options.clone();
    for (k, v) in [
        ("ssh", "1".to_string()),
        ("ssh_host", j.host.clone()),
        ("ssh_port", j.port.to_string()),
        ("ssh_user", user.to_string()),
        ("ssh_auth", "key".to_string()),
        ("ssh_key", j.key.clone()),
    ] {
        options.insert(k.into(), v);
    }
    let input = ProfileInput {
        name: format!("ssh-{driver:?}"),
        driver,
        host: "127.0.0.1".into(),
        port: p.port,
        user: p.user.clone(),
        database: p.database.clone(),
        options,
        environment: Environment::Test,
        color: None,
        connect_timeout_secs: 20,
        product: None,
    };
    (input, p.password)
}

async fn through_tunnel(env: &str) {
    let (Some(j), Ok(url)) = (jump(), std::env::var(env)) else { return };
    let dir = tempfile::tempdir().unwrap();
    let (svc, _store) = service(dir.path());
    let (input, password) = input(&j, &url, &j.user);

    // 测试连接：经隧道连上，返回 SSH 服务器指纹
    let summary = svc.test_connection(input.clone(), &password).await.unwrap();
    let fp = summary.ssh_fingerprint.clone().expect("走隧道时应返回指纹");
    assert!(fp.starts_with("SHA256:"), "{fp}");
    eprintln!("{env} 经 SSH：{} {}，指纹 {fp}", summary.product, summary.version);

    // 保存后开两个会话：共用同一条隧道
    let p = svc.create_profile(input, Some(&password)).unwrap();
    let a = svc.open_session(&p.id).await.unwrap();
    let b = svc.open_session(&p.id).await.unwrap();
    assert_ne!(a.id, b.id);
    svc.sessions.close(a.id, false).await.unwrap();
    svc.sessions.close(b.id, false).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_through_ssh() {
    through_tunnel("DATLUMA_TEST_PG_URL").await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dameng_through_ssh() {
    through_tunnel("DATLUMA_TEST_DM_URL").await;
}

/// 记住的指纹和服务器的不一致时拒绝连接，并说明两边的指纹；忘记指纹后能重新连上。
#[tokio::test(flavor = "multi_thread")]
async fn changed_host_key_is_refused() {
    let (Some(j), Ok(url)) = (jump(), std::env::var("DATLUMA_TEST_PG_URL")) else { return };
    let dir = tempfile::tempdir().unwrap();
    let (svc, store) = service(dir.path());
    let (input, password) = input(&j, &url, &j.user);
    let key = format!("ssh.host_key.{}:{}", j.host.to_ascii_lowercase(), j.port);
    store.set_setting(&key, Some("SHA256:not-the-real-key")).unwrap();
    let err = svc.test_connection(input.clone(), &password).await.unwrap_err();
    let text = err.to_msg().current();
    assert!(matches!(err, Error::Connect { .. }), "{err:?}");
    assert!(text.contains("SHA256:not-the-real-key") && text.contains("指纹"), "{text}");
    svc.forget_ssh_host_key(&j.host, j.port).unwrap();
    assert!(svc.test_connection(input, &password).await.is_ok());
    assert!(store.setting(&key).unwrap().is_some_and(|v| v.starts_with("SHA256:")));
}

/// 用户名不对：SSH 认证失败，说清是哪台机器、哪个用户。
#[tokio::test(flavor = "multi_thread")]
async fn wrong_ssh_user_fails_auth() {
    let (Some(j), Ok(url)) = (jump(), std::env::var("DATLUMA_TEST_PG_URL")) else { return };
    let dir = tempfile::tempdir().unwrap();
    let (svc, _) = service(dir.path());
    let (input, password) = input(&j, &url, "datluma_no_such_user");
    let err = svc.test_connection(input, &password).await.unwrap_err();
    let text = err.to_msg().current();
    assert!(text.contains("datluma_no_such_user") && text.contains(&j.host), "{text}");
}

/// 经代理连接：`proxy` 是 (类型, 主机, 端口, 用户, 密码)。
fn proxied(url: &str, proxy: (&str, &str, &str, Option<&str>)) -> (ProfileInput, String) {
    let (driver, p) = ConnectParams::from_url(url).unwrap();
    let mut options: BTreeMap<String, String> = p.options.clone();
    options.insert("proxy".into(), proxy.0.into());
    options.insert("proxy_host".into(), proxy.1.into());
    options.insert("proxy_port".into(), proxy.2.into());
    if let Some(u) = proxy.3 {
        options.insert("proxy_user".into(), u.into());
    }
    let input = ProfileInput {
        name: format!("proxy-{driver:?}"),
        driver,
        host: "127.0.0.1".into(),
        port: p.port,
        user: p.user.clone(),
        database: p.database.clone(),
        options,
        environment: Environment::Test,
        color: None,
        connect_timeout_secs: 20,
        product: None,
    };
    (input, p.password)
}

/// `用户:密码@主机:端口` → (用户, 密码, 主机, 端口)
fn http_proxy() -> Option<(String, String, String, String)> {
    let spec = std::env::var("DATLUMA_TEST_HTTP_PROXY").ok()?;
    let (cred, addr) = spec.rsplit_once('@')?;
    let (user, pw) = cred.split_once(':')?;
    let (host, port) = addr.rsplit_once(':')?;
    Some((user.into(), pw.into(), host.into(), port.into()))
}

async fn through_proxy(env: &str, socks: bool) {
    let Ok(url) = std::env::var(env) else { return };
    let dir = tempfile::tempdir().unwrap();
    let (svc, _) = service(dir.path());
    let (input, password, secret) = if socks {
        let Ok(addr) = std::env::var("DATLUMA_TEST_SOCKS5") else { return };
        let (host, port) = addr.rsplit_once(':').unwrap();
        let (i, p) = proxied(&url, ("socks5", host, port, None));
        (i, p, None)
    } else {
        let Some((user, pw, host, port)) = http_proxy() else { return };
        let (i, p) = proxied(&url, ("http", &host, &port, Some(&user)));
        (i, p, Some(pw))
    };
    let summary =
        svc.test_connection_with_ssh(input.clone(), &password, secret.as_deref(), None).await.unwrap();
    assert!(summary.ssh_fingerprint.is_none());
    eprintln!(
        "{env} 经{}代理：{} {}",
        if socks { " SOCKS5 " } else { " HTTP " },
        summary.product,
        summary.version
    );
    // 保存后开两个会话：代理密码从密码库取
    let p = svc.create_profile_with_ssh(input, Some(&password), secret.as_deref()).unwrap();
    let a = svc.open_session(&p.id).await.unwrap();
    let b = svc.open_session(&p.id).await.unwrap();
    svc.sessions.close(a.id, false).await.unwrap();
    svc.sessions.close(b.id, false).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_through_socks5() {
    through_proxy("DATLUMA_TEST_PG_URL", true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dameng_through_socks5() {
    through_proxy("DATLUMA_TEST_DM_URL", true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn postgres_through_http_proxy() {
    through_proxy("DATLUMA_TEST_PG_URL", false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn dameng_through_http_proxy() {
    through_proxy("DATLUMA_TEST_DM_URL", false).await;
}

/// 代理密码不对：报代理认证失败，而不是数据库连不上。
#[tokio::test(flavor = "multi_thread")]
async fn wrong_http_proxy_password() {
    let (Some((user, _, host, port)), Ok(url)) = (http_proxy(), std::env::var("DATLUMA_TEST_PG_URL")) else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let (svc, _) = service(dir.path());
    let (input, password) = proxied(&url, ("http", &host, &port, Some(&user)));
    let err = svc.test_connection_with_ssh(input, &password, Some("wrong"), None).await.unwrap_err();
    assert!(format!("{err:?}").contains("proxy.auth_failed"), "{err:?}");
}
