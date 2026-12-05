# 规范检查做深 设计

日期：2026-12-05。状态：设计稿，待用户确认后执行（用户已授权设计后直接执行）。
上级设计：M7 `2026-10-30-m7-lint-design.md`、AI `2026-11-21-ai-design.md`。
相关笔记：`docs/notes/m7a-lint.md`、`m7b-lint-reports.md`、`m7c-lint.md`。

## 1. 背景

2026-12-05 用户定：规范检查必须做，是"政务信息化建设的基石"。Word、Excel 报告格式目前够用，以后由用户提出细化（2026-10-31 定），本轮不改报告格式。
原则：先给最轻的方案，客户特有的规范留给定制；界面保持黑白基调。

## 2. 现状

### 2.1 已有能力

| 能力 | 位置 |
|---|---|
| 规则引擎（不连库，输入 `datluma_core::Schema` 和家族）：约 60 条规则，分命名、表、主键、字段、索引、约束、一致性、存储几类 | `crates/datluma-lint/src/rules/{naming,table,column,index,object,consistency}.rs`、`engine.rs` |
| 条款层：规范由条款组成，条款挂规则，五种结论（通过、未通过、无法判断、待人工确认、不涉及），通过率只算通过和未通过 | `crates/datluma-lint/src/model.rs` |
| 内置三份规范：数览通用、事务型严格（吸收海关集中式规范的通用部分）、分析型（吸收 GBase 规范） | `crates/datluma-lint/src/builtin.yaml`、`builtin.rs` |
| 规范库：查看、修改、复制、导入导出 YAML、恢复默认；用户改动只存差异 | `crates/datluma-service/src/lint/store.rs`；`web/src/features/lint/LibraryView.tsx` |
| 自定义规则：名称正则 `name.pattern`、必备字段 `table.required_columns` | `crates/datluma-lint/src/rules/naming.rs` |
| 检查来源：连接的一个模式、模型文件；后台任务，记录存 `lint_runs` | `crates/datluma-service/src/lint/{mod,job}.rs` 的 `LintSource` |
| 人工结论、例外（豁免）、两次结果对比、点问题打开表设计器 | `RunView.tsx`、`DiffView.tsx`、`RunsView.tsx` |
| 报告：HTML、Word、Excel、自查表 | `crates/datluma-service/src/lint/{report.rs,report_office.rs,report.html.j2}` |
| 设计器实时提示："规范"子标签，只跑单表规则 | `web/src/features/design/DesignLintPane.tsx`；`POST /api/lint/table` |
| AI：每条问题"AI 建议"（解释和修改语句） | `AiTask::LintFix`（`crates/datluma-service/src/ai.rs`）；`RunView.tsx` |
| 存储信息（MySQL 系字符集、引擎、`ON UPDATE`、自增步长；各库行数估计） | `crates/datluma-dialect/sql/*.sql` 的 `[lint_tables]`；`meta/assemble.rs` |

审计版：`lint` 接口在 `RouteAllowlist.OPEN` 中，工作台能用；"规范检查接进审批页"用户 2026-12-03 定先不做，理由是要先有 DDL 转结构模型的解析器。

### 2.2 差距

按政务项目里规范检查实际发生的场景看：

1. **只能查已经建在库里的结构或模型文件，查不了 DDL 脚本。** 政务项目交付、上线评审、变更评审时，审的往往是开发方提交的建表脚本，
   而不是已经建好的库。现在要先在某个库里执行脚本才能查，评审方通常没有这样的库。审计版"规范检查接审批页"也卡在这里。
2. **一次只能查一个模式。** 一个政务系统常有多个模式（业务库、日志库、交换库），甲方要一份汇总的检查报告，现在只能分别查、分别导出。
3. **规范不感知"迁移目标"。** 国产化改造时最常问的是"这个 Oracle 库里的设计迁到达梦或金仓有没有问题"：目标库的保留字、标识符长度、
   不支持的类型。现在保留字、长度规则只按当前库的家族判断。
4. **整改要逐条做。** 政务库最常见的问题是缺表注释、缺字段注释，一查几百条。AI 补注释已有（设计器、文档导出），但不能从检查结果批量发起，
   也不能生成一份可执行的整改脚本。
