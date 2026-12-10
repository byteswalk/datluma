// REST 接口客户端。接口说明见 docs/notes/m0-4b-api.md；页面与接口同源，路径都以 /api 开头。
// 请求都带上当前界面语言（REST 用 Accept-Language，WebSocket 用 lang 参数），后端按它输出错误和提示。

import type { Capabilities } from './capabilities'
import type { ClientError } from './crash'
import type { CellValue } from './exec'
import { currentLang, t } from './i18n'

export type DriverId = 'mysql' | 'postgres' | 'oracle' | 'dameng' | 'sqlserver' | 'informix' | 'db2' | 'h2' | 'sqlite' | 'jdbc'
export type Environment = 'none' | 'dev' | 'test' | 'prod'

/**
 * SQL Server 有库这一层（连接 → 库 → 架构）。界面上把库和架构合成一个 schema 字符串传递（对象树、数据标签等），
 * 请求后端时拆开：架构进路径，库进 `catalog` 参数。分隔符不会出现在库名中。
 */
export const CATALOG_SEP = '\u001f'

export function joinCatalog(catalog: string, schema: string): string {
  return `${catalog}${CATALOG_SEP}${schema}`
}

/** 全库查找的一条结果：`column` 为空时是表。 */
export interface SearchHit {
  table: string
  column: string | null
  comment: string | null
}

export function splitCatalog(schema: string): { catalog?: string; schema: string } {
  const i = schema.indexOf(CATALOG_SEP)
  return i < 0 ? { schema } : { catalog: schema.slice(0, i), schema: schema.slice(i + 1) }
}

/** 给人看的 schema：带库时写成 `库.架构`。 */
export function schemaLabel(schema: string): string {
  const s = splitCatalog(schema)
  return s.catalog === undefined ? s.schema : `${s.catalog}.${s.schema}`
}

/** 会话的"当前 schema"：SQL Server 是当前库（USE），其余是 schema。合成的 schema 取其中的库。 */
export function sessionSchema(schema: string): string {
  return splitCatalog(schema).catalog ?? schema
}

/**
 * 导出表数据的来源。SQL Server 的合成 schema（库不是连接的初始库）：导出在新连接上执行，按三段名写成查询。
 */
export function exportSource(
  schema: string,
  object: string,
  filter?: string,
  order?: { column: string; desc: boolean } | null,
): ExportSource {
  const s = splitCatalog(schema)
  if (s.catalog === undefined) return { data: { schema, object, filter, order } }
  const q = (n: string) => `[${n.replaceAll(']', ']]')}]`
  let sql = `SELECT * FROM ${q(s.catalog)}.${q(s.schema)}.${q(object)}`
  if (filter?.trim()) sql += ` WHERE (${filter})`
  if (order) sql += ` ORDER BY ${q(order.column)} ${order.desc ? 'DESC' : 'ASC'}`
  return { sql }
}

/**
 * 带 schema 的请求对象在发给后端前拆开合成的 schema：架构留在 `schema`，库放进 `catalog`（M6b 设计文档第 6 节）。
 * 不带库时原样返回。
 */
export function withCatalog<T extends { schema: string }>(x: T): T & { catalog?: string } {
  const s = splitCatalog(x.schema)
  return s.catalog === undefined ? x : { ...x, schema: s.schema, catalog: s.catalog }
}

/** 数据比对的一边：连接的一个 schema。 */
export interface DataSide {
  profile: string
  schema: string
}

export interface DataCompareRequest {
  source: DataSide
  target: DataSide
  /** 只比这些表（源表名）；为空时比两边同名的全部表。 */
  tables: string[]
  /** 从迁移结果打开时的迁移编号：比对结论写回迁移报告。 */
  migration?: string
}

export interface RowSample {
  kind: 'insert' | 'update' | 'delete'
  key: string
  columns: string[]
}

export interface TableDataDiff {
  source: string
  target: string
  source_rows: number
  target_rows: number
  inserts: number
  updates: number
  deletes: number
  note: string | null
  syncable: boolean
  ignored_columns: string[]
  samples: RowSample[]
}

export interface DataCompareResult {
  source: DataSide & { catalog?: string }
  target: DataSide & { catalog?: string }
  tables: TableDataDiff[]
}

export interface DataSyncRequest {
  compare: string
  tables: string[]
}

export interface DataSyncPreview {
  statements: number
  text: string
  truncated: boolean
  /** 在一个事务中执行（GBase 8a 逐条提交）。 */
  transactional: boolean
  denied: string | null
  confirm: string[]
}

/** 比对的一边：连接一侧拆开合成的 schema。 */
function compareSide(side: CompareSideRef): CompareSideRef {
  return side.kind === 'database' ? withCatalog(side) : side
}

function compareRequest(req: CompareRequest): CompareRequest {
  return { ...req, source: compareSide(req.source), target: compareSide(req.target) }
}

/** 迁移方案的两端拆开合成的 schema（保存的方案文件中库和架构也分开存）。 */
export function planEnds(plan: MigrationPlan): MigrationPlan {
  return { ...plan, source: withCatalog(plan.source), target: withCatalog(plan.target) }
}

/** 从库反向生成模型：SQL Server 的几个架构必须在同一个库中（模型中的 schema 不带库）。 */
function reverseRequest(req: ReverseRequest): ReverseRequest & { catalog?: string } {
  const parts = req.schemas.map(splitCatalog)
  const catalogs = new Set(parts.map((s) => s.catalog))
  if (catalogs.size > 1) throw new Error(t('model.dialog.oneCatalog'))
  const catalog = parts[0]?.catalog
  return { ...req, schemas: parts.map((s) => s.schema), ...(catalog === undefined ? {} : { catalog }) }
}

/** 规范检查：连接一侧拆开合成的 schema，否则读到的是空结构。 */
export function lintRequest(req: LintRequest): LintRequest {
  return req.source.kind === 'database' ? { ...req, source: withCatalog(req.source) } : req
}

function documentRequest(req: DocumentRequest): DocumentRequest {
  return req.source.kind === 'database' ? { ...req, source: withCatalog(req.source) } : req
}

/** 服务端的错误对象（datluma_core::Error），按 kind 区分。 */
export interface ErrorBody {
  kind: string
  message?: string
  code?: string
  position?: number | null
  what?: string
  reason?: string
  hint?: string
}

export class ApiError extends Error {
  readonly status: number
  readonly body: ErrorBody

  constructor(status: number, body: ErrorBody) {
    super(errorText(body))
    this.status = status
    this.body = body
  }
}

/** 把错误对象转成给用户看的一句话，与服务端 Display 的措辞一致（细节文字已由服务端按当前语言给出）。 */
export function errorText(e: ErrorBody): string {
  const v = { message: e.message ?? '', code: e.code ?? '', hint: e.hint ?? '', what: e.what ?? '', reason: e.reason ?? '' }
  switch (e.kind) {
    case 'connect':
      return t('common.error.connect', v)
    case 'auth':
      return t('common.error.auth', v)
    case 'sql':
      return t('common.error.sql', v)
    case 'timeout':
      return t('common.error.timeout')
    case 'cancelled':
      return t('common.error.cancelled')
    case 'driver_unavailable':
      return t('common.error.driver_unavailable', v)
    case 'invalid':
      return t('common.error.invalid', v)
    case 'not_found':
      return t('common.error.not_found', v)
    case 'busy':
      return t('common.error.busy', v)
    case 'locked':
      return t('common.error.locked')
    case 'denied':
      return t('common.error.denied', v)
    case 'ticket_required':
      return t('common.error.ticket_required', v)
    case 'internal':
      return t('common.error.internal', v)
    default:
      return JSON.stringify(e)
  }
}

export interface DriverStatus {
  id: DriverId
  name: string
  compiled: boolean
  available: boolean
  needs_native_lib: boolean
  lib_dir: string | null
  suggested_lib_dir: string | null
  hint: string | null
}

export interface ProfileInput {
  name: string
  driver: DriverId
  host: string
  port: number
  user: string
  database?: string | null
  options?: Record<string, string>
  environment?: Environment
  color?: string | null
  connect_timeout_secs?: number
  /** 新建连接时选的产品（如 kingbase）；没有时按驱动显示。连上后以识别出的变体为准。 */
  product?: string | null
}

export interface Profile extends ProfileInput {
  id: string
  /** 上次连接成功时识别出的数据库变体（如 kingbase），没连接过时为空。 */
  variant?: string | null
  /** 所在分组（一层文件夹），不在分组里时为空。 */
  folder?: string | null
}

export interface ServerSummary {
  product: string
  version: string
  variant: string
  variant_name: string
  version_code: number | null
  /** 兼容模式：人大金仓、openGauss 可能是 oracle。 */
  compat: Compat
  /** 探测到的兼容模式名（人大金仓的 database_mode、openGauss 当前库的 DBCOMPATIBILITY）。 */
  mode: string | null
  /** 模式名不在已适配的范围内（如 openGauss 的 B 模式）。 */
  unadapted_mode: boolean
  /** 走 SSH 隧道时 SSH 服务器的指纹（SHA256）。 */
  ssh_fingerprint?: string
}

/** 导入连接时选的文件，内容 base64 编码。 */
export interface UploadedFile {
  name: string
  content: string
}

/** 导入连接的预览行（不含密码）。 */
export interface ImportPreviewRow {
  index: number
  name: string
  source_type: string
  driver: DriverId | null
  product: string | null
  host: string
  port: number
  user: string
  database: string | null
  ssh: boolean
  has_password: boolean
  /** 不能导入的原因。 */
  skip: string | null
  /** 和已有连接重名，已加后缀。 */
  renamed: boolean
}

export interface ImportOutcome {
  created: Profile[]
  /** [导入后的名字, 原因] */
  failed: [string, string][]
}

/** mysql：通用 JDBC 的驱动用反引号括名字（MySQL、Hive、Spark 等）。 */
export type Compat = 'native' | 'oracle' | 'sqlserver' | 'mysql'

export interface SecretStatus {
  backend: 'keyring' | 'vault'
  vault_initialized: boolean
  unlocked: boolean
}

export interface SessionInfo {
  id: number
  profile_id: string
  variant: string
  compat: Compat
  autocommit: boolean
  in_transaction: boolean
  busy: boolean
  broken: boolean
  /** 当前 schema（MySQL 系为当前库）；读不到时为 null。 */
  schema: string | null
}

/** schema 列表中的一项。 */
export interface SchemaInfo {
  name: string
  /** 数据库自带的系统 schema，界面默认折叠到「系统」分组。 */
  is_system: boolean
}

/** 对象树里的表、视图、物化视图节点。 */
export interface ObjectInfo {
  name: string
  comment: string | null
}

export type ObjectKind = 'tables' | 'views' | 'materialized_views'

export interface ColumnInfo {
  name: string
  ordinal: number
  data_type: { native: string; logical: unknown }
  nullable: boolean
  default: string | null
  comment: string | null
  auto_increment?: boolean
  generated?: string | null
}

/** 表明细（只列出对象树用到的字段）。 */
export interface TableInfo {
  name: string
  comment: string | null
  columns: ColumnInfo[]
  primary_key: { name: string | null; columns: string[] } | null
  uniques?: { name: string | null; columns: string[] }[]
}

