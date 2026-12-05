// 连接对话框的表单（M1 设计稿第 2 部分）：表单值与后端的连接配置（ProfileInput）互相转换，以及校验。纯逻辑，单独测试。

import type { DriverId, Environment, Profile, ProfileInput, ServerSummary } from '../../shared/api'
import { t } from '../../shared/i18n'
import { variantName } from '../editor/dialect'
import { type ProductId, baseProduct, product, productLabel, productOf, productVariant } from './products'

/** `none` 只有 SQL Server 有：登录也不加密，给只会 TLS 1.0 的老版本（没打补丁的 2008 R2 等）用。 */
export type TlsMode = 'disable' | 'require' | 'verify' | 'none'

/** SQL Server 的认证方式：SQL 账号、指定 Windows 账号、当前 Windows 用户（服务端进程的身份）。 */
export type SqlServerAuth = 'sql' | 'windows' | 'integrated'

export type ClientKind = 'native' | 'jdbc'

export type SshAuth = 'password' | 'key'
export type ProxyKind = 'none' | 'socks5' | 'http'

export interface ConnectionForm {
  name: string
  /** 选的产品；驱动由产品决定。 */
  product: ProductId
  driver: DriverId
  host: string
  port: number
  user: string
  password: string
  /** 保存密码（存系统钥匙串，或主密码加密的本地密码库）。 */
  savePassword: boolean
  /** MySQL 系、PG 系：默认库；Oracle：服务名；达梦：登录后切换到的模式。 */
  database: string
  /** 只用于 Oracle：用 SID 而不是服务名连接。 */
  oracleSid: string
  environment: Environment
  color: string
  tls: TlsMode
  tlsCa: string
  /** 只用于 SQL Server：认证方式、命名实例、信任服务器证书。 */
  sqlAuth: SqlServerAuth
  instance: string
  trustCert: boolean
  /** 只用于 Oracle、达梦：用原生客户端还是 JDBC 驱动；JDBC 驱动所在目录（留空用内置的）。 */
  client: ClientKind
  jdbcDir: string
  /** 只用于 GBase 8s：服务器名（必填）、DB_LOCALE。 */
  serverName: string
  dbLocale: string
  /** 只用于通用 JDBC：JDBC URL、驱动类名；驱动 jar 所在目录放在 jdbcDir。 */
  jdbcUrl: string
  driverClass: string
  /** 只用于 SQLite：只读打开；文件不存在时新建。数据库文件的路径放在 database。 */
  readOnly: boolean
  createFile: boolean
  /** 只用于 H2：连本机的嵌入式库文件（不填主机，文件路径放在 database，选项同 SQLite），否则连 TCP 服务器。 */
  h2File: boolean
  /** AI 补注释时可以带几行样例数据（选项 ai_samples）。 */
  aiSamples: boolean
  /** 本机智能体可以通过 MCP 查这个连接（选项 mcp_access）。 */
  mcpAccess: boolean
  timeoutSecs: number
  /** SSH 隧道：开关、跳板机、认证方式（密码 / 私钥文件）、私钥路径。 */
  ssh: boolean
  sshHost: string
  sshPort: number
  sshUser: string
  sshAuth: SshAuth
  sshKey: string
  /** 代理（和 SSH 隧道二选一）：类型、地址、用户名（可不填）。 */
  proxy: ProxyKind
  proxyHost: string
  proxyPort: number
  proxyUser: string
  /** SSH 密码、私钥口令或代理密码；编辑时留空表示沿用已保存的。 */
  sshSecret: string
  /** 其他驱动参数，一行一个 `键=值`。 */
  extra: string
}

/** 新建连接时可选的驱动，按界面上的顺序。 */
/** 达梦和 GoldenDB 只走 JDBC，Oracle 可选。 */
export function usesJdbc(f: { driver: DriverId; client: ClientKind; product?: ProductId }): boolean {
  return (
    f.driver === 'dameng' ||
    f.product === 'oceanbase_oracle' ||
    f.product === 'goldendb' ||
    (f.driver === 'oracle' && f.client === 'jdbc')
  )
}

