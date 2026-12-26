//! 只读巡检：对任意一台真实数据库，把对象树、表明细、源码、DDL、权限用到的字典查询全部执行一遍，不建也不改任何对象。
//! 设置 DATLUMA_TEST_SWEEP_URL 时运行（可用 `;` 隔开多个地址），DATLUMA_TEST_SWEEP_SCHEMA 指定模式，不设时用大写的用户名。
//!
//! 起因：达梦 8.1.4 的 ALL_MVIEWS 没有 OWNER 列，展开“表”就报错；其他实库测试都在自建对象的测试库上跑，
//! 换一个小版本、换一个普通账号就覆盖不到。

use std::sync::Arc;

use datluma_core::schema::RoutineKind;
use datluma_dialect::DdlKind;
use datluma_dialect::meta::{MetaArgs, MetaKey};
use datluma_driver::{ConnectParams, DriverId};
use datluma_service::{
    DefaultPolicy, DriverRegistry, Environment, ExecRequest, ProfileInput, SecretBackend, Secrets, Service,
    SessionEvent, SessionId, Store,
};

/// 每类对象最多取多少个去读源码和 DDL：业务库对象很多，抽前面这些已能执行到每条查询。
const SAMPLE: usize = 8;

#[derive(Default)]
struct Report {
    ok: usize,
    failed: Vec<String>,
}

impl Report {
    fn take<T, E: std::fmt::Display>(&mut self, what: String, r: Result<T, E>) -> Option<T> {
        match r {
            Ok(v) => {
                self.ok += 1;
                Some(v)
            }
            Err(e) => {
                self.failed.push(format!("{what}：{e}"));
                None
            }
        }
    }
}