/** 查看 DDL 的对象种类（M1c2）。 */
export type DdlKind =
  | 'table'
  | 'view'
  | 'materialized_view'
  | 'sequence'
  | 'function'
  | 'procedure'
  | 'package'
  | 'package_body'
  | 'synonym'

/** 生成 SQL、数据标签的对象种类：视图和物化视图只能生成 SELECT。 */
export type TargetKind = 'table' | 'view' | 'materialized_view'

export type GenerateKind = 'select' | 'insert' | 'update' | 'delete' | 'join'

/** 表的一个外键关系：out 为本表引用的表，in 为引用本表的表（同一 schema）。 */
export interface Relation {
  direction: 'out' | 'in'
  name: string | null
  schema: string
  table: string
  local_columns: string[]
  other_columns: string[]
}

export interface GenerateParams {
  object: string
  objectKind: TargetKind
  kind: GenerateKind
  /** 关联查询只连接这张表；不给时连接本表引用的全部表。 */
  ref?: { schema: string; table: string }
}

export interface DataSqlParams {
  object: string
  filter?: string
  order?: { column: string; desc: boolean } | null
  count?: boolean
}

/** 导出格式（M1c3）。 */
export type ExportFormat = 'csv' | 'xlsx' | 'insert' | 'json'

/** 导出选项；只有对应格式用到的字段起作用。 */
export interface ExportOptions {
  delimiter: ',' | '\t' | ';'
  header: boolean
  bom: boolean
  null_text: string
  table: string
  rows_per_insert: number
}

/** 导出什么：一条查询语句，或数据标签的对象。 */
export type ExportSource =
  | { sql: string }
  | { data: { schema: string; object: string; filter?: string; order?: { column: string; desc: boolean } | null } }

export interface ExportRequest {
  profile_id: string
  source: ExportSource
  format: ExportFormat
  options: ExportOptions
  /** 桌面版"另存为"选出的路径；浏览器模式不给。 */
  path: string | null
  file_name: string
}

export interface ExportStatus {
  id: string
  state: 'running' | 'done' | 'failed' | 'cancelled'
  rows: number
  warnings: { lob_truncated: number; cell_truncated: number }
  error: ErrorBody | null
  file_name: string
  path: string | null
}

/** 表数据编辑的一个改动（M2a）；值的格式同结果集。 */
export type RowChange =
  | { kind: 'update'; key: Record<string, CellValue>; original: Record<string, CellValue>; values: Record<string, CellValue> }
  | { kind: 'insert'; values: Record<string, CellValue> }
  | { kind: 'delete'; key: Record<string, CellValue> }

export interface ChangeSet {
  /** 可以是合成的 schema（SQL Server），请求时拆出库。 */
  schema: string
  table: string
  changes: RowChange[]
}

/** 改动集发给后端时拆出库（SQL Server）。 */
function changeBody(set: ChangeSet) {
  const s = splitCatalog(set.schema)
  return { ...set, schema: s.schema, catalog: s.catalog ?? null }
}

/** 要读完整内容的单元格：表、列、行标识。 */
export interface CellRef {
  schema: string
  table: string
  column: string
  key: Record<string, unknown>
}

/** 改动集的执行结果：失败时已整体回滚，`failed.index` 是失败的改动序号。 */
export interface ApplyOutcome {
  applied: number
  failed: { index: number; error: ErrorBody } | null
}

/** 一条运维查询（M1c3）。 */
export type PrincipalKind = 'user' | 'role' | 'login' | 'group'
export type GrantScope = 'global' | 'database' | 'schema' | 'object' | 'column'
export type EffectiveState = 'allowed' | 'denied' | 'conditional'
export type PrivNote = 'needs_set_role' | 'not_default_role' | 'public_grant' | 'implicit' | 'any_privilege' | 'partial_revokes' | 'deny_override' | 'host_wildcard'

export interface Principal {
  id: string
  name: string
  host: string | null
  kind: PrincipalKind
  level: 'server' | 'database'
  can_login: boolean | null
  locked: boolean | null
  expires_at: string | null
  builtin: boolean
  attrs: [string, string][]
}

export interface Membership {
  member: string
  role: string
  admin_option: boolean
  inherits: boolean | null
  default_role: boolean | null
}

export interface PrivilegeGrant {
  grantee: string
  scope: GrantScope
  target: { database: string | null; schema: string | null; object_kind: string | null; object: string | null; column: string | null }
  privilege: string
  effect: 'grant' | 'deny' | 'implicit'
  grantable: boolean
  grantor: string | null
}

export interface EffectivePrivilege {
  grant: PrivilegeGrant
  via: string[]
  state: EffectiveState
  notes: PrivNote[]
}

export interface ObjectAccess {
  principal: string
  privilege: EffectivePrivilege
}

/** 读到的范围。`missing` 是后端按请求语言给出的文字。 */
export type Coverage = { state: 'complete' } | { state: 'partial'; missing: string[] }

export interface PrivCaps {
  write: boolean
  os_accounts: boolean
  lock: boolean
  roles: boolean
  role_password: boolean
  host: boolean
  drop_cascade: boolean
  global_grant: boolean
  database_grant: boolean
  schema_grant: boolean
  /** 新建用户时能指定默认表空间并授予角色（Oracle、达梦）。 */
  user_storage: boolean
  /** 还能指定临时表空间和配额（Oracle）。 */
  user_temp_quota: boolean
}

/** 新建用户时的表空间、配额和角色（`PrivCaps.user_storage` 为真时才能给）。 */
export interface UserOptions {
  default_tablespace?: string | null
  temporary_tablespace?: string | null
  unlimited_quota?: boolean
  roles?: string[]
}

/** 对象树上新建、删除库或模式。 */
export type NamespaceChange =
  | { op: 'create_database'; name: string; charset?: string | null; collation?: string | null }
  | { op: 'create_schema'; name: string; owner?: string | null }
  | { op: 'drop_database'; name: string }
  | { op: 'drop_schema'; name: string }

/** 连接上能新建、删除什么。`schema` 在 SQL Server 上指库里的架构。 */
export interface NamespaceCaps {
  database: boolean
  schema: boolean
  charset: boolean
  owner: boolean
  owner_required: boolean
}

export interface NamespacePreview {
  statements: string[]
  profile_name: string
  production: boolean
  confirm_name: string | null
  /** 删除时里面还有多少张表；读不到时为 null。 */
  tables: number | null
  confirm: string[]
}

/** 表空间。大小是字节，读不到时为 null；PG 只有已用大小。 */
export interface Tablespace {
  name: string
  kind: string | null
  total: number | null
  used: number | null
}

/** 界面上可勾选的常用权限：对象（表、视图）、模式级、库级、全局。某级为空表示没有这一级。 */
export interface PrivCatalog {
  object: string[]
  schema: string[]
  database: string[]
  global: string[]
}

export interface PrivilegeOverview {
  principals: Principal[]
  memberships: Membership[]
  public: string[]
  caps: PrivCaps
  catalog: PrivCatalog
  coverage: Coverage
}

export interface PrincipalRef {
  name: string
  host: string | null
  kind: Principal['kind']
  level: Principal['level']
}

/** 修改账号和权限的操作。密码只随请求发送，不进前端的任何存储。 */
export type PrivChange =
  | { op: 'create_user'; name: string; host?: string; password: string; options?: UserOptions }
  | { op: 'create_role'; name: string; level: Principal['level']; password?: string }
  | { op: 'drop'; principal: PrincipalRef; cascade?: boolean }
  | { op: 'set_password'; principal: PrincipalRef; password: string }
  | { op: 'set_locked'; principal: PrincipalRef; locked: boolean }
  | { op: 'grant'; grantee: PrincipalRef; scope: GrantScope; target: PrivilegeGrant['target']; privilege: string; with_grant?: boolean }
  | { op: 'revoke'; grantee: PrincipalRef; scope: GrantScope; target: PrivilegeGrant['target']; privilege: string; grantable?: boolean; grantor?: string | null }
  | { op: 'add_role'; member: PrincipalRef; role: PrincipalRef; admin?: boolean }
  | { op: 'remove_role'; member: PrincipalRef; role: PrincipalRef }
  | { op: 'set_default_role'; member: PrincipalRef; role: PrincipalRef | null }

export interface PrivPreview {
  statements: string[]
  profile_name: string
  production: boolean
  confirm_name: string | null
  own_account: boolean
  owned: string[]
  confirm: string[]
}

export interface PrivApplyResult {
  done: string[]
  failed: string | null
  error: string | null
}

export interface PrincipalPrivileges {
  direct: PrivilegeGrant[]
  effective: EffectivePrivilege[]
  coverage: Coverage
}

export interface ObjectAccessReport {
  access: ObjectAccess[]
  coverage: Coverage
}

export interface OpsQuery {
  key: string
  name: string
  category: 'session' | 'lock' | 'storage' | 'sql'
  sql: string
}

export interface SequenceInfo {
  name: string
}

export interface RoutineInfo {
  name: string
  kind: 'procedure' | 'function' | 'package' | 'package_body'
}

export interface SynonymInfo {
  name: string
  target_schema: string | null
  target_name: string
  db_link: string | null
}

/** 一条执行历史（M1c1）。 */
export interface HistoryItem {
  id: number
  /** 执行开始时间，Unix 毫秒。 */
  at: number
  profile_id: string
  /** 执行时的连接名（连接删除后仍能显示）。 */
  profile_name: string
  driver: DriverId
  variant: string | null
  schema: string | null
  sql: string
  elapsed_ms: number | null
  /** 查询取回的行数，或增删改影响的行数。 */
  rows: number | null
  /** 失败、被拒绝或被取消时的错误文字；成功时为 null。 */
  error: string | null
  /** 来源：没有为在 DATLUMA 里执行，`mcp` 为智能体通过 MCP 执行。 */
  source?: string
}

export interface HistoryParams {
  q?: string
  profile?: string
  failed?: boolean
  /** 上一页最后一条的 id。 */
  before?: number
  limit?: number
}

export type FavoriteKind = 'folder' | 'item'

/** 收藏的文件夹或 SQL（M1c1）。 */
export interface Favorite {
  id: string
  parent_id: string | null
  kind: FavoriteKind
  name: string
  sql: string | null
  note: string | null
  driver: DriverId | null
  variant: string | null
  /** 同一文件夹内的次序。 */
  position: number
  created_at: number
  updated_at: number
}

export interface NewFavorite {
  parent_id: string | null
  kind: FavoriteKind
  name: string
  sql?: string
  note?: string
  driver?: DriverId
  variant?: string | null
}

export interface FavoritePatch {
  name?: string
  sql?: string
  /** 空字符串清除说明。 */
  note?: string
  move?: { parent_id: string | null; position: number }
}

/** 逻辑类型（datluma_core::LogicalType 的 JSON，按 kind 区分）。 */
export type LogicalType =
  | { kind: 'bool' | 'text' | 'blob' | 'date' | 'interval' | 'json' | 'uuid' | 'other' }
  | { kind: 'int' | 'u_int' | 'float'; bits: number }
  | { kind: 'decimal'; precision: number | null; scale: number | null }
  | { kind: 'char' | 'var_char' | 'binary' | 'var_binary'; len: number | null }
  | { kind: 'time'; precision: number | null }
  | { kind: 'timestamp'; tz: boolean; precision: number | null }