5. **甲方给的规范是 Word 或 Excel。** 规范库只能导入 YAML。把一份几十条的甲方规范录进来，要逐条在界面里加人工条款。
6. **只查结构，不查 SQL 语句。** 用户把规范检查描述为"SQL / schema lint"。M7 设计时明确不查语句；开发规范里"禁止 `SELECT *`"、
   "UPDATE/DELETE 必须带 WHERE"一类条款现在只能人工确认。
7. **没有命令行入口。** 开发方想在提交前自查、在构建流水线里卡住不合规的脚本，现在做不到。审计版已有工单接口和 CI 示例，单机版没有。

## 3. 做深的范围

| 序号 | 任务 | 批次 | 大小 |
|---|---|---|---|
| T1 | DDL 脚本作为检查来源 | 先做 | L |
| T2 | 目标库适配规则：按迁移目标查保留字、名字长度、类型 | 先做 | M |
| T3 | 从检查结果批量补注释，生成整改脚本 | 先做 | M |
| T4 | 一次检查多个模式，出汇总报告 | 先做 | M |
| T5 | 从 Excel 导入甲方规范的条款 | 再做 | S |
| T6 | SQL 语句检查（少量高价值规则） | 再做 | L |
| T7 | 命令行检查，按结论给退出码 | 再做 | S |

### T1 DDL 脚本作为检查来源

**目标**：选一个 `.sql` 文件（或粘贴一段 DDL），选方言，直接出检查结果和报告，不需要任何数据库。

**用户看到的**：
- 发起检查的对话框（`LintStartDialog.tsx`）来源多一种"SQL 脚本"：选文件或粘贴文本，选方言（MySQL、PostgreSQL、Oracle、达梦、SQL Server、金仓、openGauss 等，按产品列出，内部映射到家族）。
- 结果页和现有一样；顶部多一行"解析"：识别的语句数、未识别的语句数（可展开看前几条和原因）。
- 未识别的语句不算失败。依赖存储信息的规则报无法判断（与模型来源相同）。
- 问题不能"打开表设计器"（没有库），只显示脚本中的行号。

**解析范围**（只认结构，不执行）：
- `CREATE TABLE`（列、类型、可空、默认值、自增/标识列、行内和表级的主键、唯一、外键、检查约束）、`ALTER TABLE … ADD [CONSTRAINT]`、
  `CREATE [UNIQUE] INDEX`、`COMMENT ON TABLE/COLUMN`、MySQL 建表语句里的 `COMMENT`、`CREATE SEQUENCE`、`CREATE VIEW`、
  `CREATE [OR REPLACE] PROCEDURE/FUNCTION/TRIGGER`（只记名字，供"禁止触发器"等规则用）。
- `DROP`、DML、`GRANT` 等跳过。脚本里出现多个模式时按模式分组。
- 类型文本交给方言层的类型解析（`crates/datluma-dialect/src/types.rs`）换算逻辑类型，与读库时一致。

**后端**：
- 新增 `crates/datluma-service/src/lint/ddl.rs`：用工作区已有的 `sqlparser`（0.63，已用于 `policy.rs`、`mask.rs`）按方言解析，组成 `Schema`；
  达梦用 Oracle 方言解析（与 811b1dc 的风险判定一致），金仓、openGauss 用 PG 方言。sqlparser 解析不了的 Oracle 存储子句（`TABLESPACE`、`STORAGE`、`PCTFREE` 等）
  先用语句拆分（`datluma-dialect` 的 `StreamSplitter`）切成单条，再去掉这些子句后解析；仍失败的记进"未识别"。
- `LintSource` 加 `Script { dialect, text | upload }`；记录保存脚本文本（上限 5 MB），以便重新检查和报告引用行号。
- 问题的对象位置加可选的 `line`。

**审计版**：解析器有了之后，"规范检查接审批页"可以做，但本轮不做（用户 2026-12-03 定）。只保证接口能被引擎复用。

**测试**：
- 单元：四种方言各一份覆盖上述语句的脚本，解析出的 `Schema` 做快照；Oracle 带存储子句的脚本；混入 DML、PL/SQL 块的脚本不报错。
- 对照：同一份脚本在 PG、MySQL、Oracle、达梦、SQL Server 实库执行后按连接来源检查，与按脚本来源检查的条款结论一致（存储类规则除外）。
  不一致的逐条记进笔记，修解析或注明原因。