export const DRIVER_IDS: DriverId[] = ['mysql', 'postgres', 'oracle', 'dameng', 'sqlserver', 'informix', 'db2', 'h2', 'sqlite', 'jdbc']

/** 驱动的显示名称（如「MySQL 系」）。 */
export function driverLabel(driver: DriverId): string {
  return t(`connections.driver.${driver}.label`)
}

/** 驱动的说明（包含哪些兼容库、需要什么客户端库）。 */
export function driverNote(driver: DriverId): string {
  return t(`connections.driver.${driver}.note`)
}

export const DEFAULT_PORTS: Record<DriverId, number> = { mysql: 3306, postgres: 5432, oracle: 1521, dameng: 5236, sqlserver: 1433, informix: 9088, db2: 50000, h2: 9092, sqlite: 0, jdbc: 0 }

/** 「数据库」一栏在各驱动下的含义。 */
export function databaseLabel(driver: DriverId): string {
  return t(`connections.databaseLabel.${driver}`)
}

/** MySQL 系、PG 系（M0-4b）和 SQL Server 支持 TLS 选项。 */
export function supportsTls(driver: DriverId): boolean {
  return driver === 'mysql' || driver === 'postgres' || driver === 'sqlserver'
}

/** 当前 Windows 用户认证、SQLite 不需要填用户名和密码。 */
export function needsCredentials(f: Pick<ConnectionForm, 'driver' | 'sqlAuth'>): boolean {
  return !(f.driver === 'sqlserver' && f.sqlAuth === 'integrated') && f.driver !== 'sqlite'
}

/** 库就是本机文件（SQLite）：没有主机、端口、账号。 */
export function isFileDb(driver: DriverId): boolean {
  return driver === 'sqlite'
}

/** H2 的本机嵌入式库文件：和 SQLite 一样没有主机、端口，但要账号。 */
export function isH2File(f: Pick<ConnectionForm, 'driver' | 'h2File'>): boolean {
  return f.driver === 'h2' && f.h2File
}

/** 表单是不是没有主机和端口：本机文件、通用 JDBC、H2 的嵌入式文件。 */
export function hostlessForm(f: Pick<ConnectionForm, 'driver' | 'h2File'>): boolean {
  return isHostless(f.driver) || isH2File(f)
}

/** 用户自带驱动的 JDBC 连接：地址在 URL 里，没有主机、端口，不能走 SSH 隧道或代理，只能查询、浏览、导出。 */
export function isGenericJdbc(driver: DriverId | undefined): boolean {
  return driver === 'jdbc'
}

/** 没有主机和端口的连接（本机文件、通用 JDBC）。 */
export function isHostless(driver: DriverId): boolean {
  return isFileDb(driver) || isGenericJdbc(driver)
}

/** 把填写的文件路径拆成所在目录和文件名，供文件对话框定位；没有目录部分时只给文件名。 */
export function splitFilePath(path: string): { directory?: string; fileName?: string } {
  const p = path.trim()
  const i = Math.max(p.lastIndexOf('/'), p.lastIndexOf('\\'))
  const fileName = p.slice(i + 1) || undefined
  if (i < 0) return { fileName }
  let directory = p.slice(0, i)
  // 盘符根目录要带上分隔符（`C:` 指的是该盘的当前目录），`/x.db` 的目录是 `/`
  if (directory === '' || /^[A-Za-z]:$/.test(directory)) directory += p[i]
  return { directory, fileName }
}

/** 选好文件后填入路径；名称没填，或还是上一个文件的文件名（自动填的）时，跟着换成新文件名。 */
export function pickedFile<F extends Pick<ConnectionForm, 'name' | 'database'>>(f: F, path: string): F {
  const previous = splitFilePath(f.database).fileName
  const auto = f.name === '' || f.name === previous
  return { ...f, database: path, name: auto ? (splitFilePath(path).fileName ?? '') : f.name }
}