/** 导入、执行 SQL 文件的文件来源（M2b）：上传的文件，或桌面版的本机路径。 */
export type FileSource = { upload: string } | { path: string }

export interface UploadInfo {
  id: string
  name: string
  size: number
}

export type TextEncoding = 'auto' | 'utf8' | 'gbk'

export interface FileOptions {
  format: 'csv' | 'excel'
  encoding?: TextEncoding
  /** CSV 的分隔符；不给时自动判断。 */
  delimiter?: string | null
  header?: boolean
  sheet?: string | null
}

export interface FilePreview {
  columns: string[]
  rows: CellValue[][]
  /** 按前 1000 行推断的类型。 */
  types: LogicalType[]
  warnings: { ragged_rows: number; bad_encoding: number; error_cells: number }
  sheets: string[]
  encoding: string | null
  delimiter: string | null
}

export interface NewTable {
  columns: { name: string; logical: LogicalType; nullable: boolean }[]
  primary_key: string[]
}

export type WriteMode = 'append' | 'replace' | 'upsert'

/** 测试数据一列的生成方式（datluma_service::Generator）。 */
export type FakeGenerator =
  | { kind: 'skip' | 'null' | 'bool' | 'name' | 'email' | 'phone' | 'city' | 'address' | 'company' | 'uuid' }
  | { kind: 'fixed'; value: string }
  | { kind: 'sequence'; start: number; step: number }
  | { kind: 'int_range'; min: number; max: number }
  | { kind: 'decimal_range'; min: number; max: number; scale: number }
  | { kind: 'text'; min_len: number; max_len: number }
  | { kind: 'date_range'; from: string; to: string }
  | { kind: 'date_time_range'; from: string; to: string }
  | { kind: 'pick'; values: string[] }
  | { kind: 'regex'; pattern: string }
  | { kind: 'id_card'; from: string; to: string }
  | { kind: 'credit_code' | 'landline' | 'post_code' }
  | { kind: 'region' | 'gender' | 'ethnic'; name: boolean }
  | { kind: 'char_date'; from: string; to: string; format: CharDateFormat }
  | { kind: 'query'; sql: string }
  /** 引用父表（只用于多表生成）。 */
  | { kind: 'reference'; table: string; column: string }

/** 字符型日期的格式。 */
export type CharDateFormat = 'yyyymmdd' | 'yyyy-mm-dd' | 'yyyymmddhhmiss' | 'yyyy-mm-dd hh:mi:ss'

export interface FakeColumn {
  name: string
  gen: FakeGenerator
  /** 空值比例 0–100，只对可空的列有效。 */
  null_ratio?: number
}

/** 多表生成的建议：外键列为引用父表，`parents` 是它引用的表。 */
export interface FakeBatchSuggestion {
  table: string
  columns: FakeColumn[]
  parents: string[]
}

export interface FakeBatchRequest {
  profile_id: string
  schema: string
  tables: { table: string; rows: number; columns: FakeColumn[] }[]
}

export interface FakeRequest {
  profile_id: string
  schema: string
  table: string
  rows: number
  columns: FakeColumn[]
}

/** 备份恢复用的数据库自带工具（`GET /profiles/{id}/backup/tools`）。 */
export interface BackupToolInfo {
  name: string
  /** 找到的位置；null 为没找到。 */
  path: string | null
}

export interface BackupTools {
  /** 不支持的数据库为 null。 */
  kit: 'mysql' | 'postgres' | 'kingbase' | 'opengauss' | 'dameng' | 'sqlite' | null
  dump: BackupToolInfo | null
  restore: BackupToolInfo | null
  tool_dir: string | null
  extension: string | null
  data_only: boolean
  /** 只能整个文件（SQLite，程序内完成，不用外部工具）。 */
  whole_file: boolean
}

export type BackupContent = 'all' | 'schema' | 'data'

export interface BackupRequest {
  profile_id: string
  schema: string
  content: BackupContent
  /** 桌面版：写到这个路径；浏览器模式为 null，结束后下载。 */
  path: string | null
  file_name: string
  /** 只备份这些表；不给或空为整个模式。 */
  tables?: string[]
}

/** 一条备份记录（`GET /backups`）。 */
export type ArchiveStage = 'copy' | 'verify' | 'done'

export interface ArchiveProgress {
  record: string
  stage: ArchiveStage
  copied: number
  verified: number
  deleted: number
}

/** 历史数据归档（备份做深 T5）。`filter` 是源库写法的 WHERE 条件；schema 是界面中合成的（SQL Server 带库）。 */
export interface ArchiveRequest {
  source: MigrationEnd
  table: string
  filter: string
  target: MigrationEnd
  target_table: string
  delete: boolean
  delete_batch: number
  batch_size: number
}

export interface ArchiveRecord {
  id: string
  created_at: number
  updated_at: number
  request: ArchiveRequest
  source_name: string
  target_name: string
  stage: ArchiveStage
  migration: string | null
  copied: number
  verified: number
  deleted: number
  elapsed_ms: number
  error: string | null
  running: boolean
}

export interface BackupRun {
  id: string
  at: number
  profile_id: string
  profile_name: string
  driver: string
  schema: string
  tables: string[]
  content: BackupContent
  /** 本机文件；作为下载给出的备份为 null。 */
  path: string | null
  file_name: string
  size: number | null
  sha256: string | null
  tool: string | null
  elapsed_ms: number
  error: string | null
  origin: 'ui' | 'cli'
  /** 文件已按保留份数清理。 */
  cleaned: boolean
}

export type BackupCheck = 'same' | 'changed' | 'missing' | 'no_file'

export interface RestoreRequest {
  profile_id: string
  schema: string
  source: FileSource
}

export interface FakePreview {
  columns: string[]
  rows: (string | null)[][]
}

export interface ImportRequest {
  profile_id: string
  source: FileSource
  file: FileOptions
  schema: string
  table: string
  /** 新建表；不给时导入到已有表。 */
  create: NewTable | null
  /** 文件第 source 列（从 0 开始）写入表的 target 列。 */
  mapping: { source: number; target: string }[]
  mode: WriteMode
  transaction: 'whole' | 'batch'
  batch_size: number
  on_error: 'stop' | 'skip'
  empty_as_string: boolean
}

export interface SqlFileRequest {
  profile_id: string
  source: FileSource
  encoding: TextEncoding
  schema: string | null
  continue_on_error: boolean
  transaction: boolean
}

/** 结构迁移（M5a）：迁移的一端。 */
export interface MigrationEnd {
  profile: string
  /** 界面中为合成的 schema（SQL Server 带库），请求和保存时拆成 `catalog` + `schema`。 */
  schema: string
  catalog?: string
  /** 只给数据库类型、不连库的目标（只能出评估报告）；键见 `MIGRATION_TYPES`。 */
  db_type?: string
}

/** 迁移评估报告的请求。 */
export interface AssessmentRequest {
  plan: MigrationPlan
  format: 'docx' | 'xlsx'
  output?: string
}

export type NameCase = 'keep' | 'lower' | 'upper'
export type ExistingAction = 'skip' | 'recreate' | 'missing_only' | 'append' | 'replace'
/** 迁移的模式（M5b）：结构和数据、只迁结构、只迁数据。 */
export type MigrationMode = 'all' | 'structure' | 'data'

/** 迁数据的选项（M5b）。 */
export interface DataOptions {
  batch_size: number
  parallel: number
  on_error: 'stop' | 'skip'
  /** 每张表抽样比对的行数，0 为不抽样。 */
  sample: number
}

/** 一列的覆盖：`default` 为空串表示不要默认值；`accept` 确认把不认识的类型按文本迁移。 */
export interface ColumnOverride {
  name?: string
  type?: string
  default?: string
  expression?: string
  skip?: boolean
  accept?: boolean
}

export interface TableOverride {
  name?: string
  skip?: boolean
  columns?: Record<string, ColumnOverride>
  /** 源检查约束名 → 目标表达式，空串表示不迁。 */
  checks?: Record<string, string>
  /** 迁数据时的过滤条件（源库写法）。 */
  filter?: string
  /** 只迁结构不迁数据。 */
  structure_only?: boolean
}

export interface MigrationSettings {
  options: { name_case: NameCase | null; comments: boolean; checks: boolean }
  type_rules: { source: string; target: string }[]
  tables: Record<string, TableOverride>
  sequences: Record<string, { name?: string; skip?: boolean }>
}

/** 迁移方案：可另存为 JSON 再打开。`tables`、`sequences` 为 null 时迁移全部。 */
export interface MigrationPlan {
  source: MigrationEnd
  tables: string[] | null
  sequences: string[] | null
  target: MigrationEnd
  mode: MigrationMode
  settings: MigrationSettings
  data: DataOptions
  existing: Record<string, ExistingAction>
}

export type MigrationPhase = 'structure' | 'data' | 'constraints' | 'sequences' | 'verify' | 'done'

export interface MigrationVerify {
  source_rows: number
  target_rows: number
  expected_rows: number
  sampled: number
  mismatches: { key: string; column: string; source: string; target: string }[]
}

/** 任务状态中的迁移进度：每张要迁数据的表。 */
export interface MigrationProgress {
  record: string
  phase: MigrationPhase
  tables: {
    source: string
    target: string
    state: 'pending' | 'copying' | 'done' | 'failed' | 'skipped'
    rows: number
    skipped: number
    estimate: number | null
    elapsed_ms: number
    /** 每秒行数 */
    rate: number | null
    remaining_ms: number | null
    error: string | null
    verify: MigrationVerify | null
  }[]
  /** 整体剩余时间（按正在搬运的表的合计速度） */
  remaining_ms: number | null
}

/** 没有完成的迁移。 */
export interface MigrationSummary {
  id: string
  created_at: number
  updated_at: number
  source: string
  target: string
  phase: MigrationPhase
  tables_done: number
  tables_total: number
  running: boolean
  /** 数据已迁完，只剩未迁移对象没处理完。 */
  finished: boolean
  objects_open: number
}

/** 未迁移对象工作台（迁移做深 T2）。 */
export type ObjectState = 'pending' | 'converted' | 'done' | 'failed' | 'ignored'
export interface ObjectWork {
  kind: string
  name: string
  table?: string
  source: string | null
  sql: string | null
  state: ObjectState
  error: string | null
  reason: string | null
}
export interface ObjectsView {
  record: string
  source: string
  target: string
  can_try: boolean
  objects: ObjectWork[]
}
export interface ObjectKey {
  kind: string
  name: string
}

export type NoteLevel = 'info' | 'lossy' | 'unsupported'

export interface MigrationNote {
  kind: 'table' | 'sequence'
  object: string
  column?: string
  item?: string
  level: NoteLevel
  message: string
}

export interface MigrationSequence {
  name: string
  start: string | null
  increment: string | null
  min_value: string | null
  max_value: string | null
  cycle: boolean
  cache: number | null
}

export interface MigrationStatement {
  phase: 1 | 2
  kind: 'drop_table' | 'sequence' | 'create_table' | 'comment' | 'index' | 'unique' | 'check' | 'foreign_key'
  object: string
  requires: string[]
  sql: string
}