async fn sweep(url: &str) -> Vec<String> {
    let (driver, params) = ConnectParams::from_url(url).unwrap();
    let schema = std::env::var("DATLUMA_TEST_SWEEP_SCHEMA").unwrap_or_else(|_| params.user.to_uppercase());
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    let secrets = Arc::new(Secrets::with_backend(store.clone(), SecretBackend::Vault));
    secrets.init_vault("测试主密码").unwrap();
    let registry = Arc::new(DriverRegistry::new(store.clone()));
    let s = Service::with_parts(store, secrets, registry, Arc::new(DefaultPolicy));
    let input = ProfileInput {
        name: "sweep".into(),
        driver,
        host: params.host.clone(),
        port: params.port,
        user: params.user.clone(),
        database: params.database.clone(),
        options: params.options.clone(),
        environment: Environment::Test,
        color: None,
        connect_timeout_secs: 20,
        product: None,
    };
    let summary = s.test_connection(input.clone(), &params.password).await.unwrap();
    let id = s.create_profile(input, Some(&params.password)).unwrap().id;
    let profile = s.profile(&id).unwrap();
    let (m, p, sc) = (&s.metadata, &profile, schema.as_str());
    let mut r = Report::default();

    let schemas = r.take("schemas".into(), m.schemas(p, None).await).unwrap_or_default();
    assert!(schemas.iter().any(|x| x.name == schema), "没有模式 {schema}");
    let mut names = std::collections::HashMap::new();
    for key in [MetaKey::Tables, MetaKey::Views, MetaKey::MaterializedViews] {
        for filter in [None, Some("a")] {
            let what = format!("{} filter={filter:?}", key.as_str());
            if let Some(list) = r.take(what, m.objects(p, sc, key, filter).await)
                && filter.is_none()
            {
                names.insert(key, list.into_iter().map(|o| o.name).collect::<Vec<_>>());
            }
        }
    }
    let list = |k| names.get(&k).cloned().unwrap_or_default();
    let (tables, views, mviews) =
        (list(MetaKey::Tables), list(MetaKey::Views), list(MetaKey::MaterializedViews));

    for v in views.iter().filter(|v| mviews.contains(v)) {
        r.failed.push(format!("{v} 同时出现在视图和物化视图里"));
    }

    // 每个查询至少直接执行一次：整个模式一次，带表名一次
    for key in MetaKey::ALL {
        let mut args = vec![MetaArgs { schema: Some(schema.clone()), ..Default::default() }];
        args.extend(tables.iter().take(1).map(|t| MetaArgs {
            schema: Some(schema.clone()),
            table: Some(t.clone()),
            name: Some(t.clone()),
            kind: Some("PROCEDURE".into()),
            ..Default::default()
        }));
        for a in args {
            r.take(format!("{} table={:?}", key.as_str(), a.table), m.rows(p, key, &a).await);
        }
    }

    let details = r.take("全部表明细".into(), m.tables(p, sc, None).await).unwrap_or_default();
    r.take("视图和列".into(), m.views(p, sc, MetaKey::Views).await);
    r.take("物化视图和列".into(), m.views(p, sc, MetaKey::MaterializedViews).await);
    let sequences = r.take("序列".into(), m.sequences(p, sc).await).unwrap_or_default();
    let routines = r.take("程序".into(), m.routines(p, sc).await).unwrap_or_default();
    let synonyms = r.take("同义词".into(), m.synonyms(p, sc).await).unwrap_or_default();
    r.take("全库查找".into(), m.search(p, sc, "id").await);
    if details.len() != tables.len() {
        r.failed.push(format!("表明细 {} 张，列表 {} 张", details.len(), tables.len()));
    }
    for t in details.iter().filter(|t| t.columns.is_empty()) {
        r.failed.push(format!("表 {} 没有读到列", t.name));
    }

    for t in tables.iter().take(SAMPLE) {
        r.take(format!("单表明细 {t}"), m.tables(p, sc, Some(t)).await);
        r.take(format!("表 DDL {t}"), m.ddl(p, sc, DdlKind::Table, t).await);
        r.take(format!("外键关系 {t}"), m.relations(p, sc, t).await);
        r.take(format!("对象权限 {t}"), s.object_access(&id, None, sc, t).await);
    }
    for (kind, list) in [(DdlKind::View, &views), (DdlKind::MaterializedView, &mviews)] {
        for v in list.iter().take(SAMPLE) {
            match r.take(format!("定义 {v}"), m.source(p, sc, MetaKey::ViewDefinition, v, None).await) {
                Some(Some(text)) if !text.trim().is_empty() => {}
                Some(_) => r.failed.push(format!("{kind:?} {v} 的定义是空的")),
                None => {}
            }
            r.take(format!("DDL {v}"), m.ddl(p, sc, kind, v).await);
        }
    }
    for x in sequences.iter().take(SAMPLE) {
        r.take(format!("序列 DDL {}", x.name), m.ddl(p, sc, DdlKind::Sequence, &x.name).await);
    }
    for x in synonyms.iter().take(SAMPLE) {
        r.take(format!("同义词 DDL {}", x.name), m.ddl(p, sc, DdlKind::Synonym, &x.name).await);
    }
    for x in routines.iter().take(SAMPLE) {
        let kind = match x.kind {
            RoutineKind::Function => DdlKind::Function,
            RoutineKind::Procedure => DdlKind::Procedure,
            RoutineKind::Package => DdlKind::Package,
            RoutineKind::PackageBody => DdlKind::PackageBody,
        };
        r.take(format!("程序 DDL {}", x.name), m.ddl(p, sc, kind, &x.name).await);
    }
    r.take("权限总览".into(), s.privilege_overview(&id, None).await);
    r.take("用户权限".into(), s.principal_privileges(&id, None, &params.user).await);

    // 数据标签：读每张表的前几行，确认各种列类型都能取回；不打印数据
    let session = s.open_session(&id).await.unwrap().id;
    for t in tables.iter().filter(|_| matches!(driver, DriverId::Dameng | DriverId::Oracle)) {
        let sql = m.data_sql(p, sc, t, Some("ROWNUM <= 5"), None, false).await;
        if let Some(sql) = r.take(format!("数据标签语句 {t}"), sql) {
            let error = run(&s, session, &sql).await;
            r.take(format!("读数据 {t}"), error.map_or(Ok(()), Err));
        }
    }
    // 运维查询要 DBA 或相应授权，普通账号失败不算错，只列出来
    for q in s.ops(&id).unwrap() {
        if let Some(e) = run(&s, session, &q.sql).await {
            eprintln!("  运维查询 {}（可能是权限不足）：{e}", q.key);
        }
    }
    s.sessions.close(session, false).await.unwrap();
    eprintln!(
        "{} {}：表 {} 视图 {} 物化视图 {} 序列 {} 程序 {} 同义词 {}；{} 项通过，{} 项失败",
        summary.variant_name.current(),
        summary.version,
        tables.len(),
        views.len(),
        mviews.len(),
        sequences.len(),
        routines.len(),
        synonyms.len(),
        r.ok,
        r.failed.len()
    );
    r.failed
}

/// 执行一条语句并取完事件，返回错误文本。
async fn run(s: &Service, id: SessionId, sql: &str) -> Option<String> {
    s.sessions.submit(id, ExecRequest::new(sql)).await.unwrap();
    let mut error = None;
    while let Some(ev) = s.sessions.next(id, 500).await.unwrap() {
        if let SessionEvent::Failed { error: e, .. } = ev {
            error = Some(e.to_string());
        }
    }
    error
}

#[tokio::test]
async fn sweep_real_servers() {
    let Ok(urls) = std::env::var("DATLUMA_TEST_SWEEP_URL") else { return };
    let mut failed = Vec::new();
    for url in urls.split(';').filter(|u| !u.trim().is_empty()) {
        failed.extend(sweep(url.trim()).await);
    }
    assert!(failed.is_empty(), "{} 项失败：\n{}", failed.len(), failed.join("\n"));
}
