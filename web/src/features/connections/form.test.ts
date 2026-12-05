import { describe, expect, it } from 'vitest'

import type { Profile } from '../../shared/api'
import i18n from '../../shared/i18n'
import {
  DRIVER_IDS,
  databaseLabel,
  driverLabel,
  emptyForm,
  fromProfile,
  hostlessForm,
  pickedFile,
  profileKind,
  serverNotes,
  serverText,
  splitFilePath,
  switchDriver,
  switchProduct,
  toProfileInput,
  usesNetworkSecret,
  validate,
} from './form'

describe('OceanBase 的 Oracle 模式', () => {
  it('固定走 JDBC，不要求服务名', () => {
    const f = { ...switchProduct(emptyForm(), 'oceanbase_oracle'), name: 'ob', host: 'h', user: 'u@t' }
    expect([f.driver, f.port]).toEqual(['oracle', 2881])
    const o = toProfileInput(f).options
    expect([o?.client, o?.jdbc_kind]).toEqual(['jdbc', 'oceanbase'])
    const g = { ...switchProduct(emptyForm(), 'goldendb'), name: 'g', host: 'h', user: 'u', jdbcDir: 'D:/jdbc' }
    expect(toProfileInput(g).options).toMatchObject({ client: 'jdbc', jdbc_kind: 'goldendb', jdbc_dir: 'D:/jdbc' })
    expect(validate(f).database).toBeUndefined()
    expect(fromProfile({ ...toProfileInput(f), id: 'x' } as Parameters<typeof fromProfile>[0], false).product).toBe('oceanbase_oracle')
  })
})