export interface MigrationPreview {
  source_variant: string
  target_variant: string
  source_tables: DesignTableModel[]
  source_sequences: MigrationSequence[]
  draft: {
    tables: { source: string; target: DesignTableModel; columns: { source: string; target: string | null }[]; exists: boolean }[]
    sequences: { source: string; target: MigrationSequence; exists: boolean }[]
    notes: MigrationNote[]
  }
  /** 不迁移的对象（视图、例程、触发器、同义词）。 */
  /** 不迁移的对象；触发器带定义。 */
  others: { kind: string; name: string; table?: string; definition?: string | null }[]
  statements: MigrationStatement[]
  text: string
  /** 不能开始的原因。 */
  problems: string[]
  denied: string | null
  confirm: string[]
}

export interface TaskStatus {
  id: string
  kind: 'import' | 'sql_file' | 'design' | 'reverse' | 'sync' | 'document' | 'migrate' | 'lint' | 'backup' | 'restore' | 'data_compare' | 'fake' | 'archive'
  state: 'running' | 'confirm' | 'done' | 'failed' | 'cancelled'
  phase: 'preparing' | 'scanning' | 'creating' | 'clearing' | 'writing' | 'executing' | 'finished'
  progress: {
    read: number
    total: number
    rows_read: number
    rows_written: number
    rows_skipped: number
    statements_done: number
    statements_total: number
    statements_failed: number
    affected: number
  }
  warnings: number
  error: ErrorBody | null
  error_line: number | null
  committed_line: number | null
  failures: { index: number; line: number; error: ErrorBody; text: string }[]
  confirm: { items: { line: number; text: string; reason: string }[]; more: number } | null
  report: string | null
  /** 表设计器：失败后没有执行的语句。 */
  remaining: string | null
  /** 反向生成：生成并打开的模型的编号。 */
  model: string | null
  /** 迁移（M5b）：当前步骤和每张表的进度。 */
  migration: MigrationProgress | null
  /** 规范检查（M7a）：检查记录的编号。 */
  lint_run: string | null
  /** 历史数据归档：记录编号、阶段、各阶段行数（搬运阶段的按表进度在 migration）。 */
  archive?: ArchiveProgress | null
}

/** 设计规范检查（M7a）。 */
export type LintSeverity = 'error' | 'warning' | 'info'
export type LintVerdict = 'pass' | 'fail' | 'unknown' | 'manual' | 'not_applicable'
export type LintSection =
  | 'naming'
  | 'table'
  | 'primary_key'
  | 'column'
  | 'index'
  | 'constraint'
  | 'consistency'
  | 'distribution'
  | 'design'
  | 'sql'

export interface LintRuleRef {
  id: string
  params?: Record<string, unknown>
  databases?: string[]
}

export interface LintClause {
  id: string
  section: LintSection
  text: string
  enabled: boolean
  severity: LintSeverity
  manual_note?: string | null
  rules?: LintRuleRef[]
}

export interface LintRuleset {
  id: string
  name: string
  builtin: boolean
  clauses: LintClause[]
  exceptions?: LintException[]
}

/** 例外：某个对象不适用某条条款。 */
export interface LintException {
  clause: string
  object: string
  reason: string
}

export interface LintRulesetSummary {
  id: string
  name: string
  builtin: boolean
  modified: boolean
  clause_count: number
}

export interface LintParamInfo {
  key: string
  kind: 'number' | 'text' | 'list' | 'choice'
  default: unknown
  choices?: string[]
}

export interface LintRuleInfo {
  id: string
  params: LintParamInfo[]
}

export interface LintIssue {
  object: string
  table?: string | null
  message: string
  suggestion?: string | null
}

export interface LintWaivedIssue extends LintIssue {
  reason: string
}

export interface LintReview {
  verdict: LintVerdict
  note: string
}

export interface LintClauseResult {
  clause: string
  verdict: LintVerdict
  reason?: string | null
  issues: LintIssue[]
  waived?: LintWaivedIssue[]
  review?: LintReview | null
}

export interface LintClauseMeta {
  id: string
  section: LintSection
  text: string
  severity: LintSeverity
}

export interface LintRun {
  id: string
  created_at: number
  target: string
  ruleset_id: string
  ruleset_name: string
  family: string
  /** 检查来源；早期记录没有。 */
  source?: LintSource | null
  /** 模型目录，来源是模型时才有。 */
  model_path?: string | null
  /** 检查到的表数；早期记录没有。 */
  table_count?: number | null
  /** 一次检查多个模式时的批次编号。 */
  batch?: string | null
  /** 脚本来源的解析概况和各表所在行。 */
  script?: LintScriptInfo | null
  clauses: LintClauseMeta[]
  results: LintClauseResult[]
}

/** 设计器实时提示里未通过的一条条款。 */
export interface LintTableHit {
  clause: string
  text: string
  severity: LintSeverity
  issues: LintIssue[]
}

export interface LintRunSummary {
  id: string
  created_at: number
  target: string
  ruleset_name: string
  batch?: string | null
}

/** 检查对象：模型或连接的一个 schema，或一段 DDL 脚本。 */
export type LintSource =
  | { kind: 'model'; model: string; schema: string }
  | { kind: 'database'; profile: string; catalog?: string | null; schema: string }
  | { kind: 'script'; dialect: string; name: string; text: string }

export interface LintRequest {
  ruleset: string
  source: LintSource
  /** 连接来源时一次检查多个模式。 */
  schemas?: string[]
}

export interface LintScriptFailure {
  line: number
  text: string
  error: string
}

export interface LintScriptInfo {
  parse: { statements: number; recognized: number; skipped: number; failed_count: number; failed: LintScriptFailure[] }
  /** 表名 → 建表语句所在行。 */
  lines: Record<string, number>
}

/** 批量补注释的一条：`column` 为空时是表注释。 */
export interface LintCommentFix {
  table: string
  column?: string | null
  comment: string
}

export interface LintCommentScript {
  script: string
  statements: number
  applied: number
  missing: string[]
}

/** 表设计器（M3）：与后端结构模型一致的完整表结构。 */
export interface DesignColumn {
  name: string
  ordinal: number
  data_type: { native: string; logical: unknown }
  nullable: boolean
  default: string | null
  comment: string | null
  auto_increment: boolean
  generated: string | null
}

export interface DesignKey {
  name: string | null
  columns: string[]
}

export interface DesignCheck {
  name: string | null
  expression: string
}

export interface DesignForeignKey {
  name: string | null
  columns: string[]
  ref_schema: string | null
  ref_table: string
  ref_columns: string[]
  on_delete: string | null
  on_update: string | null
}

export interface DesignIndex {
  name: string
  columns: { name: string; descending: boolean }[]
  unique: boolean
  method: string | null
}

export interface DesignTableModel {
  name: string
  comment: string | null
  columns: DesignColumn[]
  primary_key: DesignKey | null
  uniques: DesignKey[]
  foreign_keys: DesignForeignKey[]
  checks: DesignCheck[]
  indexes: DesignIndex[]
  triggers: unknown[]
  partition: string | null
}

/** 类型的参数形式：无参数、长度（也用于时间类型的小数秒精度）、精度加小数位。 */
export type TypeParams = 'none' | 'length' | 'precision_scale'

export interface TypeEntry {
  name: string
  params: TypeParams
  /** 长度可选按 BYTE 还是 CHAR 计（Oracle、达梦的字符类型）。 */
  char_unit: boolean
}

/** 方言能力：前端据此禁用库不支持的选项。 */
export interface DesignCaps {
  reorder: boolean
  checks: boolean
  descending_index: boolean
  /** 支持生成列（人大金仓的 SQL Server 模式没有） */
  /** 表和列有注释（SQLite 没有）。 */
  comments: boolean
  generated: boolean
  auto_increment: boolean
  on_delete: string[]
  on_update: string[]
  index_methods: string[]
  types: TypeEntry[]
}

export interface DesignTableResult {
  table: DesignTableModel
  storage: {
    engine: string | null
    charset: string | null
    collation: string | null
    tablespace: string | null
    /** 主键是否聚簇（只有 TiDB 报告）。 */
    clustered?: boolean | null
    row_count: number | null
  }
  fingerprint: string
}

export interface DesignRenames {
  columns: Record<string, string>
  indexes: Record<string, string>
}

export interface DesignRequest {
  schema: string
  /** 已有表的名字；新建表时为 null。 */
  name: string | null
  draft: DesignTableModel
  renames: DesignRenames
  rebuild: boolean
  fingerprint: string | null
  /** 重建删旧表时和回收站撞名的处理；不给时后端按 drop_constraints。 */
  recycle?: RecycleChoice | null
}

/** 删表时怎么对待回收站：去掉旧副本上的同名约束、清除旧副本、当前表直接彻底删除。 */
export type RecycleChoice = 'drop_constraints' | 'purge_old' | 'purge_current'

/** 回收站里和要删的表撞名的一个约束（只有 GoldenDB 会撞）。 */
export interface BinConflict {
  bin_table: string
  constraint: string
  original_schema: string | null
  original_table: string | null
  dropped_at: string | null
}

/** 删表前的检查。 */
export interface DropCheck {
  /** 回收站开着：可以选"彻底删除"。 */
  recyclebin: boolean
  /** 这张表删了不进回收站（GoldenDB 带外键的表）。 */
  skips_recyclebin: boolean
  conflicts: BinConflict[]
  /** 进回收站前要先删掉的触发器（GoldenDB 的回收站不收带触发器的表）。 */
  triggers?: string[]
}

export type TableChange =
  | { kind: 'create_table'; table: DesignTableModel }
  | { kind: 'set_table_comment'; comment: string | null }
  | { kind: 'set_distribution'; distribution: string | null }
  | { kind: 'add_column'; column: DesignColumn; after: string | null }
  | { kind: 'drop_column'; name: string }
  | { kind: 'rename_column'; from: string; to: string; column: DesignColumn }
  | { kind: 'alter_column'; from: DesignColumn; to: DesignColumn }
  | { kind: 'move_column'; column: DesignColumn; after: string | null }
  | { kind: 'drop_primary_key' | 'add_primary_key'; key: DesignKey }
  | { kind: 'drop_unique' | 'add_unique'; unique: DesignKey }
  | { kind: 'drop_check' | 'add_check'; check: DesignCheck }
  | { kind: 'drop_foreign_key' | 'add_foreign_key'; key: DesignForeignKey }
  | { kind: 'drop_index' | 'add_index'; index: DesignIndex }
  | { kind: 'rename_index'; from: string; index: DesignIndex }

export type DesignSection = 'table' | 'columns' | 'primary_key' | 'indexes' | 'foreign_keys' | 'uniques' | 'checks'

export interface DesignIssue {
  section: DesignSection
  row: number | null
  field: string | null
  message: string
}

/** 预览中的一条：SQL，或由程序执行的核对行数。`changes` 是对应的变更序号。 */
export type DesignStep =
  | { kind: 'sql'; sql: string; changes: number[] }
  | { kind: 'count_check'; source: string; target: string; changes: number[] }
  | { kind: 'foreign_key_check'; schema: string; table: string; changes: number[] }

export interface DesignPreview {
  errors: DesignIssue[]
  changes: TableChange[]
  statements: DesignStep[]
  rebuild: { reasons: string[]; active: boolean; refused: string | null; bin_conflicts: BinConflict[] }
  warnings: string[]
  transactional: boolean
  denied: string | null
  confirm: string[]
  conflict: boolean
}

/** 模型（M4a）：绑定的数据库类型。`version` 是编码后的版本，不写时按最新版本。 */
export interface ModelDatabase {
  variant: string
  compat?: Compat
  version?: number | null
}

