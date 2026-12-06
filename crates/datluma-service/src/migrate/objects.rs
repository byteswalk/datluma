//! 未迁移对象工作台（迁移做深 T2）：视图、过程、函数、包、触发器、同义词从“逐个点 AI 转换”变成一张清单。
//! 状态：待处理 → 已转换（待确认）→ 已建成 / 失败 / 忽略。原样试建（兼容 Oracle 的目标或同家族）、AI 转换、
//! 执行已转换的语句、忽略；清单存在迁移记录里，第二天可以接着做。不做规则式的 PL/SQL 转换。

use datluma_core::{Error, Result, msg};
use datluma_dialect::{DdlKind, Dialect, Family};
use regex::Regex;
use serde::{Deserialize, Serialize};

use super::record::{MigrationRecord, now_ms};
use crate::ai::{AiAccess, AiObject, AiTarget, AiTask, AskRequest};
use crate::import::exec;
use crate::policy::{ExecContext, Operation, report};
use crate::profile::Profile;
use crate::service::Service;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectState {
    Pending,
    /// AI 转换或手改过，等待确认执行。
    Converted,
    Done,
    Failed,
    Ignored,
}

/// 清单里的一个对象。`source` 是源库的定义，`sql` 是要在目标上执行的语句。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectWork {
    pub kind: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub table: Option<String>,
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub sql: Option<String>,
    pub state: ObjectState,
    #[serde(default)]
    pub error: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

impl ObjectWork {
    pub fn open(&self) -> bool {
        matches!(self.state, ObjectState::Pending | ObjectState::Converted | ObjectState::Failed)
    }
}