describe('连接表单', () => {
  it('换驱动时跟着换默认端口，手改过的端口保留；不支持 TLS 的驱动关掉 TLS', () => {
    let f = emptyForm('mysql')
    f = switchDriver({ ...f, tls: 'require' }, 'postgres')
    expect([f.port, f.tls]).toEqual([5432, 'require'])
    f = switchDriver({ ...f, port: 15432 }, 'oracle')
    expect([f.port, f.tls]).toEqual([15432, 'disable'])
  })

  it('转成连接配置：TLS、Oracle SID、其他参数放进 options，空值转 null', () => {
    const f = {
      ...emptyForm('postgres'),
      name: ' dev-pg ',
      host: 'db.local',
      user: 'app',
      tls: 'verify' as const,
      tlsCa: 'C:\\ca.pem',
      extra: 'application_name=datluma\n\n',
    }
    expect(toProfileInput(f)).toEqual({
      name: 'dev-pg',
      driver: 'postgres',
      host: 'db.local',
      port: 5432,
      user: 'app',
      database: null,
      options: { application_name: 'datluma', tls: 'verify', tls_ca: 'C:\\ca.pem' },
      environment: 'none',
      color: null,
      connect_timeout_secs: 10,
      product: 'postgres',
    })
    const o = toProfileInput({ ...emptyForm('oracle'), name: 'o', user: 'u', oracleSid: 'ORCL', tls: 'require' })
    expect(o.options).toEqual({ sid: 'ORCL' })
  })

  it('SQL Server 的“不加密”（tls=none）能存能读，换成别的驱动退回关闭', () => {
    const f = { ...switchProduct(emptyForm(), 'sqlserver'), name: 'old', user: 'sa', tls: 'none' as const }
    const input = toProfileInput(f)
    expect(input.options).toMatchObject({ tls: 'none' })
    expect(fromProfile({ id: 'x', ...input }, false).tls).toBe('none')
    expect(fromProfile({ id: 'y', ...input, driver: 'postgres' }, false).tls).toBe('disable')
    expect(switchProduct(f, 'postgres').tls).toBe('disable')
  })

  it('SQL Server：认证方式、实例名、信任证书放进 options，当前 Windows 用户不要求用户名（M6a）', () => {
    const f = { ...switchProduct(emptyForm(), 'sqlserver'), name: 'ms', sqlAuth: 'windows' as const, user: 'HOST\\u', instance: 'SQLEXPRESS', trustCert: true, tls: 'require' as const }
    expect(f.port).toBe(1433)
    const input = toProfileInput(f)
    expect(input.options).toEqual({ auth: 'windows', instance: 'SQLEXPRESS', trust_server_certificate: 'true', tls: 'require' })
    const back = fromProfile({ id: 'x', ...input }, false)
    expect([back.sqlAuth, back.instance, back.trustCert, back.extra]).toEqual(['windows', 'SQLEXPRESS', true, ''])
    const integrated = { ...f, sqlAuth: 'integrated' as const, user: '' }
    expect(validate(integrated).user).toBeUndefined()
    expect(validate({ ...f, user: '' }).user).toBeDefined()
    expect(toProfileInput({ ...f, sqlAuth: 'sql' }).options?.auth).toBeUndefined()
  })

  it('从已保存的配置还原表单，已知选项拆回各自的字段', () => {
    const p: Profile = {
      id: 'p1',
      name: 'prod',
      driver: 'mysql',
      host: 'h',
      port: 3307,
      user: 'u',
      database: 'shop',
      options: { tls: 'require', charset: 'utf8mb4' },
      environment: 'prod',
      color: null,
      connect_timeout_secs: 20,
    }
    const f = fromProfile(p, true)
    expect([f.tls, f.extra, f.environment, f.savePassword, f.password, f.timeoutSecs]).toEqual([
      'require',
      'charset=utf8mb4',
      'prod',
      true,
      '',
      20,
    ])
    expect(toProfileInput(f)).toMatchObject({ options: { tls: 'require', charset: 'utf8mb4' }, database: 'shop' })
  })

  it('校验必填项、端口、Oracle 服务名、参数格式', () => {
    expect(Object.keys(validate(emptyForm()))).toEqual(['name', 'user'])
    const ok = { ...emptyForm('oracle'), name: 'o', user: 'u', database: 'FREEPDB1' }
    expect(validate(ok)).toEqual({})
    expect(validate({ ...ok, database: '' }).database).toBe('填写服务名或 SID')
    expect(validate({ ...ok, port: 70000 }).port).toBeDefined()
    expect(validate({ ...ok, extra: 'a=1\nbad' }).extra).toContain('bad')
  })

  it('按产品选：驱动和默认端口跟着换，手改过的端口保留；配置记下产品，旧配置按驱动还原', () => {
    let f = switchProduct(emptyForm(), 'tidb')
    expect([f.driver, f.port]).toEqual(['mysql', 4000])
    f = switchProduct(f, 'kingbase')
    expect([f.driver, f.port]).toEqual(['postgres', 54321])
    f = switchProduct({ ...f, port: 6000 }, 'opengauss')
    expect([f.driver, f.port, toProfileInput(f).product]).toEqual(['postgres', 6000, 'opengauss'])
    const p = { id: 'p', name: 'n', driver: 'mysql' as const, host: 'h', port: 2881, user: 'u' }
    expect(fromProfile({ ...p, product: 'oceanbase' }, false).product).toBe('oceanbase')
    expect(fromProfile(p, false).product).toBe('mysql')
    // 与驱动对不上的值按驱动处理
    expect(fromProfile({ ...p, product: 'kingbase' }, false).product).toBe('mysql')
  })

  it('连接列表中的名称：连接过按变体，没连接过按选的产品，标准库和没选时按驱动', () => {
    expect(profileKind({ driver: 'postgres', variant: 'kingbase', product: 'opengauss' })).toEqual({ label: 'KingbaseES', icon: 'kingbase' })
    expect(profileKind({ driver: 'postgres', product: 'kingbase' })).toEqual({ label: '人大金仓', icon: 'kingbase' })
    expect(profileKind({ driver: 'postgres', product: 'postgres' })).toEqual({ label: 'PostgreSQL 系', icon: null })
    expect(profileKind({ driver: 'mysql' })).toEqual({ label: 'MySQL 系', icon: null })
  })

  it('测试连接的说明：兼容模式、未适配的模式、所选产品与识别结果不一致', () => {
    const s = { product: 'PostgreSQL', version: 'v', variant: 'kingbase', variant_name: '人大金仓', version_code: 120100 }
    const oracle = { ...s, compat: 'oracle' as const, mode: 'oracle', unadapted_mode: false }
    expect(serverNotes(oracle, 'kingbase')).toEqual([{ text: expect.stringContaining('兼容模式：oracle'), warn: false }])
    // 选标准库而识别出兼容库不算不一致
    expect(serverNotes(oracle, 'postgres')).toHaveLength(1)
    const b = { ...s, variant: 'opengauss', variant_name: 'openGauss', compat: 'native' as const, mode: 'B', unadapted_mode: true }
    expect(serverNotes(b, 'kingbase').map((n) => n.warn)).toEqual([true, true])
    expect(serverNotes(b, 'kingbase')[1].text).toBe('选的是 人大金仓，实际识别为 openGauss，按识别结果处理')
    const pg = { ...s, variant: 'postgres', variant_name: 'PostgreSQL', compat: 'native' as const, mode: null, unadapted_mode: false }
    expect(serverNotes(pg, 'postgres')).toEqual([])
    // GBase 8c 的内核是 openGauss：识别为 openGauss 不算不一致，识别成别的才提示
    const og = { ...pg, variant: 'opengauss', variant_name: 'openGauss' }
    expect(serverNotes(og, 'gbase8c')).toEqual([])
    expect(serverNotes(pg, 'gbase8c').map((n) => n.warn)).toEqual([true])
    // 提交时记所选的型号；编辑时选回 GBase 8c
    const g8c = { ...switchProduct(emptyForm(), 'gbase8c'), name: 'c', host: 'h', user: 'u' }
    expect(toProfileInput(g8c).product).toBe('gbase8c')
    expect(fromProfile({ ...toProfileInput(g8c), id: 'x', variant: 'opengauss' } as Profile, false).product).toBe('gbase8c')
  })

  it('服务器版本说明不重复产品名', () => {
    const s = (product: string, version: string) => ({
      product,
      version,
      variant: 'x',
      variant_name: 'x',
      version_code: null,
      compat: 'native' as const,
      mode: null,
      unadapted_mode: false,
    })
    expect(serverText(s('PostgreSQL', 'PostgreSQL 18.6 on x86_64'))).toBe('PostgreSQL 18.6 on x86_64')
    expect(serverText(s('MySQL', '9.7.4'))).toBe('MySQL 9.7.4')
  })

  it('驱动名称、字段名、校验信息按调用时的界面语言翻译', async () => {
    expect(DRIVER_IDS.map(driverLabel)).toEqual(['MySQL 系', 'PostgreSQL 系', 'Oracle', '达梦 DM', 'SQL Server', 'GBase 8s', 'IBM Db2 LUW', 'H2', 'SQLite', '通用 JDBC'])
    try {
      await i18n.changeLanguage('en')
      expect(DRIVER_IDS.map(driverLabel)).toEqual(['MySQL family', 'PostgreSQL family', 'Oracle', 'DM (Dameng)', 'SQL Server', 'GBase 8s', 'IBM Db2 LUW', 'H2', 'SQLite', 'Generic JDBC'])
      expect(databaseLabel('oracle')).toBe('Service Name')
      expect(validate(emptyForm()).name).toBe('Enter a connection name')
      expect(validate({ ...emptyForm(), extra: 'bad' }).extra).toBe('Unrecognized line: bad (expected key=value)')
    } finally {
      await i18n.changeLanguage('zh-CN')
    }
  })
})

