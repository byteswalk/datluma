# M7d 规范检查做深（T1–T4）

设计见 `docs/superpowers/specs/2026-12-05-lint-deepening-design.md`。本轮做了 T1–T4，T5–T7 和命令行留到“再做”。

## 做了什么

- **T1 检查 SQL 脚本**：文件菜单“检查 SQL 脚本…”，选方言后选文件或粘贴（上限 5 MB）。`lint/ddl.rs` 按方言拆语句，建表、索引、序列、`COMMENT ON` 交给 sqlparser 解析成表结构（失败时去掉存储子句重试，再退到通用方言）；视图、过程、函数、包、触发器、同义词只按正则取名字。结果页顶部显示“共几条、识别几条、跳过几条（DML、授权等）、未识别几条”，未识别的可展开看行号和报错；问题后面带“第 N 行”。脚本来源不能点开表设计器。
- **T2 国产化适配**：新规则 `target.reserved`、`target.case_fold`、`target.migrate`、`target.empty_string`、`target.objects`，参数 `target_db` 可选达梦、金仓（Oracle/PG 模式）、openGauss、OceanBase（MySQL/Oracle 模式）、GBase 8a。新增内置规范“国产化适配”，5 条条款，默认目标达梦。
- **T3 批量补注释**：结果页“批量补注释…”，列出 `table.comment`、`column.comment` 两条条款的问题，可手填或 AI 推断（仅连接来源、开了 AI 时，每批 10 张表），生成整改脚本：复制、另存为 `.sql`、在查询标签中打开（照常走执行确认）。模型来源可直接写回模型。
- **T4 多 schema 和合并报告**：连接来源的发起对话框可多选 schema（带库名的 SQL Server 等仍只查当前一个），每个 schema 一条记录，同属一个批次；检查记录里勾选几条可“合并导出报告”（HTML、Word、Excel、自查表），报告前面有总览表，每条记录一节。

## 接口

- `POST /api/lint/runs`：`source` 新增 `{"kind":"script","dialect","name","text"}`；新增 `schemas: []`，多于一个时按 schema 拆成多条记录。
- `GET /api/lint/runs/{id}/report?format=&runs=a,b`：`runs` 是要一起合并的其他记录编号，逗号分隔。
- `POST /api/lint/runs/{id}/comment-script`：`{"items":[{"table","column?","comment"}],"apply_model":false}`，返回 `{script, statements, applied, missing}`。脚本只返回不执行。
- 记录正文新增 `batch`（批次号）和 `script`（解析统计、每张表的行号）。

## 与设计文档不一致、写实现时定的

- 脚本里的对象按 schema 分组成记录；行号按表记（建表语句所在行），不是每个问题单独记。
- 库里没命名的约束会有系统名（如 PostgreSQL 的 `xxx_pkey`），脚本里没有，两边的命名类问题可能不同。
- 认不出的 PL/SQL（视图、过程等）只按正则取名字，不分析内容。
- 目标库是每条规则的参数 `target_db`，不是整份规范的全局参数；内置规范 5 条都设成达梦，换目标在规范里改。
- `target.migrate` 直接复用迁移的结构转换，把有损、不支持的提示变成问题，和迁移预览说法一致。
- 批次信息存在记录正文里（`json_extract`），没有单独建 `lint_batches` 表。
- 合并报告走 `/lint/runs/{id}/report?runs=`，不是设计里的 `/lint/report?runs=`。
- 补注释脚本用表设计器的差异和语句生成：MySQL 系是带完整列定义的 `MODIFY COLUMN`，SQL Server 是扩展属性，每条后跟 `GO`。
- 命令行、T5–T7 没做。

## 已验证

- datluma-lint 89 项、服务层规范检查单元测试、前端 tsc 和 lint/app/locales 测试。
- 实库（106）：`*_lint_script` 在 PostgreSQL、MySQL、Oracle、达梦、金仓、SQL Server 上逐库通过（同一份 DDL，脚本和库里检查结果一致）；`pg_lint_multi_schema`；`domestic_lint_*` 三条路线 Oracle→达梦、MySQL→金仓（Oracle 模式）、SQL Server→达梦（`DATETIME2(7)` 到达梦有损，判出问题）。
- 真实鼠标（浏览器模式）：文件菜单“检查 SQL 脚本…”粘贴 3 条语句（1 条故意写错），结果页显示“识别 2 条、未识别 1 条”，展开看到第 7 行和报错；问题带行号；批量补注释填两条，生成 `MODIFY COLUMN … COMMENT '备注'` 和 `COMMENT = '订单'` 两条语句；规范下拉里有“国产化适配”，对 H2 跑通；检查记录勾两条“合并导出报告”，HTML 有两节、总览里两个对象都在。