export function emptyForm(id: ProductId = 'mysql'): ConnectionForm {
  const p = product(id)
  return {
    name: '',
    product: id,
    driver: p.driver,
    host: '127.0.0.1',
    port: p.port,
    user: '',
    password: '',
    savePassword: true,
    database: '',
    oracleSid: '',
    environment: 'none',
    color: '',
    tls: 'disable',
    tlsCa: '',
    sqlAuth: 'sql',
    instance: '',
    client: 'native',
    jdbcDir: '',
    jdbcUrl: '',
    driverClass: '',
    serverName: '',
    dbLocale: '',
    readOnly: false,
    createFile: false,
    h2File: false,
    aiSamples: false,
    mcpAccess: false,
    trustCert: false,
    timeoutSecs: 10,
    ssh: false,
    sshHost: '',
    sshPort: 22,
    sshUser: '',
    sshAuth: 'password',
    sshKey: '',
    proxy: 'none',
    proxyHost: '',
    proxyPort: 1080,
    proxyUser: '',
    sshSecret: '',
    extra: '',
  }
}

/** 换驱动时：端口还是上一个驱动的默认值，就换成新驱动的默认值；不支持 TLS 的驱动关掉 TLS。 */
export function switchDriver(f: ConnectionForm, driver: DriverId): ConnectionForm {
  const port = f.port === DEFAULT_PORTS[f.driver] ? DEFAULT_PORTS[driver] : f.port
  const tls = !supportsTls(driver) || (f.tls === 'none' && driver !== 'sqlserver') ? 'disable' : f.tls
  return { ...f, driver, port, tls, tlsCa: supportsTls(driver) ? f.tlsCa : '' }
}

/** 换产品：驱动跟着换；端口还是上一个产品的默认值，就换成新产品的默认值。 */
export function switchProduct(f: ConnectionForm, id: ProductId): ConnectionForm {
  const next = product(id)
  const port = f.port === product(f.product).port ? next.port : f.port
  return { ...switchDriver(f, next.driver), product: id, port }
}

const KNOWN_OPTIONS = ['tls', 'tls_ca', 'sid', 'auth', 'instance', 'client', 'jdbc_kind', 'jdbc_dir', 'jdbc_url', 'driver_class', 'server_name', 'db_locale', 'trust_server_certificate', 'read_only', 'create', 'ai_samples', 'mcp_access', 'ssh', 'ssh_host', 'ssh_port', 'ssh_user', 'ssh_auth', 'ssh_key', 'proxy', 'proxy_host', 'proxy_port', 'proxy_user']