describe('通用 JDBC', () => {
  it('URL、驱动类、jar 目录放进 options，没有主机和端口，用户名可空', () => {
    const f = { ...emptyForm(), driver: 'jdbc' as const, product: 'jdbc' as const, name: 'h2', jdbcUrl: 'jdbc:h2:mem:t', driverClass: 'org.h2.Driver', jdbcDir: 'D:\drivers' }
    expect(validate(f)).toEqual({})
    const input = toProfileInput(f)
    expect(input).toMatchObject({ driver: 'jdbc', host: '', port: 0 })
    expect(input.options).toMatchObject({ jdbc_url: 'jdbc:h2:mem:t', driver_class: 'org.h2.Driver', jdbc_dir: 'D:\drivers' })
    const bad = validate({ ...f, jdbcUrl: 'h2:mem', driverClass: 'org h2', jdbcDir: '' })
    expect(Object.keys(bad).sort()).toEqual(['driverClass', 'jdbcDir', 'jdbcUrl'])
  })
})

describe('AI 选项', () => {
  it('样例数据和 MCP 访问放进 options，读回时不进其他参数', () => {
    const f = { ...emptyForm(), name: 'x', host: 'h', user: 'u', aiSamples: true, mcpAccess: true }
    const input = toProfileInput(f)
    expect(input.options).toMatchObject({ ai_samples: '1', mcp_access: '1' })
    const back = fromProfile({ ...input, id: 'p' } as Profile, false)
    expect([back.aiSamples, back.mcpAccess, back.extra]).toEqual([true, true, ''])
    expect(toProfileInput(emptyForm()).options).not.toHaveProperty('ai_samples')
  })
})

describe('SQLite', () => {
  const f = { ...emptyForm('sqlite'), name: 'app' }

  it('只要文件，不要主机、端口、账号', () => {
    expect(validate(f).database).toBeTruthy()
    const ok = { ...f, database: 'D:/data/app.db' }
    expect(validate(ok)).toEqual({})
    const input = toProfileInput({ ...ok, readOnly: true, createFile: true })
    expect([input.host, input.port, input.user, input.database]).toEqual(['', 0, '', 'D:/data/app.db'])
    // 只读时不新建文件
    expect(input.options).toEqual({ read_only: '1' })
    expect(toProfileInput({ ...ok, createFile: true }).options).toEqual({ create: '1' })
  })

  it('从连接配置读回选项', () => {
    const back = fromProfile({ id: '1', ...toProfileInput({ ...f, database: '/a.db', createFile: true }), variant: null }, false)
    expect([back.product, back.createFile, back.readOnly, back.extra]).toEqual(['sqlite', true, false, ''])
  })
})