export interface ModelInfo {
  format: number
  name: string
  description?: string | null
  database: ModelDatabase
  schemas: string[]
  renames?: Record<string, { tables?: Record<string, string>; columns?: Record<string, Record<string, string>> }>
}

export interface ModelSummary {
  id: string
  path: string
  info: ModelInfo
  read_only: boolean
}

export interface ModelFileError {
  path: string
  message: string
}

export interface ModelTableEntry {
  schema: string
  name: string
  comment?: string | null
  error?: ModelFileError | null
}

export interface ModelDesignRequest {
  schema: string
  name: string | null
  draft: DesignTableModel
  renames: DesignRenames
  fingerprint: string | null
}

export interface ModelDesignPreview {
  errors: DesignIssue[]
  warnings: string[]
  changes: TableChange[]
  conflict: boolean
}

export interface ReverseRequest {
  profile_id: string
  schemas: string[]
  path: string
  name: string
}

/** 比对的一边：模型的一个 schema，或连接的一个 schema。 */
export type CompareSideRef =
  | { kind: 'model'; model: string; schema: string }
  | { kind: 'database'; profile: string; catalog?: string; schema: string }

export interface CompareOptions {
  ignore_comments: boolean
  ignore_column_order: boolean
  ignore_generated_names: boolean
  case_insensitive: boolean
}

/** 采用的改名：源的名字 → 目标的名字；列按源的表名分组。 */
export interface CompareRenames {
  tables: Record<string, string>
  columns: Record<string, Record<string, string>>
}

export interface CompareRequest {
  source: CompareSideRef
  target: CompareSideRef
  options: CompareOptions
  renames: CompareRenames
}

export type SchemaChange =
  | { kind: 'drop_table'; name: string }
  | { kind: 'rename_table'; from: string; to: string }
  | { kind: 'table'; change: TableChange }

export type TableStatus = 'added' | 'removed' | 'renamed' | 'changed' | 'same'

export interface TableDiff {
  status: TableStatus
  source: string | null
  target: string | null
  items: { id: number; change: SchemaChange }[]
  appended: boolean
}

/** 推测的改名：`table` 为 null 时是表的改名，否则是该表（源的名字）中列的改名。 */
export interface RenameSuggestion {
  table: string | null
  source: string
  target: string
}

export interface CompareResult {
  diff: { tables: TableDiff[]; suggestions: RenameSuggestion[] }
  renames: CompareRenames
  source_errors: ModelFileError[]
  target_errors: ModelFileError[]
  source_tables: DesignTableModel[]
  target_tables: DesignTableModel[]
  fingerprint: string
}

export interface SyncRequest {
  compare: CompareRequest
  selected: number[]
  fingerprint: string | null
}

export type SyncStep =
  | { kind: 'sql'; sql: string; items: number[] }
  | {
      kind: 'rebuild'
      table: string
      rebuild: { steps: DesignStep[]; drop_at: number; cleanup: string; warnings: string[] }
      items: number[]
    }

export interface SyncPreview {
  script: { steps: SyncStep[]; refused: [string, string][]; warnings: string[]; transactional: boolean } | null
  text: string
  writes: { name: string; from?: string | null; delete: boolean }[]
  denied: string | null
  confirm: string[]
  fingerprint: string
}

/** 逻辑外键（M4b）：只在模型中记录，不参与比对和同步。 */
export interface LogicalKey {
  name?: string | null
  columns: string[]
  ref_schema?: string | null
  ref_table: string
  ref_columns: string[]
  comment?: string | null
}

export type ErDisplay = 'columns' | 'keys' | 'names' | 'relations'

export interface ErPosition {
  x: number
  y: number
}

/** 图文件：`tables` 为 'all'（默认图）或表名列表。 */
export interface ErDiagram {
  name: string
  tables: 'all' | string[]
  display: ErDisplay
  positions?: Record<string, ErPosition>
  [extra: string]: unknown
}

export interface ErTable {
  table: DesignTableModel
  logical_keys: LogicalKey[]
  error?: ModelFileError | null
}

export type ErWarning =
  | { kind: 'broken_logical_key'; table: string; index: number; name: string | null }
  | { kind: 'missing_table'; name: string }

export interface DiagramView {
  diagram: ErDiagram
  tables: ErTable[]
  fingerprint: string | null
  warnings: ErWarning[]
}

/** 默认图的名字。 */
export const DEFAULT_DIAGRAM = '_all'

/** 文档导出（M4c）：数据字典、设计文档、设计说明书（只出 docx）。 */
export type DocKind = 'dictionary' | 'design' | 'spec'

/** 设计说明书修订记录的一行。 */
export interface DocRevision {
  version: string
  date: string
  author: string
  note: string
}

/** 设计说明书人写的部分：按章节编号的文字（空行分段）和修订记录。按来源保存，导出时更新。 */
export interface DocSpecText {
  sections: Record<string, string>
  revisions: DocRevision[]
}
export type DocFormat = 'docx' | 'html' | 'markdown' | 'xlsx'
export type DocSource =
  | { kind: 'model'; model: string; schemas: string[] }
  | { kind: 'database'; profile: string; schema: string }

export interface DocInfo {
  title: string
  version?: string | null
  author?: string | null
  description?: string | null
}

/** 前端画好、已上传的一张 ER 图。 */
export interface DocDiagramImage {
  upload: string
  schema: string
  name: string
  title: string
  description?: string | null
  names_only: boolean
}

/** 附录格式的数据字典：库里没有的信息由导出时填写。 */
export interface DocAppendix {
  app_name: string
  department: string
  vendor_contact: string
  business_contact: string
  db_type: string
  /** 一行一条：`表名前缀=业务模块` 或 `表名前缀=业务模块|数据性质`。 */
  modules: string
  data_source: string
}

/** 设计文档按业务主题分的一章：章名、这一章的表、这一章 ER 图的图名。 */
export interface DocChapterSpec {
  title: string
  schema: string
  tables: string[]
  diagram?: string | null
}

export interface DocumentRequest {
  source: DocSource
  tables?: string[] | null
  kind: DocKind
  format: DocFormat
  info: DocInfo
  template?: string | null
  reference?: string | null
  view_definitions: boolean
  diagrams: DocDiagramImage[]
  /** 按业务主题分章；不给时按 schema 组织。 */
  chapters?: DocChapterSpec[] | null
  output?: string | null
  /** AI 推断的注释：只填进文档里空着的注释并标明。 */
  ai_comments?: AiTableComments[]
  /** 数据字典 xlsx 用政务交付的附录格式。 */
  appendix?: DocAppendix | null
  /** 设计说明书的章节文字和修订记录。 */
  spec?: DocSpecText | null
}

export interface DocumentProblem {
  field: 'template' | 'reference' | 'output' | 'format'
  error: ErrorBody
}

// AI 辅助（AI 设计文档）
export type AiProviderKind = 'openai' | 'anthropic' | 'cli'

export interface AiProviderConfig {
  enabled: boolean
  kind: AiProviderKind
  base_url?: string | null
  model?: string | null
  /** 命令行提供方：整条命令，问题从标准输入给。 */
  command?: string | null
  timeout_secs: number
}

export interface AiConfigView {
  config: AiProviderConfig
  has_key: boolean
  /** 审计版为 false：由管理员固定。 */
  configurable: boolean
  cli_allowed: boolean
  samples_allowed: boolean
}

export type AiTask = 'generate' | 'fix' | 'explain' | 'optimize' | 'convert' | 'comments' | 'lint_fix' | 'review' | 'sensitive' | 'test_data'

export interface AiAskRequest {
  task: AiTask
  profile_id: string
  catalog?: string
  schema?: string
  sql?: string
  error?: string
  instruction?: string
  plan?: string
  object?: { kind: string; name: string; definition: string }
  target?: { profile_id?: string; product?: string }
  tables?: string[]
  issue?: { object: string; message: string; suggestion?: string | null; rule?: string | null }
}

export interface AiTableComments {
  table: string
  comment?: string | null
  columns: Record<string, string>
}

export interface AiAskResponse {
  text: string
  sql?: string
  comments?: AiTableComments[]
  /** `test_data`：每列建议的生成方式。 */
  fake?: { name: string; gen: FakeGenerator; reason: string }[]
  /** 实际发给模型的系统提示和问题。 */
  sent?: { system: string; user: string }
}

export type FetchFn = (input: string, init?: RequestInit) => Promise<Response>