export function fromProfile(p: Profile, hasPassword: boolean): ConnectionForm {
  const opts = p.options ?? {}
  const extra = Object.entries(opts)
    .filter(([k]) => !KNOWN_OPTIONS.includes(k))
    .map(([k, v]) => `${k}=${v}`)
    .join('\n')
  const tls: TlsMode =
    opts.tls === 'require' || opts.tls === 'verify' || (opts.tls === 'none' && p.driver === 'sqlserver') ? opts.tls : 'disable'
  return {
    name: p.name,
    product: productOf(p.driver, p.product),
    driver: p.driver,
    host: p.host,
    port: p.port,
    user: p.user,
    password: '',
    savePassword: hasPassword,
    database: p.database ?? '',
    oracleSid: opts.sid ?? '',
    environment: p.environment ?? 'none',
    color: p.color ?? '',
    tls,
    tlsCa: opts.tls_ca ?? '',
    sqlAuth: opts.auth === 'windows' || opts.auth === 'integrated' ? opts.auth : 'sql',
    instance: opts.instance ?? '',
    client: opts.client === 'jdbc' ? 'jdbc' : 'native',
    jdbcDir: opts.jdbc_dir ?? '',
    jdbcUrl: opts.jdbc_url ?? '',
    driverClass: opts.driver_class ?? '',
    serverName: opts.server_name ?? '',
    dbLocale: opts.db_locale ?? '',
    readOnly: opts.read_only === '1',
    createFile: opts.create === '1',
    h2File: p.driver === 'h2' && !p.host.trim(),
    aiSamples: opts.ai_samples === '1',
    mcpAccess: opts.mcp_access === '1',
    trustCert: opts.trust_server_certificate === 'true',
    timeoutSecs: p.connect_timeout_secs ?? 10,
    ssh: opts.ssh === '1',
    sshHost: opts.ssh_host ?? '',
    sshPort: Number(opts.ssh_port) || 22,
    sshUser: opts.ssh_user ?? '',
    sshAuth: opts.ssh_auth === 'key' ? 'key' : 'password',
    sshKey: opts.ssh_key ?? '',
    proxy: opts.proxy === 'socks5' || opts.proxy === 'http' ? opts.proxy : 'none',
    proxyHost: opts.proxy_host ?? '',
    proxyPort: Number(opts.proxy_port) || (opts.proxy === 'http' ? 8080 : 1080),
    proxyUser: opts.proxy_user ?? '',
    sshSecret: '',
    extra,
  }
}

/** 连接走 SSH 隧道或代理：要带上 SSH 密码、私钥口令或代理密码。 */
export function usesNetworkSecret(f: ConnectionForm): boolean {
  return !hostlessForm(f) && (f.ssh || f.proxy !== 'none')
}

export function toProfileInput(f: ConnectionForm): ProfileInput {
  const options: Record<string, string> = {}
  for (const line of f.extra.split('\n')) {
    const i = line.indexOf('=')
    if (i > 0) options[line.slice(0, i).trim()] = line.slice(i + 1).trim()
  }
  if (f.aiSamples) options.ai_samples = '1'
  if (f.mcpAccess) options.mcp_access = '1'
  if (supportsTls(f.driver) && f.product !== 'goldendb' && f.tls !== 'disable') {
    options.tls = f.tls
    if (f.tls === 'verify' && f.tlsCa.trim()) options.tls_ca = f.tlsCa.trim()
  }
  if (f.driver === 'oracle' && f.oracleSid.trim()) options.sid = f.oracleSid.trim()
  if (f.ssh && !hostlessForm(f)) {
    options.ssh = '1'
    options.ssh_host = f.sshHost.trim()
    options.ssh_port = String(f.sshPort)
    options.ssh_user = f.sshUser.trim()
    options.ssh_auth = f.sshAuth
    if (f.sshAuth === 'key') options.ssh_key = f.sshKey.trim()
  } else if (f.proxy !== 'none' && !hostlessForm(f)) {
    options.proxy = f.proxy
    options.proxy_host = f.proxyHost.trim()
    options.proxy_port = String(f.proxyPort)
    if (f.proxyUser.trim()) options.proxy_user = f.proxyUser.trim()
  }
  if (f.driver === 'sqlserver') {
    if (f.sqlAuth !== 'sql') options.auth = f.sqlAuth
    if (f.instance.trim()) options.instance = f.instance.trim()
    if (f.trustCert) options.trust_server_certificate = 'true'
  }
  if (f.driver === 'dameng' && f.jdbcDir.trim()) options.jdbc_dir = f.jdbcDir.trim()
  if (f.driver === 'oracle' && usesJdbc(f)) {
    options.client = 'jdbc'
    if (f.jdbcDir.trim()) options.jdbc_dir = f.jdbcDir.trim()
    if (f.product === 'oceanbase_oracle') options.jdbc_kind = 'oceanbase'
  }
  if (f.product === 'goldendb') {
    options.client = 'jdbc'
    options.jdbc_kind = 'goldendb'
    if (f.jdbcDir.trim()) options.jdbc_dir = f.jdbcDir.trim()
  }
  if (f.driver === 'informix') {
    if (f.serverName.trim()) options.server_name = f.serverName.trim()
    if (f.dbLocale.trim()) options.db_locale = f.dbLocale.trim()
  }
  if (isGenericJdbc(f.driver)) {
    options.jdbc_url = f.jdbcUrl.trim()
    options.driver_class = f.driverClass.trim()
    if (f.jdbcDir.trim()) options.jdbc_dir = f.jdbcDir.trim()
    return {
      name: f.name.trim(),
      driver: f.driver,
      host: '',
      port: 0,
      user: f.user.trim(),
      database: null,
      options,
      environment: f.environment,
      color: f.color.trim() || null,
      connect_timeout_secs: f.timeoutSecs,
      product: f.product,
    }
  }
  // H2 可以换自己的驱动 jar 目录（默认用随包的）
  if (f.driver === 'h2' && f.jdbcDir.trim()) options.jdbc_dir = f.jdbcDir.trim()
  if (isFileDb(f.driver) || isH2File(f)) {
    if (f.readOnly) options.read_only = '1'
    if (f.createFile && !f.readOnly) options.create = '1'
    return {
      name: f.name.trim(),
      driver: f.driver,
      host: '',
      port: 0,
      user: isH2File(f) ? f.user.trim() : '',
      database: f.database.trim() || null,
      options,
      environment: f.environment,
      color: f.color.trim() || null,
      connect_timeout_secs: f.timeoutSecs,
      product: f.product,
    }
  }
  return {
    name: f.name.trim(),
    driver: f.driver,
    host: f.host.trim(),
    port: f.port,
    user: f.user.trim(),
    database: f.database.trim() || null,
    options,
    environment: f.environment,
    color: f.color.trim() || null,
    connect_timeout_secs: f.timeoutSecs,
    product: f.product,
  }
}