describe('GBase 8s', () => {
  const gbase = { ...emptyForm(), name: 'g', host: 'h', user: 'u', product: 'gbase8s' as const, driver: 'informix' as const }

  it('服务器名和 DB_LOCALE 进入连接选项', () => {
    const input = toProfileInput({ ...gbase, serverName: ' gbase01 ', dbLocale: '' })
    expect(input.options).toMatchObject({ server_name: 'gbase01' })
    expect(input.options).not.toHaveProperty('db_locale')
  })

  it('必须填服务器名', () => {
    expect(validate({ ...gbase, serverName: '' }).serverName).toBeTruthy()
    expect(validate({ ...gbase, serverName: 'gbase01' }).serverName).toBeUndefined()
  })
})

describe('Db2', () => {
  const db2 = { ...switchProduct(emptyForm(), 'db2'), name: 'd', host: 'h', user: 'u', environment: 'dev' as const }

  it('默认端口 50000，库名必填', () => {
    expect([db2.driver, db2.port]).toEqual(['db2', 50000])
    expect(validate(db2).database).toBeTruthy()
    expect(validate({ ...db2, database: 'DATLUMA' })).toEqual({})
  })

  it('库名照填，不写多余的选项', () => {
    const input = toProfileInput({ ...db2, database: ' DATLUMA ' })
    expect([input.driver, input.port, input.database]).toEqual(['db2', 50000, 'DATLUMA'])
    expect(input.options).toEqual({})
  })
})

describe('H2', () => {
  const h2 = { ...switchProduct(emptyForm(), 'h2'), name: 'h', host: 'h', user: 'sa', environment: 'dev' as const }

  it('默认连 TCP 服务器：端口 9092，库名必填', () => {
    expect([h2.driver, h2.port, h2.h2File]).toEqual(['h2', 9092, false])
    expect(validate(h2).database).toBeTruthy()
    expect(validate({ ...h2, database: '~/test' })).toEqual({})
    const input = toProfileInput({ ...h2, database: ' app ' })
    expect([input.host, input.port, input.database]).toEqual(['h', 9092, 'app'])
    expect(input.options).toEqual({})
  })

  it('本机文件：不填主机，要文件和账号，带打开方式；读回来还是本机文件', () => {
    const f = { ...h2, h2File: true, ssh: true, sshHost: '' }
    expect(hostlessForm(f)).toBe(true)
    const e = validate(f)
    expect(e.database).toBeTruthy()
    expect(e.sshHost).toBeUndefined()
    expect(validate({ ...f, user: '' }).user).toBeTruthy()
    const input = toProfileInput({ ...f, database: 'D:\\data\\app.mv.db', createFile: true, jdbcDir: 'D:\\h2' })
    expect([input.host, input.port, input.user, input.database]).toEqual(['', 0, 'sa', 'D:\\data\\app.mv.db'])
    expect(input.options).toEqual({ create: '1', jdbc_dir: 'D:\\h2' })
    const back = fromProfile({ id: 'x', ...input }, false)
    expect([back.h2File, back.createFile, back.jdbcDir]).toEqual([true, true, 'D:\\h2'])
    expect(fromProfile({ id: 'y', ...toProfileInput({ ...h2, database: 'app' }) }, false).h2File).toBe(false)
  })
})

describe('JDBC 客户端', () => {
  it('Oracle 选 JDBC 时写入选项，读回来不变', () => {
    const f = { ...emptyForm('oracle'), name: 'o', host: 'h', user: 'u', database: 's', client: 'jdbc' as const, jdbcDir: 'D:\\jdbc' }
    const input = toProfileInput(f)
    expect(input.options).toMatchObject({ client: 'jdbc', jdbc_dir: 'D:\\jdbc' })
    const back = fromProfile({ ...input, id: '1', variant: null } as Profile, false)
    expect((back.client, back.jdbcDir)).toBe('D:\\jdbc')
  })

  it('默认用原生客户端，不写选项', () => {
    const input = toProfileInput({ ...emptyForm('dameng'), name: 'd', host: 'h', user: 'u' })
    expect(input.options).not.toHaveProperty('client')
  })
})

