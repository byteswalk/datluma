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