/// 清单和能做的操作。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ObjectsView {
    pub record: String,
    pub source: String,
    pub target: String,
    /// 能原样试建：目标兼容 Oracle（达梦、金仓 Oracle 模式、OceanBase Oracle 模式、openGauss A 模式）或与源同家族。
    pub can_try: bool,
    pub objects: Vec<ObjectWork>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ObjectKey {
    pub kind: String,
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectAction {
    /// 用源定义（只换模式名）在目标上执行。
    Try,
    /// 执行已转换的语句。
    Execute,
    Ignore,
    /// 撤销忽略，回到待处理。
    Reset,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ObjectsRun {
    pub action: ObjectAction,
    pub keys: Vec<ObjectKey>,
    #[serde(default)]
    pub reason: Option<String>,
}

fn oracle_like(d: &Dialect) -> bool {
    d.oracle_mode() || matches!(d.family(), Family::Oracle | Family::Dameng)
}

pub(crate) fn can_try(source: &Dialect, target: &Dialect) -> bool {
    oracle_like(target) || source.family() == target.family()
}

/// 定义里的源模式名换成目标模式名（`"HR".`、`hr.`，不区分大小写）。
pub(crate) fn rewrite_schema(sql: &str, from: &str, to: &str) -> String {
    if from.is_empty() || from.eq_ignore_ascii_case(to) {
        return sql.to_string();
    }
    let pattern = format!(r#"(?i)(^|[^\w$#"])("{0}"|{0})\s*\."#, regex::escape(from));
    match Regex::new(&pattern) {
        Ok(re) => re.replace_all(sql, |c: &regex::Captures| format!("{}{to}.", &c[1])).into_owned(),
        Err(_) => sql.to_string(),
    }
}

/// Oracle 导出的定义里只有 Oracle 认的部分：版本化（`EDITIONABLE`）、段和存储参数、表空间。
/// 迁到达梦、金仓等兼容 Oracle 的库时去掉，其余原样保留。
pub(crate) fn tidy_oracle(sql: &str) -> String {
    const PATTERNS: &[&str] = &[
        r"(?i)\b(NON)?EDITIONABLE\b\s*",
        r"(?i)\bEDITIONING\b\s*",
        r"(?i)\bSEGMENT\s+CREATION\s+(IMMEDIATE|DEFERRED)\b",
        r"(?i)\b(PCTFREE|PCTUSED|INITRANS|MAXTRANS)\s+\d+",
        r"(?i)\bSTORAGE\s*\([^)]*\)",
        r#"(?i)\bTABLESPACE\s+("[^"]+"|\w+)"#,
        r"(?i)\b(NOCOMPRESS|NOLOGGING|LOGGING)\b",
    ];
    let mut out = sql.to_string();
    for p in PATTERNS {
        if let Ok(re) = Regex::new(p) {
            out = re.replace_all(&out, "").into_owned();
        }
    }
    // 去掉清理后留下的空行
    out.lines().filter(|l| !l.trim().is_empty()).collect::<Vec<_>>().join(
        "
",
    )
}

/// 执行顺序：函数、过程、包头、包体、视图（按引用排）、物化视图、触发器、同义词。
fn rank(kind: &str) -> u8 {
    match kind {
        "function" => 0,
        "procedure" => 1,
        "package" => 2,
        "package_body" => 3,
        "view" => 4,
        "materialized_view" => 5,
        "trigger" => 6,
        _ => 7,
    }
}

/// 按类别、再按视图之间的引用排序：定义里提到别的视图的排在它后面（粗略判断，排不出的按名称）。
pub(crate) fn order(items: &mut [(String, String, String)]) {
    items.sort_by(|a, b| rank(&a.0).cmp(&rank(&b.0)).then(a.1.cmp(&b.1)));
    // 视图：反复把引用了后面视图的项往后挪，至多 n 轮（循环引用时停在原地）
    let n = items.len();
    for _ in 0..n {
        let mut moved = false;
        for i in 0..n {
            if items[i].0 != "view" {
                continue;
            }
            let body = items[i].2.to_ascii_uppercase();
            if let Some(j) = (i + 1..n)
                .find(|&j| items[j].0 == "view" && mentions(&body, &items[j].1.to_ascii_uppercase()))
            {
                items[i..=j].rotate_left(1);
                moved = true;
                break;
            }
        }
        if !moved {
            break;
        }
    }
}

fn mentions(body: &str, name: &str) -> bool {
    body.match_indices(name).any(|(at, _)| {
        let before = body[..at].chars().next_back();
        let after = body[at + name.len()..].chars().next();
        let word =
            |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$' || c == '#');
        !word(before) && !word(after)
    })
}

impl Service {
    /// 首次打开时由不迁移的对象建清单，取源定义。
    async fn ensure_objects(&self, r: &mut MigrationRecord, source: &Profile) -> bool {
        if !r.objects.is_empty() || r.others.is_empty() {
            return false;
        }
        for o in &r.others {
            let ddl = match (o.kind.as_str(), &o.table) {
                ("trigger", Some(_)) => o.definition.clone(),
                (kind, _) => match DdlKind::parse(kind) {
                    Some(k) => self.metadata.ddl(source, &r.plan.source.schema, k, &o.name).await.ok(),
                    None => None,
                },
            };
            r.objects.push(ObjectWork {
                kind: o.kind.clone(),
                name: o.name.clone(),
                table: o.table.clone(),
                source: ddl.map(|d| d.trim().to_string()),
                sql: None,
                state: ObjectState::Pending,
                error: None,
                reason: None,
            });
        }
        true
    }

    async fn objects_view(&self, r: &MigrationRecord) -> Result<ObjectsView> {
        let source = self.scoped_profile(&r.plan.source.profile, r.plan.source.catalog.as_deref())?;
        let target = self.scoped_profile(&r.plan.target.profile, r.plan.target.catalog.as_deref())?;
        let sd = self.metadata.dialect(&source).await?;
        let td = self.metadata.dialect(&target).await?;
        Ok(ObjectsView {
            record: r.id.clone(),
            source: r.source_name.clone(),
            target: r.target_name.clone(),
            can_try: can_try(&sd, &td),
            objects: r.objects.clone(),
        })
    }

    /// 迁移记录的未迁移对象清单。
    pub async fn migration_objects(&self, id: &str) -> Result<ObjectsView> {
        let mut r = self.migrations.load(id)?;
        let source = self.scoped_profile(&r.plan.source.profile, r.plan.source.catalog.as_deref())?;
        if self.ensure_objects(&mut r, &source).await {
            r.updated_at = now_ms();
            self.migrations.save(&r)?;
        }
        self.objects_view(&r).await
    }

    /// 保存手改的语句：状态变为已转换。
    pub fn save_migration_object(&self, id: &str, key: &ObjectKey, sql: &str) -> Result<ObjectWork> {
        let mut r = self.migrations.load(id)?;
        let o = find(&mut r, key)?;
        o.sql = Some(sql.trim().to_string()).filter(|s| !s.is_empty());
        o.state = if o.sql.is_some() { ObjectState::Converted } else { ObjectState::Pending };
        o.reason = None;
        let out = o.clone();
        r.updated_at = now_ms();
        self.migrations.save(&r)?;
        Ok(out)
    }

    /// AI 转换一个对象：带上一次在目标上的错误，结果存为已转换，不执行。
    pub async fn convert_migration_object(
        &self,
        access: &AiAccess<'_>,
        id: &str,
        key: &ObjectKey,
    ) -> Result<ObjectWork> {
        let r = self.migrations.load(id)?;
        let o = r
            .objects
            .iter()
            .find(|o| o.kind == key.kind && o.name == key.name)
            .ok_or_else(|| Error::not_found(msg!("noun.object", kind = &key.kind, name = &key.name)))?;
        let definition = o
            .source
            .clone()
            .ok_or_else(|| Error::invalid(msg!("migrate.objects.no_source", name = &o.name)))?;
        let req = AskRequest {
            task: AiTask::Convert,
            profile_id: r.plan.source.profile.clone(),
            catalog: r.plan.source.catalog.clone(),
            schema: Some(r.plan.source.schema.clone()),
            sql: None,
            error: o.error.clone(),
            instruction: Some(format!("Target schema: {}", r.plan.target.schema)),
            plan: None,
            object: Some(AiObject { kind: o.kind.clone(), name: o.name.clone(), definition }),
            target: Some(AiTarget { profile_id: Some(r.plan.target.profile.clone()), product: None }),
            tables: vec![],
            issue: None,
            risk: None,
        };
        let reply = self.ai_ask(access, req).await?;
        let sql = reply.sql.ok_or_else(|| Error::invalid(msg!("migrate.objects.no_sql")))?;
        // 转换期间清单可能被别的操作改过：重新读再写
        let mut r = self.migrations.load(id)?;
        let o = find(&mut r, key)?;
        o.sql = Some(sql.trim().to_string());
        o.state = ObjectState::Converted;
        let out = o.clone();
        r.updated_at = now_ms();
        self.migrations.save(&r)?;
        Ok(out)
    }

    /// 原样试建、执行已转换的、忽略、撤销忽略。执行按依赖顺序，失败的第二轮再试一次。
    pub async fn run_migration_objects(&self, id: &str, req: ObjectsRun) -> Result<ObjectsView> {
        if self.migrations.is_running(id) {
            return Err(Error::invalid(msg!("migrate.running")));
        }
        let mut r = self.migrations.load(id)?;
        let source = self.scoped_profile(&r.plan.source.profile, r.plan.source.catalog.as_deref())?;
        self.ensure_objects(&mut r, &source).await;
        let wanted = |o: &ObjectWork| req.keys.iter().any(|k| k.kind == o.kind && k.name == o.name);
        match req.action {
            ObjectAction::Ignore | ObjectAction::Reset => {
                for o in r.objects.iter_mut().filter(|o| wanted(o)) {
                    if req.action == ObjectAction::Ignore {
                        o.state = ObjectState::Ignored;
                        o.reason = req.reason.clone().filter(|s| !s.trim().is_empty());
                    } else {
                        o.state = if o.sql.is_some() { ObjectState::Converted } else { ObjectState::Pending };
                        o.reason = None;
                    }
                }
            }
            ObjectAction::Try | ObjectAction::Execute => {
                let target = self.scoped_profile(&r.plan.target.profile, r.plan.target.catalog.as_deref())?;
                let sd = self.metadata.dialect(&source).await?;
                let td = self.metadata.dialect(&target).await?;
                if req.action == ObjectAction::Try && !can_try(&sd, &td) {
                    return Err(Error::invalid(msg!("migrate.objects.cannot_try")));
                }
                // 要执行的：（类别，名称，语句）
                let mut items = Vec::new();
                for o in r.objects.iter_mut().filter(|o| wanted(o) && o.state != ObjectState::Ignored) {
                    let sql = match req.action {
                        ObjectAction::Try => o.source.as_deref().map(|s| {
                            let s = if sd.family() == Family::Oracle && td.family() != Family::Oracle {
                                tidy_oracle(s)
                            } else {
                                s.to_string()
                            };
                            rewrite_schema(&s, &r.plan.source.schema, &td.ident(&r.plan.target.schema))
                        }),
                        _ => o.sql.clone(),
                    };
                    match sql {
                        Some(sql) => {
                            if req.action == ObjectAction::Try {
                                o.sql = Some(sql.clone());
                            }
                            items.push((o.kind.clone(), o.name.clone(), sql));
                        }
                        None => {
                            o.state = ObjectState::Failed;
                            o.error = Some(msg!("migrate.objects.no_source", name = &o.name).current());
                        }
                    }
                }
                order(&mut items);
                let sqls: Vec<String> = items.iter().map(|i| i.2.clone()).collect();
                let (denied, _) = self.check_policy(&target, td, Operation::Migrate, &sqls).await;
                if let Some(reason) = denied {
                    return Err(Error::Denied { reason });
                }
                let results = self.execute_objects(&target, td, &r.plan.target.schema, &items).await?;
                for ((kind, name, _), result) in items.iter().zip(results) {
                    if let Some(o) = r.objects.iter_mut().find(|o| &o.kind == kind && &o.name == name) {
                        match result {
                            Ok(()) => {
                                o.state = ObjectState::Done;
                                o.error = None;
                            }
                            Err(e) => {
                                o.state = ObjectState::Failed;
                                o.error = Some(e);
                            }
                        }
                    }
                }
            }
        }
        r.updated_at = now_ms();
        self.migrations.save(&r)?;
        self.objects_view(&r).await
    }

    /// 在目标上依次执行，失败的第二轮再试一次（视图和过程常互相引用）。返回每项的结果。
    async fn execute_objects(
        &self,
        target: &Profile,
        dialect: Dialect,
        schema: &str,
        items: &[(String, String, String)],
    ) -> Result<Vec<std::result::Result<(), String>>> {
        let password = self.password(&target.id).await?;
        let (mut c, _) = self.registry.connect(target, password).await?;
        if let Some(sql) = dialect.schema_switch_sql(schema) {
            exec(&mut c, &sql, &[]).await?;
        }
        let ctx = ExecContext::new(target, dialect, Operation::Migrate);
        let policy = self.sessions.policy();
        let mut results: Vec<std::result::Result<(), String>> = vec![Err(String::new()); items.len()];
        for round in 0..2 {
            for (i, (_, _, sql)) in items.iter().enumerate() {
                if round == 1 && results[i].is_ok() {
                    continue;
                }
                let mut outcome = Ok(());
                for stmt in dialect.split(sql) {
                    let res = exec(&mut c, &stmt.text, &[]).await;
                    report(&policy, &ctx, &stmt.text, &res).await;
                    if let Err(e) = res {
                        outcome = Err(e.to_string());
                        break;
                    }
                }
                results[i] = outcome;
            }
            if results.iter().all(|r| r.is_ok()) {
                break;
            }
        }
        Ok(results)
    }
}

impl Service {
    /// 清单导出为 Excel：对象、状态、错误、忽略原因、最终语句。
    pub async fn migration_objects_xlsx(&self, id: &str) -> Result<Vec<u8>> {
        let lang = datluma_core::current_lang();
        let v = self.migration_objects(id).await?;
        let l = |m: datluma_core::Msg| m.render(lang);
        let state = |s: ObjectState| {
            l(match s {
                ObjectState::Pending => msg!("migrate.objects.state_pending"),
                ObjectState::Converted => msg!("migrate.objects.state_converted"),
                ObjectState::Done => msg!("migrate.objects.state_done"),
                ObjectState::Failed => msg!("migrate.objects.state_failed"),
                ObjectState::Ignored => msg!("migrate.objects.state_ignored"),
            })
        };
        let blocks = vec![
            crate::document::Block::Heading { level: 1, text: l(msg!("migrate.objects.title")) },
            crate::document::Block::Para { text: format!("{} → {}", v.source, v.target) },
            crate::document::Block::Table {
                headers: vec![
                    l(msg!("migrate.assess.kind")),
                    l(msg!("migrate.assess.name")),
                    l(msg!("migrate.assess.table")),
                    l(msg!("migrate.objects.state")),
                    l(msg!("migrate.objects.error")),
                    l(msg!("migrate.objects.reason")),
                    l(msg!("migrate.objects.sql")),
                ],
                widths: vec![],
                rows: v
                    .objects
                    .iter()
                    .map(|o| {
                        vec![
                            o.kind.clone(),
                            o.name.clone(),
                            o.table.clone().unwrap_or_default(),
                            state(o.state),
                            o.error.clone().unwrap_or_default(),
                            o.reason.clone().unwrap_or_default(),
                            o.sql.clone().unwrap_or_default(),
                        ]
                    })
                    .collect(),
            },
        ];
        crate::document::write_blocks_xlsx(&blocks)
    }
}

fn find<'a>(r: &'a mut MigrationRecord, key: &ObjectKey) -> Result<&'a mut ObjectWork> {
    r.objects
        .iter_mut()
        .find(|o| o.kind == key.kind && o.name == key.name)
        .ok_or_else(|| Error::not_found(msg!("noun.object", kind = &key.kind, name = &key.name)))
}

#[cfg(test)]
mod tests {
    use datluma_dialect::{Compat, Variant};

    use super::*;

    #[test]
    fn schema_names_are_replaced_only_as_qualifiers() {
        let sql = r#"CREATE VIEW HR.V AS SELECT e.id FROM "HR".EMP e JOIN hr . DEPT d ON 1=1 WHERE e.name = 'HR.X' AND CHR.y = 1"#;
        let out = rewrite_schema(sql, "HR", "APP");
        assert!(out.contains("CREATE VIEW APP.V"), "{out}");
        assert!(
            out.contains("FROM APP.EMP") && out.contains("JOIN APP. DEPT") || out.contains("JOIN APP.DEPT"),
            "{out}"
        );
        assert!(out.contains("CHR.y"), "{out}");
        assert_eq!(rewrite_schema(sql, "HR", "hr"), sql);
    }

    #[test]
    fn oracle_only_clauses_are_removed() {
        let v = "CREATE OR REPLACE FORCE NONEDITIONABLE VIEW \"HR\".\"V\" (\"ID\") AS SELECT 1 FROM DUAL";
        assert_eq!(
            tidy_oracle(v),
            "CREATE OR REPLACE FORCE VIEW \"HR\".\"V\" (\"ID\") AS SELECT 1 FROM DUAL"
        );
        let s = "CREATE OR REPLACE EDITIONABLE SYNONYM \"HR\".\"S\" FOR \"HR\".\"T\"";
        assert_eq!(tidy_oracle(s), "CREATE OR REPLACE SYNONYM \"HR\".\"S\" FOR \"HR\".\"T\"");
        let mv = "CREATE MATERIALIZED VIEW \"HR\".\"MV\" (\"ID\")
  SEGMENT CREATION IMMEDIATE
  PCTFREE 10 PCTUSED 40 INITRANS 1 MAXTRANS 255
 NOCOMPRESS LOGGING
  STORAGE(INITIAL 65536 NEXT 1048576)
  TABLESPACE \"USERS\"
  BUILD IMMEDIATE
  AS SELECT 1 ID FROM DUAL";
        let out = tidy_oracle(mv);
        assert!(
            !out.contains("SEGMENT")
                && !out.contains("PCTFREE")
                && !out.contains("STORAGE")
                && !out.contains("USERS"),
            "{out}"
        );
        assert!(out.contains("BUILD IMMEDIATE") && out.contains("AS SELECT 1 ID FROM DUAL"), "{out}");
    }

    #[test]
    fn views_follow_the_views_they_use() {
        let mut items = vec![
            ("view".to_string(), "V_A".to_string(), "CREATE VIEW V_A AS SELECT * FROM V_B".to_string()),
            ("view".to_string(), "V_B".to_string(), "CREATE VIEW V_B AS SELECT * FROM T".to_string()),
            ("package_body".to_string(), "PK".to_string(), String::new()),
            ("package".to_string(), "PK".to_string(), String::new()),
            ("trigger".to_string(), "TR".to_string(), String::new()),
            ("function".to_string(), "F".to_string(), String::new()),
        ];
        order(&mut items);
        let names: Vec<_> = items.iter().map(|i| format!("{}:{}", i.0, i.1)).collect();
        assert_eq!(
            names,
            ["function:F", "package:PK", "package_body:PK", "view:V_B", "view:V_A", "trigger:TR"]
        );
        // 循环引用不死循环
        let mut cyc = vec![
            ("view".to_string(), "A".to_string(), "SELECT * FROM B".to_string()),
            ("view".to_string(), "B".to_string(), "SELECT * FROM A".to_string()),
        ];
        order(&mut cyc);
        assert_eq!(cyc.len(), 2);
    }

    #[test]
    fn try_needs_an_oracle_compatible_or_same_family_target() {
        let ora = Dialect::new(Variant::Oracle);
        assert!(can_try(&ora, &Dialect::new(Variant::Dameng)));
        assert!(can_try(&ora, &Dialect::new(Variant::Kingbase).with_compat(Compat::Oracle)));
        assert!(!can_try(&ora, &Dialect::new(Variant::Postgres)));
        assert!(can_try(&Dialect::new(Variant::Postgres), &Dialect::new(Variant::OpenGauss)));
    }
}