- 真实脚本：从实库导出的 DDL（对象树"导出 DDL"）再按脚本检查，作为回归样本。

### T2 目标库适配规则

**目标**：检查一个源库（如 Oracle）时，同时回答"迁到某个国产库会不会出问题"。

**用户看到的**：
- 内置第四份规范"国产化适配"，参数里选目标库（达梦、金仓 Oracle 模式、金仓 PG 模式、openGauss、OceanBase MySQL 模式、OceanBase Oracle 模式、GBase 8a 等）。
  也可以把这几条条款复制进自己的规范。
- 条款：
  - 名字是目标库的保留字；
  - 名字超过目标库的标识符长度（达梦、SQL Server 128，PG 系 63 字节，Oracle 12.2 前 30 等，复用迁移的 `names.rs` 上限）；
  - 名字的大小写在目标库会被折叠成不同的写法（带引号的小写名迁到 Oracle 系，或带引号的大写名迁到 PG 系）；
  - 列类型在目标库没有对应、迁移时会有损或不支持（直接调用迁移的类型转换，`crates/datluma-dialect/src/migrate/types.rs`，把 `Lossy`、`Unsupported` 换成问题）；
  - 目标为非 Oracle 兼容库时：源库是 Oracle 系，NOT NULL 的字符列（空串语义差异，只提示）；
  - 使用了目标不支持的对象类型（同义词、包、物化视图等，按目标方言的能力表判断）。
- 问题的修改建议写目标库里的写法（例如"迁到达梦时用 `CHAR` 语义的 `VARCHAR(n CHAR)`"）。

**后端**：
- `datluma-lint` 的规则上下文 `Ctx` 加可选的目标方言（`Variant` + 版本），由规范参数给出；新规则文件 `crates/datluma-lint/src/rules/target.rs`。
- 保留字：现在 `datluma_dialect::ident::is_reserved_word` 按家族判断，金仓、openGauss、OceanBase 的保留字与所属家族不同的部分需要补进变体（只补测出来的，不追求全表）。
- 规则不连目标库。

**测试**：
- 单元：每条规则正反例；内置规范快照。
- 实库：Oracle 19c、SQL Server 2019、MySQL 8.0 的测试模式按"国产化适配"检查，目标分别选达梦、金仓、openGauss；
  把报"不会有问题"的表真的迁过去（迁移功能），验证没有因保留字、长度失败——以迁移结果反查规则的漏报。

### T3 批量补注释，生成整改脚本

**目标**：检查出"缺表注释""缺字段注释""注释等于字段名"后，一次补完，产出一份可审阅、可执行的整改脚本。

**用户看到的**：
- 结果页上这几条条款（`table.comment`、`column.comment`，以及注释等于字段名的问题）多一个"批量补注释…"。
- 对话框列出涉及的表，可勾选；"AI 推断"按每次 10 张表调用现有的 `AiTask::Comments`（只发结构，连接允许时带样例，规则不变），结果填进一个可编辑的表格（表、列、建议注释）；
  没配置 AI 时表格为空，可手填或粘贴。
- "生成脚本"：按方言生成 `COMMENT ON`（MySQL 系为 `ALTER TABLE … MODIFY COLUMN … COMMENT`，SQL Server 为 `sp_addextendedproperty`），
  可另存为 `.sql`，或在当前连接的新标签里打开（不自动执行，照常走执行确认和审计版拦截）。
- 来源是模型时，直接写回模型表文件（与设计器补注释相同，保存前预览）；来源是 DDL 脚本时只生成脚本。
- 再次检查后，用现有的两次结果对比看整改效果。

**后端**：注释语句的生成复用表设计器的 DDL 生成（`datluma-dialect` 的 `design` 模块里改注释的写法）；
新接口 `POST /api/lint/runs/{id}/comment-script`（`{items: [{table, column?, comment}]}` → 脚本文本）。

**前端**：`web/src/features/lint/` 新增 `CommentFixDialog.tsx`；AI 调用沿用 `features/ai/store.ts`。

**测试**：MySQL、PG、Oracle、达梦、SQL Server、金仓各生成一次脚本并在实库执行，重新检查后对应问题消失；AI 部分用本机 Ollama 走一遍。

