# M5 迁移做深

设计见 `docs/superpowers/specs/2026-12-05-migration-deepening-design.md`。

## T1 迁移评估报告

### 做了什么

- 迁移标签的目标下拉分两组：“连接”和“只选数据库类型（出评估报告）”。只选类型时 schema 是可编辑的输入框，默认取源的 schema；
  可以读取结构、看转换结果和脚本，“开始迁移”不可用，提示“只能出评估报告”。
- 结果区“评估报告…”可选 Word、Excel。桌面版先选保存位置，浏览器版任务完成后下载。连了目标库的方案也能出。
- 报告六节：概况、对象清单、表结构转换（汇总、按提示归类、明细）、需人工处理的对象（按源定义行数从多到少）、数据量（统计信息的行数估计）、风险提示。
  Excel 每节一个工作表。
- 类型键（`datluma_dialect::migrate::TARGET_TYPES`）：达梦、金仓 Oracle/PG 模式、openGauss（PG、A 兼容）、OceanBase MySQL/Oracle 模式、GBase 8a、MySQL、PostgreSQL、Oracle、SQL Server。
  规范检查“国产化适配”的 `target_db` 也改用这张表。

### 接口

- `MigrationEnd.db_type`：只给类型的目标，`profile` 为空。`/migrations/preview` 照常可用，`/migrations` 拒绝。
- `POST /api/migrations/assessment`：`{plan, format: "docx" | "xlsx", output?}`，返回任务 id（任务类别 `document`），浏览器版完成后按 `/tasks/{id}/report` 下载。

### 与设计文档不一致、写实现时定的

- 数据量只有行数估计，没有占用空间（元数据里没有统一的表大小）。待用户决定的第 2 条按建议处理：只用统计信息，不做精确计数。
- 风险提示做了：特殊类型（LONG、LONG RAW、BFILE、XMLTYPE 等）、Oracle 空串即 NULL（目标不是 Oracle 兼容库时的非空字符列）、跨模式外键、指向其他库的同义词（DBLINK）。
  超长名字、目标保留字已在结构转换的提示里，不重复列。
- Word 用通用的按块写出（`document::blocks`），Excel 新增 `write_blocks_xlsx`：一个一级标题一个工作表。

### 已验证

- 单元：只给类型的方案不能开始；提示归类合计、需人工处理按行数排序、行数未知、风险提示；Word、Excel 都写得出、按一级标题分表。
- 实库（106）：`assessment_oracle_to_dameng_type`（Oracle → 只选达梦，含 LONG 列、带时区时间戳、视图、过程）、`assessment_pg_to_kingbase_type`（PG → 只选金仓 PG 模式），
  Word、Excel 解压核对标题、表、视图、过程、风险提示。
- 真实鼠标（浏览器版）：H2 源 → 只选达梦，读取结构，提示不能开始，评估报告 → Word，通知“迁移评估报告 已导出”。

## T2 未迁移对象工作台

### 做了什么

- 迁移完成后，视图、过程、函数、包、触发器、同义词进一张清单，随迁移记录保存（`MigrationRecord.objects`）。
  成功提示里有“处理未迁移的对象（N）”；关掉程序后，“未完成的迁移”里数据已迁完但还有对象待处理的记录显示“处理对象”。
- 对话框（模态）：勾选后原样试建（目标兼容 Oracle 语法或与源同家族才有）、AI 转换（只生成不执行）、执行已转换的、忽略（填原因）、撤销忽略、导出 Excel。
  点一行看源定义，右侧目标语句可手改，保存或“执行这一项”。执行前确认一次，生产连接另走策略确认。
- 状态：待处理、已转换、已建成、失败（带最后一次错误）、已忽略。
- 试建前改写模式名（源模式 → 目标模式）；源是 Oracle、目标不是时去掉 `EDITIONABLE`、`SEGMENT CREATION`、`PCTFREE`、`STORAGE(...)`、`TABLESPACE` 等存储子句（`tidy_oracle`）。
- 执行顺序：按类别（函数、过程、包、包体、视图、物化视图、触发器，其他最后），视图按互相引用排，失败的再试一轮。

### 接口

- `GET /api/migrations/{id}/objects`：清单（首次打开时从源库读定义生成）。
- `POST /api/migrations/{id}/objects`：`{action: "try"|"execute"|"ignore"|"reset", keys: [{kind,name}], reason?}`，同步执行，返回整张清单。
- `POST /api/migrations/{id}/objects/sql`：保存手改的语句；`/objects/convert`：AI 转换一项（带上次错误和目标模式）。
- `GET /api/migrations/{id}/objects/export`：Excel。

### 与设计文档不一致、写实现时定的

- 执行是同步请求，没有走任务队列：对象数一般几十到几百，一次执行几秒。
- AI 转换按对象一项一项调，循环在前端，显示进度；某项失败不影响其他项。
- 源和目标同属 Oracle 系时也做存储子句清理（达梦等不认 `EDITIONABLE`、`SEGMENT CREATION`）。

### 已验证

- 单元：模式名改写、Oracle 存储子句清理、执行顺序、状态流转。
- 实库（106）：`objects_oracle_to_dameng`：Oracle → 达梦，忽略与撤销、原样试建全部 OW_ 对象、视图建成后查询计数、手改后执行、未完成列表、Excel 导出。
- 真实鼠标（浏览器版）：H2 → Db2 12.1，迁移完成后打开工作台，提示不能原样试建，点视图看源定义，手写 Db2 语句执行，确认后状态变“已建成”。

## T3 重点路线实库测试

新增 24 条国产化路线，全部通过；发现并修了金仓 MySQL 兼容模式读回时间精度的问题。明细见 `docs/notes/m5-routes-2026-12.md`。