/** 校验，返回 字段 → 错误说明；没有错误时为空对象。 */
export function validate(f: ConnectionForm): Partial<Record<keyof ConnectionForm, string>> {
  const e: Partial<Record<keyof ConnectionForm, string>> = {}
  if (!f.name.trim()) e.name = t('connections.validate.nameRequired')
  if (isFileDb(f.driver) || isH2File(f)) {
    if (!f.database.trim()) e.database = t('connections.validate.fileRequired')
  } else if (isGenericJdbc(f.driver)) {
    if (!f.jdbcUrl.trim().startsWith('jdbc:')) e.jdbcUrl = t('connections.validate.jdbcUrlRequired')
    if (!/^[\w.$]+$/.test(f.driverClass.trim())) e.driverClass = t('connections.validate.driverClassRequired')
    if (!f.jdbcDir.trim()) e.jdbcDir = t('connections.validate.jdbcDirRequired')
  } else {
    if (!f.host.trim()) e.host = t('connections.validate.hostRequired')
    if (!Number.isInteger(f.port) || f.port < 1 || f.port > 65535) e.port = t('connections.validate.portRange')
  }
  // 通用 JDBC 的账号可以不填（如嵌入式库）
  if (needsCredentials(f) && !isGenericJdbc(f.driver) && !f.user.trim()) e.user = t('connections.validate.userRequired')
  // “本机”只给本机地址（后端保存时同样检查）
  if (f.environment === 'none' && !hostlessForm(f) && f.host.trim() && !isLoopback(f.host)) {
    e.environment = t('connections.validate.localNotLoopback', { host: f.host.trim() })
  }
  if (f.ssh && !hostlessForm(f)) {
    if (!f.sshHost.trim()) e.sshHost = t('connections.validate.sshHostRequired')
    if (!Number.isInteger(f.sshPort) || f.sshPort < 1 || f.sshPort > 65535) e.sshPort = t('connections.validate.portRange')
    if (!f.sshUser.trim()) e.sshUser = t('connections.validate.sshUserRequired')
    if (f.sshAuth === 'key' && !f.sshKey.trim()) e.sshKey = t('connections.validate.sshKeyRequired')
  } else if (f.proxy !== 'none' && !hostlessForm(f)) {
    if (!f.proxyHost.trim()) e.proxyHost = t('connections.validate.proxyHostRequired')
    if (!Number.isInteger(f.proxyPort) || f.proxyPort < 1 || f.proxyPort > 65535) e.proxyPort = t('connections.validate.portRange')
  }
  if (f.driver === 'informix' && !f.serverName.trim()) e.serverName = t('connections.validate.serverNameRequired')
  // Db2 的 JDBC URL 里库名必填（jdbc:db2://主机:端口/库名）
  if (f.driver === 'db2' && !f.database.trim()) e.database = t('connections.validate.databaseRequired')
  // H2 服务器上的库名必填（jdbc:h2:tcp://主机:端口/库名）
  if (f.driver === 'h2' && !f.h2File && !f.database.trim()) e.database = t('connections.validate.databaseRequired')
  if (f.driver === 'oracle' && f.product !== 'oceanbase_oracle' && !f.database.trim() && !f.oracleSid.trim()) {
    e.database = t('connections.validate.serviceOrSidRequired')
  }
  if (!Number.isInteger(f.timeoutSecs) || f.timeoutSecs < 1 || f.timeoutSecs > 600) {
    e.timeoutSecs = t('connections.validate.timeoutRange')
  }
  for (const line of f.extra.split('\n')) {
    if (line.trim() && line.indexOf('=') <= 0) {
      e.extra = t('connections.validate.extraBadLine', { line: line.trim() })
      break
    }
  }
  return e
}