### T4 一次检查多个模式

**用户看到的**：
- 发起检查时可多选模式（同一连接内），或在"检查记录"里勾选几次已有的检查合并出一份报告（可跨连接）。
- 汇总报告：封面加"检查范围"清单；先给每个模式一行的汇总表（表数、通过率、未通过条款数、问题数），再按模式分节，节内与现在的报告相同。
- Word、Excel、HTML、自查表都支持；自查表的"说明"列写明是哪个模式。

**后端**：
- 多选模式：一次任务依次检查，每个模式一条 `lint_runs` 记录，再加一条"批次"记录指向它们（`lint_batches`，本地库新表）。
- 合并报告：`report.rs` 的 `Report` 从单次记录扩展为记录列表；单次报告就是只有一条的情况，现有格式不变。
- 接口：`POST /api/lint/runs` 的来源允许 `schemas: [...]`；`GET /api/lint/report?runs=a,b,c&format=`。

**测试**：MySQL（两个库）、达梦（两个模式）各一次多选检查；跨连接合并 PG + 达梦两次记录；四种格式解压核对。

### T5 从 Excel 导入甲方规范（再做）

- 规范库"导入"支持 `.xlsx`：读第一张工作表，按列名认"分类、条款、级别（强制/建议/参考，或错误/警告/提示）、说明"，每行建一条人工条款。
- 导入后用户再在界面上给条款挂规则（已有能力）；不做自动匹配规则。
- 与导出的自查表格式互通：自查表导出再导入能得到同样的条款文字和级别。

### T6 SQL 语句检查（再做）

**目标**：只做开发规范里能从语法上判断、误报少的十条左右，挂在条款下，和结构规则同一套结论和报告。

- 候选规则：`SELECT *`；UPDATE、DELETE 没有 WHERE；`INSERT` 不写列名；`ORDER BY` 序号；隐式的笛卡尔积（FROM 多表无连接条件）；
  `WHERE` 中对列用函数（索引失效，只提示）；`LIKE '%…'` 前导通配；`OR` 连接不同列；子查询中的 `NOT IN`（空值陷阱）；Oracle 专有语法（`ROWNUM`、`(+)` 外连接、`DECODE`，迁移场景下提示）。
- 来源：SQL 文件（与 T1 共用"脚本"来源，结构语句走结构规则，其余语句走语句规则），以及编辑器中的当前脚本（右键"按规范检查"）。
- 解析用 `sqlparser`；解析不了的语句不报。
- 放再做的原因：规则选取需要用户确认是否符合他们的开发规范；而且与审计版的风险判定有重叠，要先定两边的边界。

### T7 命令行检查（再做）

- `datluma-server lint --ruleset <id|file.yaml> (--profile <连接> --schema <s> | --model <目录> | --script <file.sql> --dialect <d>) [--format docx|xlsx|html|checklist --out <file>]`。
- 退出码：0 无未通过条款；1 有级别为"错误"的未通过条款；2 运行失败。
- 输出一行汇总到标准输出，报告写文件。密码库模式下的限制与 MCP 相同。

## 4. 不做

- 用户写 SQL 或脚本的自定义规则（安全和跨库都难，M7 已定）；自动修复（只生成脚本，不自动执行）。
- 报告格式的细化（等用户提出具体要求）。
- 内置带海关字样或业务内容的规范（M7 已定：只取与业务无关的部分）；某个具体客户的规范作为定制交付。
- 需要扫全表的规则（低选择性索引等）默认开启。
- 存储过程、游标的编写规范；JDBC 配置规范。
- 本轮不把规范检查接进审计版审批页（用户 2026-12-03 定）。

## 5. 待用户决定

1. **T6 是否要做、优先级如何**：用户说的"SQL / schema lint"是否包含语句检查？若包含，候选规则是否合适，是否和审计版的风险规则合并为一套？
2. **T2 内置"国产化适配"规范**：作为第四份内置规范，还是只作为可选条款（用户复制进自己的规范才生效）？建议做成内置规范，目标库作为参数。

## 6. 文档

- 完成后写 `docs/notes/m7d-lint-deepening.md`：结构、与本文不一致的地方、验证。
- 接口文档补新接口和 `LintSource::Script`。