describe('splitFilePath', () => {
  it('拆出目录和文件名', () => {
    expect(splitFilePath('C:\\data\\app.db')).toEqual({ directory: 'C:\\data', fileName: 'app.db' })
    expect(splitFilePath('/home/u/app.db')).toEqual({ directory: '/home/u', fileName: 'app.db' })
  })

  it('根目录保留分隔符', () => {
    expect(splitFilePath('C:\\app.db')).toEqual({ directory: 'C:\\', fileName: 'app.db' })
    expect(splitFilePath('/app.db')).toEqual({ directory: '/', fileName: 'app.db' })
  })

  it('没有目录或没填时', () => {
    expect(splitFilePath('app.db')).toEqual({ fileName: 'app.db' })
    expect(splitFilePath('  ')).toEqual({ fileName: undefined })
  })
})

describe('pickedFile', () => {
  it('名称没填或是上一个文件名时跟着换', () => {
    expect(pickedFile({ name: '', database: '' }, '/d/a.db')).toEqual({ name: 'a.db', database: '/d/a.db' })
    expect(pickedFile({ name: 'a.db', database: '/d/a.db' }, '/d/b.db')).toEqual({ name: 'b.db', database: '/d/b.db' })
  })

  it('用户自己起的名称不动', () => {
    expect(pickedFile({ name: '订单库', database: '/d/a.db' }, '/d/b.db')).toEqual({ name: '订单库', database: '/d/b.db' })
  })
})

describe('SSH 隧道', () => {
  it('开了才放进 options，私钥认证带上路径，读回时不进其他参数', () => {
    const f = { ...emptyForm(), name: 'x', host: 'db', user: 'u', environment: 'dev' as const }
    expect(toProfileInput(f).options).not.toHaveProperty('ssh')
    const on = { ...f, ssh: true, sshHost: ' jump ', sshPort: 2222, sshUser: 'ops', sshAuth: 'key' as const, sshKey: '/k', sshSecret: 'x' }
    const input = toProfileInput(on)
    expect(input.options).toEqual({ ssh: '1', ssh_host: 'jump', ssh_port: '2222', ssh_user: 'ops', ssh_auth: 'key', ssh_key: '/k' })
    const back = fromProfile({ ...input, id: 'p' } as Profile, false)
    expect([back.ssh, back.sshHost, back.sshPort, back.sshUser, back.sshAuth, back.sshKey, back.sshSecret, back.extra]).toEqual([
      true, 'jump', 2222, 'ops', 'key', '/k', '', '',
    ])
    // SQLite 没有 SSH
    expect(toProfileInput({ ...on, ...switchProduct(on, 'sqlite'), database: 'a.db' }).options).not.toHaveProperty('ssh')
  })

  it('开了 SSH 要填主机、用户，私钥认证要选文件', () => {
    const f = { ...emptyForm(), name: 'x', user: 'u', ssh: true, sshPort: 0, sshAuth: 'key' as const }
    expect(Object.keys(validate(f)).sort()).toEqual(['sshHost', 'sshKey', 'sshPort', 'sshUser'])
    expect(validate({ ...f, sshHost: 'j', sshPort: 22, sshUser: 'o', sshKey: '/k' })).toEqual({})
  })
})

describe('代理', () => {
  it('选了才放进 options，用户名可不填，读回一致', () => {
    const f = { ...emptyForm(), name: 'x', host: 'db', user: 'u', environment: 'dev' as const }
    expect(usesNetworkSecret(f)).toBe(false)
    const on = { ...f, proxy: 'http' as const, proxyHost: ' p ', proxyPort: 3128 }
    expect(usesNetworkSecret(on)).toBe(true)
    const input = toProfileInput(on)
    expect(input.options).toEqual({ proxy: 'http', proxy_host: 'p', proxy_port: '3128' })
    const back = fromProfile({ ...toProfileInput({ ...on, proxyUser: 'pu' }), id: 'p' } as Profile, false)
    expect([back.proxy, back.proxyHost, back.proxyPort, back.proxyUser, back.ssh, back.extra]).toEqual(['http', 'p', 3128, 'pu', false, ''])
    // SSH 优先：两个都开时只写 SSH
    expect(toProfileInput({ ...on, ssh: true, sshHost: 'j', sshUser: 'o' }).options).not.toHaveProperty('proxy')
  })

  it('选了代理要填主机和合法端口', () => {
    const f = { ...emptyForm(), name: 'x', user: 'u', proxy: 'socks5' as const, proxyPort: 0 }
    expect(Object.keys(validate(f)).sort()).toEqual(['proxyHost', 'proxyPort'])
    expect(validate({ ...f, proxyHost: 'p', proxyPort: 1080 })).toEqual({})
  })
})