/** 本机地址：127.0.0.0/8、::1、localhost（与后端 profile::is_loopback 相同）。 */
export function isLoopback(host: string): boolean {
  const h = host.trim().replace(/^\[|\]$/g, '').toLowerCase()
  return h === 'localhost' || h === '::1' || /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(h)
}

/** 测试连接成功后显示的服务器版本：有的数据库（如 PostgreSQL）返回的版本字符串已经带产品名，不再重复。 */
export function serverText(s: ServerSummary): string {
  return s.version.startsWith(s.product) ? s.version : `${s.product} ${s.version}`
}

/** 连接列表、状态栏中的数据库名称和图标：连接过时按识别出的变体；没连接过时按新建时选的产品，没有选或选的是标准库时按驱动。 */
export function profileKind(p: Pick<Profile, 'driver' | 'variant' | 'product'>): { label: string; icon: string | null } {
  if (p.variant) return { label: variantName(p.variant) ?? driverLabel(p.driver), icon: p.variant }
  const id = productOf(p.driver, p.product)
  return id === baseProduct(p.driver) ? { label: driverLabel(p.driver), icon: null } : { label: productLabel(id), icon: id }
}

/** 测试连接成功后另外显示的说明：兼容模式、未适配的模式、所选产品与识别结果不一致。 */
export function serverNotes(s: ServerSummary, chosen: ProductId): { text: string; warn: boolean }[] {
  const out: { text: string; warn: boolean }[] = []
  if (s.mode) {
    const key = s.unadapted_mode ? 'connections.dialog.modeUnadapted' : s.compat === 'oracle' ? 'connections.dialog.modeOracle' : 'connections.dialog.modeNative'
    out.push({ text: t(key, { mode: s.mode }), warn: s.unadapted_mode })
  }
  const detected = productOf(product(chosen).driver, s.variant)
  // 选的是标准库（如 PostgreSQL）而识别出兼容库时不算不一致：较早的连接都按驱动选的
  if (productVariant(chosen) !== productVariant(detected) && chosen !== product(chosen).driver) {
    out.push({ text: t('connections.dialog.productMismatch', { chosen: productLabel(chosen), detected: s.variant_name }), warn: true })
  }
  return out
}