export function createApi(token: string, fetchFn: FetchFn = (i, o) => fetch(i, o)) {
  /** 收发原始字节的请求（单元格内容）：出错时按 JSON 错误体抛出。 */
  async function binary(method: string, path: string, body: BodyInit | undefined, json: boolean): Promise<Response> {
    const headers: Record<string, string> = { Authorization: `Bearer ${token}`, 'Accept-Language': currentLang() }
    headers['Content-Type'] = json ? 'application/json' : 'application/octet-stream'
    const resp = await fetchFn(`/api${path}`, { method, headers, body })
    if (!resp.ok) {
      const text = await resp.text()
      let data = null
      try {
        data = text ? JSON.parse(text) : null
      } catch {
        data = null
      }
      throw new ApiError(resp.status, data ?? { kind: 'internal', message: `HTTP ${resp.status}` })
    }
    return resp
  }
  async function request<T>(method: string, path: string, body?: unknown): Promise<T> {
    const headers: Record<string, string> = { Authorization: `Bearer ${token}`, 'Accept-Language': currentLang() }
    if (body !== undefined) headers['Content-Type'] = 'application/json'
    const resp = await fetchFn(`/api${path}`, {
      method,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    const text = await resp.text()
    const data = text ? JSON.parse(text) : null
    if (!resp.ok) {
      throw new ApiError(resp.status, data ?? { kind: 'internal', message: `HTTP ${resp.status}` })
    }
    return data as T
  }

  const p = (id: string) => `/profiles/${encodeURIComponent(id)}`
  const m = (id: string) => `/models/${encodeURIComponent(id)}`
  const md = (id: string, schema: string, name: string) =>
    `${m(id)}/diagrams/${encodeURIComponent(schema)}/${encodeURIComponent(name)}`
  const mt = (id: string, schema: string, name: string) =>
    `${m(id)}/tables/${encodeURIComponent(schema)}/${encodeURIComponent(name)}`
  const s = (id: string, schema: string) => `${p(id)}/schemas/${encodeURIComponent(splitCatalog(schema).schema)}`
  /** 合成的 schema 中的库，放进查询参数。 */
  const cat = (schema: string) => splitCatalog(schema).catalog
  const q = (params: Record<string, string | undefined>) => {
    const entries = Object.entries(params).filter((e): e is [string, string] => e[1] !== undefined && e[1] !== '')
    return entries.length ? `?${new URLSearchParams(entries)}` : ''
  }

  return {
    capabilities: () => request<Capabilities>('GET', '/capabilities'),
    settings: () => request<Record<string, string>>('GET', '/settings'),
    clientLog: (e: ClientError) => request<void>('POST', '/client-log', e),
    putSetting: (key: string, value: string | null) =>
      request<null>('PUT', `/settings/${encodeURIComponent(key)}`, { value }),
    drivers: () => request<DriverStatus[]>('GET', '/drivers'),
    setLibDir: (driver: DriverId, path: string | null) =>
      request<DriverStatus>('PUT', `/drivers/${driver}/lib-dir`, { path }),
    secrets: () => request<SecretStatus>('GET', '/secrets'),
    initVault: (master: string) => request<SecretStatus>('POST', '/secrets/init', { master }),
    unlockVault: (master: string) => request<SecretStatus>('POST', '/secrets/unlock', { master }),
    lockVault: () => request<SecretStatus>('POST', '/secrets/lock'),
    profiles: () => request<Profile[]>('GET', '/profiles'),
    profile: (id: string) => request<Profile>('GET', p(id)),
    createProfile: (profile: ProfileInput, password: string | null, sshSecret: string | null = null) =>
      request<Profile>('POST', '/profiles', { profile, password, ssh_secret: sshSecret }),
    updateProfile: (id: string, profile: ProfileInput) => request<Profile>('PUT', p(id), profile),
    setPassword: (id: string, password: string | null) => request<null>('PUT', `${p(id)}/password`, { password }),
    /** 设置或清除（null）SSH 密码或私钥口令。 */
    setSshSecret: (id: string, password: string | null) => request<null>('PUT', `${p(id)}/ssh-secret`, { password }),
    forgetSshHostKey: (host: string, port: number) => request<null>('POST', '/ssh/forget-host-key', { host, port }),
    /** 把连接移进分组；folder 为 null 表示移出。 */
    moveProfiles: (ids: string[], folder: string | null) => request<null>('POST', '/profiles/move', { ids, folder }),
    /** 分组改名；新名字为空等于解散分组。 */
    renameFolder: (from: string, to: string) => request<null>('POST', '/folders/rename', { from, to }),
    previewConnectionImport: (files: UploadedFile[]) =>
      request<ImportPreviewRow[]>('POST', '/profiles/import/preview', { files }),
    importConnections: (files: UploadedFile[], indices: number[]) =>
      request<ImportOutcome>('POST', '/profiles/import', { files, indices }),
    deleteProfile: (id: string) => request<null>('DELETE', p(id)),
    /** `sshSecret` 留空、`id` 给出时用已保存连接的 SSH 密码。 */
    testConnection: (profile: ProfileInput, password: string, sshSecret: string | null = null, id: string | null = null) =>
      request<ServerSummary>('POST', '/profiles/test', { profile, password, ssh_secret: sshSecret, id }),
    /** 用（可能尚未保存的）连接配置列出服务器上的数据库（MySQL 系、PG 系、SQL Server），其他驱动为空。 */
    listDatabases: (profile: ProfileInput, password: string, id?: string | null, sshSecret: string | null = null) =>
      request<string[]>('POST', '/profiles/databases', { profile, password, id: id ?? null, ssh_secret: sshSecret }),
    /** 库列表（只有 SQL Server 有这一层，其他驱动为空）。 */
    catalogs: (id: string, filter?: string) => request<SchemaInfo[]>('GET', `${p(id)}/catalogs${q({ filter })}`),
    /** `catalog`：SQL Server 中列出哪个库的架构，不给时是连接的初始库。 */
    search: (id: string, schema: string, text: string) =>
      request<SearchHit[]>('GET', `${s(id, schema)}/search${q({ q: text, catalog: splitCatalog(schema).catalog })}`),
    schemas: (id: string, filter?: string, catalog?: string) =>
      request<SchemaInfo[]>('GET', `${p(id)}/schemas${q({ filter, catalog })}`),
    objects: (id: string, schema: string, kind: ObjectKind, filter?: string) =>
      request<ObjectInfo[]>('GET', `${s(id, schema)}/objects${q({ kind, filter, catalog: cat(schema) })}`),
    table: async (id: string, schema: string, table: string) =>
      (await request<TableInfo[]>('GET', `${s(id, schema)}/tables${q({ table, catalog: cat(schema) })}`))[0] ?? null,
    sequences: (id: string, schema: string) =>
      request<SequenceInfo[]>('GET', `${s(id, schema)}/sequences${q({ catalog: cat(schema) })}`),
    routines: (id: string, schema: string) =>
      request<RoutineInfo[]>('GET', `${s(id, schema)}/routines${q({ catalog: cat(schema) })}`),
    synonyms: (id: string, schema: string) =>
      request<SynonymInfo[]>('GET', `${s(id, schema)}/synonyms${q({ catalog: cat(schema) })}`),
    ddl: async (id: string, schema: string, kind: DdlKind, name: string) =>
      (await request<{ ddl: string }>('GET', `${s(id, schema)}/ddl${q({ kind, name, catalog: cat(schema) })}`)).ddl,
    generate: async (id: string, schema: string, g: GenerateParams) =>
      (
        await request<{ sql: string }>(
          'GET',
          `${s(id, schema)}/generate${q({
            object: g.object,
            object_kind: g.objectKind,
            kind: g.kind,
            ref_schema: g.ref && splitCatalog(g.ref.schema).schema,
            ref_table: g.ref?.table,
            catalog: cat(schema),
          })}`,
        )
      ).sql,
    relations: (id: string, schema: string, table: string) =>
      request<Relation[]>('GET', `${s(id, schema)}/relations${q({ table, catalog: cat(schema) })}`),
    dataSql: async (id: string, schema: string, d: DataSqlParams) =>
      (await request<{ sql: string }>('POST', `${s(id, schema)}/data-sql${q({ catalog: cat(schema) })}`, d)).sql,
    /** 清掉后端的元数据缓存；不给 schema 时清整个连接的。 */
    refresh: (id: string, schema: string | null) =>
      request<null>('POST', `${p(id)}/refresh`, { schema: schema === null ? null : splitCatalog(schema).schema }),
    history: (p: HistoryParams = {}) =>
      request<HistoryItem[]>(
        'GET',
        `/history${q({
          q: p.q,
          profile: p.profile,
          failed: p.failed ? 'true' : undefined,
          before: p.before === undefined ? undefined : String(p.before),
          limit: p.limit === undefined ? undefined : String(p.limit),
        })}`,
      ),
    deleteHistory: (id: number) => request<null>('DELETE', `/history/${id}`),
    clearHistory: () => request<null>('DELETE', '/history'),
    favorites: () => request<Favorite[]>('GET', '/favorites'),
    createFavorite: (f: NewFavorite) => request<Favorite>('POST', '/favorites', f),
    updateFavorite: (id: string, patch: FavoritePatch) =>
      request<Favorite>('PUT', `/favorites/${encodeURIComponent(id)}`, patch),
    deleteFavorite: (id: string) => request<null>('DELETE', `/favorites/${encodeURIComponent(id)}`),
    ops: (id: string) => request<OpsQuery[]>('GET', `${p(id)}/ops`),
    namespaceCaps: (id: string) => request<NamespaceCaps>('GET', `${p(id)}/namespace/caps`),
    namespacePreview: (id: string, change: NamespaceChange, catalog?: string) =>
      request<NamespacePreview>('POST', `${p(id)}/namespace/preview`, { change, catalog }),
    namespaceApply: (id: string, change: NamespaceChange, catalog?: string, confirm_name?: string) =>
      request<null>('POST', `${p(id)}/namespace/apply`, { change, catalog, confirm_name }),
    tablespaces: (id: string) => request<Tablespace[]>('GET', `${p(id)}/tablespaces`),
    privilegeOverview: (id: string, catalog?: string) =>
      request<PrivilegeOverview>('GET', `${p(id)}/privileges${q({ catalog })}`),
    privilegePreview: (id: string, change: PrivChange, catalog?: string) =>
      request<PrivPreview>('POST', `${p(id)}/privileges/preview`, { change, catalog }),
    privilegePreviewBatch: (id: string, changes: PrivChange[], catalog?: string) =>
      request<PrivPreview>('POST', `${p(id)}/privileges/preview_batch`, { changes, catalog }),
    privilegeApplyBatch: (id: string, changes: PrivChange[], catalog?: string, confirm_name?: string) =>
      request<PrivApplyResult>('POST', `${p(id)}/privileges/apply_batch`, { changes, catalog, confirm_name }),
    privilegeApply: (id: string, change: PrivChange, catalog?: string, confirm_name?: string) =>
      request<PrivApplyResult>('POST', `${p(id)}/privileges/apply`, { change, catalog, confirm_name }),
    principalPrivileges: (id: string, principal: string, catalog?: string) =>
      request<PrincipalPrivileges>('GET', `${p(id)}/privileges/principal${q({ principal, catalog })}`),
    objectAccess: (id: string, schema: string, object: string, catalog?: string) =>
      request<ObjectAccessReport>('GET', `${p(id)}/privileges/object${q({ schema, object, catalog })}`),
    previewChanges: (id: string, set: ChangeSet) =>
      request<{ index: number; sql: string }[]>('POST', `${p(id)}/changes/preview`, changeBody(set)),
    applyChanges: (sessionId: number, set: ChangeSet) =>
      request<ApplyOutcome>('POST', `/sessions/${sessionId}/changes`, changeBody(set)),
    startExport: async (req: ExportRequest) => (await request<{ id: string }>('POST', '/exports', req)).id,
    exportStatus: (id: string) => request<ExportStatus>('GET', `/exports/${encodeURIComponent(id)}`),
    /** 进行中的导出取消；已结束的删除记录。 */
    cancelExport: (id: string) => request<null>('DELETE', `/exports/${encodeURIComponent(id)}`),
    /** 浏览器模式的下载地址：链接不能带请求头，令牌放在查询参数里。 */
    exportFileUrl: (id: string) => `/api/exports/${encodeURIComponent(id)}/file?token=${encodeURIComponent(token)}`,
    /** 上传文件（浏览器模式的导入、执行 SQL 文件），`onProgress` 收到已传的比例（0–1）。用 XHR：fetch 不能报告上传进度。 */
    upload: (file: File, onProgress?: (ratio: number) => void) =>
      new Promise<UploadInfo>((resolve, reject) => {
        const xhr = new XMLHttpRequest()
        xhr.open('POST', `/api/uploads?name=${encodeURIComponent(file.name)}`)
        xhr.setRequestHeader('Authorization', `Bearer ${token}`)
        xhr.setRequestHeader('Accept-Language', currentLang())
        xhr.upload.onprogress = (e) => {
          if (e.lengthComputable) onProgress?.(e.loaded / e.total)
        }
        xhr.onload = () => {
          let data: unknown = null
          try {
            data = xhr.responseText ? JSON.parse(xhr.responseText) : null
          } catch {
            data = null
          }
          if (xhr.status >= 200 && xhr.status < 300) resolve(data as UploadInfo)
          else reject(new ApiError(xhr.status, (data as ErrorBody | null) ?? { kind: 'internal', message: `HTTP ${xhr.status}` }))
        }
        xhr.onerror = () => reject(new ApiError(0, { kind: 'internal', message: t('common.networkError') }))
        xhr.send(file)
      }),
    importPreview: (source: FileSource, file: FileOptions) =>
      request<FilePreview>('POST', '/imports/preview', { source, file }),
    /** 新建表的建表语句预览。 */
    importDdl: async (id: string, schema: string, table: string, create: NewTable) =>
      (await request<{ sql: string }>('POST', `${p(id)}/imports/ddl`, withCatalog({ schema, table, create }))).sql,
    startImport: async (req: ImportRequest) => (await request<{ id: string }>('POST', '/imports', withCatalog(req))).id,
    fakeSuggest: (id: string, schema: string, table: string) =>
      request<FakeColumn[]>('POST', `${p(id)}/fake/suggest`, withCatalog({ schema, table })),
    backupTools: (id: string) => request<BackupTools>('GET', `/profiles/${encodeURIComponent(id)}/backup/tools`),
    setBackupToolDir: (dir: string | null) => request<null>('PUT', '/backup/tool-dir', { dir }),
    startBackup: async (req: BackupRequest) => (await request<{ id: string }>('POST', '/backups', withCatalog(req))).id,
    startRestore: async (req: RestoreRequest) => (await request<{ id: string }>('POST', '/restores', withCatalog(req))).id,
    backupRuns: (profileId?: string, schema?: string) =>
      request<BackupRun[]>('GET', `/backups${q({ profile_id: profileId, schema })}`),
    /** 备份工具比服务器旧（主版本）时的提示；不适用时为 null。 */
    backupVersionWarning: async (id: string) =>
      (
        await request<{ warning: { tool: string; client: number; server: number } | null }>(
          'GET',
          `/profiles/${encodeURIComponent(id)}/backup/version`,
        )
      ).warning,
    /** 浏览器版校验：把本地备份文件传上去算 SHA-256 与记录比较，服务器不保存。 */
    verifyBackupUpload: async (id: string, file: Blob) =>
      ((await (await binary('POST', `/backups/${encodeURIComponent(id)}/verify-upload`, file, false)).json()) as {
        check: BackupCheck
      }).check,
    verifyBackupRun: async (id: string) =>
      (await request<{ check: BackupCheck }>('POST', `/backups/${encodeURIComponent(id)}/verify`)).check,
    deleteBackupRun: (id: string, withFile: boolean) =>
      request<null>('DELETE', `/backups/${encodeURIComponent(id)}${q({ with_file: withFile ? 'true' : undefined })}`),
    /** 归档：满足条件的行数。 */
    archiveEstimate: async (profile: string, schema: string, table: string, filter: string) =>
      (await request<{ rows: number }>('POST', '/archives/estimate', withCatalog({ profile, schema, table, filter }))).rows,
    startArchive: async (req: ArchiveRequest) =>
      (await request<{ id: string }>('POST', '/archives', { ...req, source: withCatalog(req.source), target: withCatalog(req.target) })).id,
    archives: () => request<ArchiveRecord[]>('GET', '/archives'),
    resumeArchive: async (id: string) =>
      (await request<{ id: string }>('POST', `/archives/${encodeURIComponent(id)}/resume`)).id,
    deleteArchive: (id: string) => request<null>('DELETE', `/archives/${encodeURIComponent(id)}`),
    archiveReport: async (id: string) =>
      (await binary('GET', `/archives/${encodeURIComponent(id)}/report`, undefined, true)).text(),
    archiveReportUrl: (id: string) => `/api/archives/${encodeURIComponent(id)}/report?token=${encodeURIComponent(token)}`,
    /** 导出备份记录（Word、Excel），返回文档任务。 */
    exportBackupRuns: async (format: 'docx' | 'xlsx', profileId?: string, output?: string) =>
      (await request<{ id: string }>('POST', '/backups/export', { format, profile_id: profileId, output })).id,
    fakePreview: (req: FakeRequest) => request<FakePreview>('POST', '/fake/preview', withCatalog(req)),
    startFake: async (req: FakeRequest) => (await request<{ id: string }>('POST', '/fake', withCatalog(req))).id,
    /** 多表生成：各表的建议（外键列为引用父表）。 */
    fakeBatchSuggest: (id: string, schema: string, tables: string[]) =>
      request<FakeBatchSuggestion[]>('POST', `${p(id)}/fake/batch-suggest`, withCatalog({ schema, tables })),
    /** 多表按外键依次生成，返回总任务的 id。 */
    startFakeBatch: async (req: FakeBatchRequest) =>
      (await request<{ id: string }>('POST', '/fake/batch', withCatalog(req))).id,
    startSqlFile: async (req: SqlFileRequest) => (await request<{ id: string }>('POST', '/sql-files', req)).id,
    task: (id: string) => request<TaskStatus>('GET', `/tasks/${encodeURIComponent(id)}`),
    /** 进行中的任务取消；已结束的删除记录和报告。 */
    cancelTask: (id: string) => request<null>('DELETE', `/tasks/${encodeURIComponent(id)}`),
    confirmTask: (id: string, yes: boolean) => request<null>('POST', `/tasks/${encodeURIComponent(id)}/confirm`, { yes }),
    /** 报告（出错报告或执行日志）的下载地址。 */
    taskReportUrl: (id: string) => `/api/tasks/${encodeURIComponent(id)}/report?token=${encodeURIComponent(token)}`,
    /** 桌面版：把报告复制到"另存为"选的路径。 */
    saveTaskReport: (id: string, path: string) =>
      request<null>('POST', `/tasks/${encodeURIComponent(id)}/report`, { path }),
    /** 前 100 条失败中第 n 条的完整语句。 */
    taskStatement: async (id: string, n: number) =>
      (await request<{ sql: string }>('GET', `/tasks/${encodeURIComponent(id)}/statements/${n}`)).sql,
    designCaps: (id: string) => request<DesignCaps>('GET', `${p(id)}/design/caps`),
    designTable: (id: string, schema: string, name: string) =>
      request<DesignTableResult>('GET', `${p(id)}/design/table${q({ ...withCatalog({ schema }), name })}`),
    previewDesign: (id: string, req: DesignRequest) =>
      request<DesignPreview>('POST', `${p(id)}/design/preview`, withCatalog(req)),
    /** 删除表：语句由后端生成，执行前过执行策略。 */
    dropTable: (id: string, schema: string, name: string, recycle: RecycleChoice | null = null) => {
      const s = splitCatalog(schema)
      return request<null>('POST', `${p(id)}/design/drop`, { catalog: s.catalog ?? null, schema: s.schema, name, recycle })
    },
    /** 删表前的检查：回收站是否打开、会不会和回收站里的旧副本撞名。 */
    dropTableCheck: (id: string, schema: string, name: string) => {
      const s = splitCatalog(schema)
      return request<DropCheck>('POST', `${p(id)}/design/drop/check`, { catalog: s.catalog ?? null, schema: s.schema, name })
    },
    applyDesign: async (id: string, req: DesignRequest) =>
      (await request<{ id: string }>('POST', `${p(id)}/design/apply`, withCatalog(req))).id,
    models: () => request<{ open: ModelSummary[]; recent: string[] }>('GET', '/models'),
    openModel: (path: string) => request<ModelSummary>('POST', '/models/open', { path }),
    createModel: (path: string, name: string, database: ModelDatabase) =>
      request<ModelSummary>('POST', '/models', { path, name, database }),
    startReverse: async (req: ReverseRequest) =>
      (await request<{ id: string }>('POST', '/models/reverse', reverseRequest(req))).id,
    /** 重新加载并返回模型信息。 */
    model: (id: string) => request<ModelSummary>('GET', m(id)),
    closeModel: (id: string) => request<null>('DELETE', m(id)),
    modelCaps: (id: string) => request<DesignCaps>('GET', `${m(id)}/caps`),
    modelTables: (id: string) => request<ModelTableEntry[]>('GET', `${m(id)}/tables`),
    modelTable: (id: string, schema: string, name: string) =>
      request<{ table: DesignTableModel; fingerprint: string }>('GET', mt(id, schema, name)),
    previewModelTable: (id: string, req: ModelDesignRequest) =>
      request<ModelDesignPreview>('POST', `${m(id)}/tables/preview`, req),
    /** 保存设计器中的表，返回新的指纹。 */
    saveModelTable: async (id: string, req: ModelDesignRequest) =>
      (await request<{ fingerprint: string }>('POST', `${m(id)}/tables`, req)).fingerprint,
    deleteModelTable: (id: string, schema: string, name: string) => request<null>('DELETE', mt(id, schema, name)),
    renameModelTable: (id: string, schema: string, name: string, to: string) =>
      request<null>('POST', `${mt(id, schema, name)}/rename`, { to }),
    diagrams: (id: string, schema: string) =>
      request<{ schema: string; name: string; tables: 'all' | string[] }[]>('GET', `${m(id)}/diagrams${q({ schema })}`),
    createDiagram: async (id: string, schema: string, name: string, tables: string[]) =>
      (await request<{ fingerprint: string }>('POST', `${m(id)}/diagrams`, { schema, name, tables })).fingerprint,
    diagram: (id: string, schema: string, name: string) => request<DiagramView>('GET', md(id, schema, name)),
    /** 保存图，返回新的指纹。 */
    saveDiagram: async (id: string, schema: string, name: string, diagram: ErDiagram, fingerprint: string | null) =>
      (await request<{ fingerprint: string }>('PUT', md(id, schema, name), { diagram, fingerprint })).fingerprint,
    deleteDiagram: (id: string, schema: string, name: string) => request<null>('DELETE', md(id, schema, name)),
    renameDiagram: (id: string, schema: string, name: string, to: string) =>
      request<null>('POST', `${md(id, schema, name)}/rename`, { to }),
    addLogicalKey: (id: string, schema: string, table: string, key: LogicalKey) =>
      request<{ fingerprint: string }>('POST', `${mt(id, schema, table)}/logical-keys`, { key }),
    deleteLogicalKey: (id: string, schema: string, table: string, index: number) =>
      request<{ fingerprint: string }>('DELETE', `${mt(id, schema, table)}/logical-keys/${index}`),
    /** 库图的本机数据：保存过的图和本机逻辑外键（不写进数据库）。 */
    erLocal: (id: string, schema: string) =>
      request<{ diagram: ErDiagram | null; keys: Record<string, LogicalKey[]> }>(
        'GET',
        `${s(id, schema)}/er-local${q({ catalog: cat(schema) })}`,
      ),
    saveErLocal: (id: string, schema: string, diagram: ErDiagram) =>
      request<null>('PUT', `${s(id, schema)}/er-local${q({ catalog: cat(schema) })}`, { diagram }),
    addErKey: (id: string, schema: string, table: string, key: LogicalKey) =>
      request<null>('POST', `${s(id, schema)}/er-local/keys/${encodeURIComponent(table)}${q({ catalog: cat(schema) })}`, { key }),
    deleteErKey: (id: string, schema: string, table: string, index: number) =>
      request<null>(
        'DELETE',
        `${s(id, schema)}/er-local/keys/${encodeURIComponent(table)}/${index}${q({ catalog: cat(schema) })}`,
      ),
    /** 桌面版：把导出的图片（base64）写到"另存为"选的 .svg、.png 文件。 */
    saveImage: (path: string, data: string) => request<null>('POST', '/files/image', { path, data }),
    startDocument: async (req: DocumentRequest) =>
      (await request<{ id: string }>('POST', '/documents', documentRequest(req))).id,
    /** 开始前检查：模板语法、样式来源、输出位置。 */
    checkDocument: async (req: DocumentRequest) =>
      (await request<{ problems: DocumentProblem[] }>('POST', '/documents/check', documentRequest(req))).problems,
    /** 设计说明书：来源保存的章节文字和修订记录。 */
    documentSpec: (source: DocSource) => request<DocSpecText>('POST', '/documents/spec', { source }),
    /** 把内置模板写到指定路径（桌面版）。 */
    exportDocTemplate: (format: 'html' | 'markdown', path: string) =>
      request<null>('POST', '/documents/templates/export', { format, path }),
    /** 整个 schema 的表明细（库的 ER 图）。 */
    schemaTables: (id: string, schema: string) => request<DesignTableModel[]>('GET', `${s(id, schema)}/tables`),
    compare: (req: CompareRequest) => request<CompareResult>('POST', '/compare', compareRequest(req)),
    /** 结构迁移：读结构、转换、检查、生成脚本，不执行。 */
    previewMigration: (plan: MigrationPlan) =>
      request<MigrationPreview>('POST', '/migrations/preview', planEnds(plan)),
    /** 开始迁移，返回任务 id。 */
    startMigration: async (plan: MigrationPlan) =>
      (await request<{ id: string }>('POST', '/migrations', planEnds(plan))).id,
    /** 迁移评估报告（Word、Excel），返回任务 id。 */
    startMigrationAssessment: async (req: AssessmentRequest) =>
      (await request<{ id: string }>('POST', '/migrations/assessment', { ...req, plan: planEnds(req.plan) })).id,
    /** 迁移报告另存为 Word、Excel：文档任务，返回任务 id。 */
    startMigrationReport: async (record: string, format: 'docx' | 'xlsx', output?: string) =>
      (await request<{ id: string }>('POST', `/migrations/${encodeURIComponent(record)}/report`, { format, output })).id,
    /** 没有完成的迁移。 */
    unfinishedMigrations: () => request<MigrationSummary[]>('GET', '/migrations'),
    /** 继续一个没有完成的迁移，返回任务 id。 */
    resumeMigration: async (id: string) =>
      (await request<{ id: string }>('POST', `/migrations/${encodeURIComponent(id)}/resume`)).id,
    /** 放弃：删除迁移记录（不动目标库）。 */
    discardMigration: (id: string) => request<null>('DELETE', `/migrations/${encodeURIComponent(id)}`),
    /** 未迁移对象工作台：清单、批量操作、保存手改的语句、AI 转换、导出 Excel。 */
    migrationObjects: (id: string) => request<ObjectsView>('GET', `/migrations/${encodeURIComponent(id)}/objects`),
    runMigrationObjects: (id: string, action: 'try' | 'execute' | 'ignore' | 'reset', keys: ObjectKey[], reason?: string) =>
      request<ObjectsView>('POST', `/migrations/${encodeURIComponent(id)}/objects`, { action, keys, reason }),
    saveMigrationObject: (id: string, key: ObjectKey, sql: string) =>
      request<ObjectWork>('POST', `/migrations/${encodeURIComponent(id)}/objects/sql`, { ...key, sql }),
    convertMigrationObject: (id: string, key: ObjectKey) =>
      request<ObjectWork>('POST', `/migrations/${encodeURIComponent(id)}/objects/convert`, key),
    migrationObjectsExportUrl: (id: string) => `/api/migrations/${encodeURIComponent(id)}/objects/export${q({ token })}`,
    /** 开始数据比对，返回任务 id；任务结束后用 dataCompareResult 取结果。 */
    startDataCompare: async (req: DataCompareRequest) =>
      (
        await request<{ id: string }>('POST', '/data-compare', {
          ...req,
          source: withCatalog(req.source),
          target: withCatalog(req.target),
        })
      ).id,
    dataCompareResult: (id: string) => request<DataCompareResult>('GET', `/data-compare/${encodeURIComponent(id)}`),
    dataSyncPreview: (req: DataSyncRequest) => request<DataSyncPreview>('POST', '/data-compare/sync/preview', req),
    startDataSync: async (req: DataSyncRequest) =>
      (await request<{ id: string }>('POST', '/data-compare/sync', req)).id,
    syncPreview: (req: SyncRequest) =>
      request<SyncPreview>('POST', '/compare/preview', { ...req, compare: compareRequest(req.compare) }),
    /** 同步：目标是库时返回任务 id；目标是模型时已经写完，返回 null。 */
    sync: async (req: SyncRequest) =>
      (await request<{ task: string | null }>('POST', '/compare/sync', { ...req, compare: compareRequest(req.compare) }))
        .task,
    /** 桌面版：把同步脚本写到"另存为"选的 .sql 文件。 */
    saveScript: (path: string, text: string) => request<null>('POST', '/compare/script', { path, text }),
    /** 单元格的完整内容（按行标识重新读）；NULL 为 null。 */
    cellContent: async (id: string, c: CellRef): Promise<Uint8Array | null> => {
      const s = splitCatalog(c.schema)
      const body = JSON.stringify({ ...c, schema: s.schema, catalog: s.catalog ?? null })
      const resp = await binary('POST', `${p(id)}/cell`, body, true)
      return resp.status === 204 ? null : new Uint8Array(await resp.arrayBuffer())
    },
    /** 桌面程序：把字节写到本机路径。 */
    saveFile: async (path: string, bytes: Uint8Array) => {
      await binary('POST', `/files/save${q({ path })}`, bytes as BodyInit, false)
    },
    // 设计规范检查（M7a）
    lintRulesets: () => request<LintRulesetSummary[]>('GET', '/lint/rulesets'),
    lintRuleset: (id: string) => request<LintRuleset>('GET', `/lint/rulesets/${encodeURIComponent(id)}`),
    createLintRuleset: async (set: LintRuleset) =>
      (await request<{ id: string }>('POST', '/lint/rulesets', set)).id,
    updateLintRuleset: (id: string, set: LintRuleset) =>
      request<null>('PUT', `/lint/rulesets/${encodeURIComponent(id)}`, set),
    deleteLintRuleset: (id: string) => request<null>('DELETE', `/lint/rulesets/${encodeURIComponent(id)}`),
    resetLintRuleset: (id: string) => request<LintRuleset>('POST', `/lint/rulesets/${encodeURIComponent(id)}/reset`),
    /** 导入规范：YAML 文本，或 Excel（base64）和文件名。 */
    importLintRuleset: async (body: { yaml: string } | { xlsx: string; name: string }) =>
      (await request<{ id: string }>('POST', '/lint/rulesets/import', body)).id,
    lintRulesetExportUrl: (id: string) =>
      `/api/lint/rulesets/${encodeURIComponent(id)}/export?token=${encodeURIComponent(token)}`,
    lintRules: () => request<LintRuleInfo[]>('GET', '/lint/rules'),
    /** 检查设计器里的一张表。 */
    lintTable: ({ ruleset, source, table }: { ruleset: string; source: LintSource; table: DesignTableModel }) =>
      request<LintTableHit[]>('POST', '/lint/table', { ...lintRequest({ ruleset, source }), table }),
    lintRuns: () => request<LintRunSummary[]>('GET', '/lint/runs'),
    /** 发起检查，返回任务 id。 */
    startLint: async (req: LintRequest) => (await request<{ id: string }>('POST', '/lint/runs', lintRequest(req))).id,
    lintRun: (id: string) => request<LintRun>('GET', `/lint/runs/${encodeURIComponent(id)}`),
    deleteLintRun: (id: string) => request<null>('DELETE', `/lint/runs/${encodeURIComponent(id)}`),
    /** 填写人工结论，返回更新后的记录。 */
    reviewLintClause: (run: string, clause: string, input: LintReview) =>
      request<LintRun>('PUT', `/lint/runs/${encodeURIComponent(run)}/clauses/${encodeURIComponent(clause)}`, input),
    /** 豁免一个对象，返回更新后的记录。 */
    waiveLintIssue: (run: string, clause: string, object: string, reason: string) =>
      request<LintRun>('POST', `/lint/runs/${encodeURIComponent(run)}/clauses/${encodeURIComponent(clause)}/waivers`, {
        object,
        reason,
      }),
    /** 撤销豁免，返回更新后的记录。 */
    unwaiveLintIssue: (run: string, clause: string, object: string) =>
      request<LintRun>(
        'DELETE',
        `/lint/runs/${encodeURIComponent(run)}/clauses/${encodeURIComponent(clause)}/waivers${q({ object })}`,
      ),
    /** 报告下载地址。 */
    lintReportUrl: (run: string, format: string, reviewer?: string, more?: string[]) =>
      `/api/lint/runs/${encodeURIComponent(run)}/report${q({ format, reviewer, runs: more?.length ? more.join(',') : undefined, token })}`,
    lintCommentScript: (run: string, items: LintCommentFix[], applyModel = false) =>
      request<LintCommentScript>('POST', `/lint/runs/${encodeURIComponent(run)}/comment-script`, {
        items,
        apply_model: applyModel,
      }),
    // AI 辅助
    aiConfig: () => request<AiConfigView>('GET', '/ai/config'),
    setAiConfig: (config: AiProviderConfig) => request<AiConfigView>('PUT', '/ai/config', config),
    setAiKey: (key: string | null) => request<AiConfigView>('PUT', '/ai/key', { key }),
    aiTest: async () => (await request<{ reply: string }>('POST', '/ai/test')).reply,
    /** `schema` 为界面里的 schema（SQL Server 合成的会拆成库和架构）。 */
    aiAsk: (req: AiAskRequest) => {
      const { catalog, schema } = req.schema ? splitCatalog(req.schema) : { catalog: undefined, schema: undefined }
      return request<AiAskResponse>('POST', '/ai/ask', { ...req, catalog: req.catalog ?? catalog, schema })
    },
    /** 连接的业务备注（随 AI 提问发送）。 */
    aiNotes: async (id: string) => (await request<{ notes: string }>('GET', `${p(id)}/ai-notes`)).notes,
    setAiNotes: async (id: string, notes: string) =>
      (await request<{ notes: string }>('PUT', `${p(id)}/ai-notes`, { notes })).notes,
    openSession: (profileId: string) => request<SessionInfo>('POST', '/sessions', { profile_id: profileId }),
    session: (id: number) => request<SessionInfo>('GET', `/sessions/${id}`),
    /** 关闭会话；有未提交的修改时按 commit 提交或回滚。 */
    closeSession: (id: number, commit = false) => request<null>('DELETE', `/sessions/${id}?commit=${commit}`),
    setAutocommit: (id: number, on: boolean) => request<SessionInfo>('POST', `/sessions/${id}/autocommit`, { on }),
    commit: (id: number) => request<SessionInfo>('POST', `/sessions/${id}/commit`),
    rollback: (id: number) => request<SessionInfo>('POST', `/sessions/${id}/rollback`),
    reconnect: (id: number) => request<SessionInfo>('POST', `/sessions/${id}/reconnect`),
    /** 切换会话的当前 schema；合成的 schema（SQL Server）切到其中的库。 */
    setSchema: (id: number, schema: string) =>
      request<SessionInfo>('POST', `/sessions/${id}/schema`, { schema: sessionSchema(schema) }),
    /** 会话的 WebSocket 地址。浏览器的 WebSocket 不能带请求头，令牌和语言放在查询参数里。 */
    wsUrl: (sessionId: number, loc: { protocol: string; host: string } = window.location) =>
      `${loc.protocol === 'https:' ? 'wss' : 'ws'}://${loc.host}/api/sessions/${sessionId}/ws?token=${encodeURIComponent(token)}&lang=${currentLang()}`,
  }
}

export type Api = ReturnType<typeof createApi>
