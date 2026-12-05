import { describe, expect, it } from 'vitest'

import { maskDb2Registers, sqlDialect } from './dialects'

describe('sqlDialect', () => {
  it.each([
    ['mysql', 'mysql', 'mysql', true],
    ['mysql', 'mariadb', 'mysql', true],
    ['mysql', 'tidb', 'mysql', false],
    ['mysql', 'oceanbase', 'mysql', false],
    ['mysql', 'polardb', 'mysql', false],
    ['postgres', 'postgres', 'postgres', true],
    ['postgres', 'kingbase', 'postgres', false],
    ['postgres', 'opengauss', 'postgres', false],
    ['postgres', 'gaussdb', 'postgres', false],
    ['postgres', 'highgo', 'postgres', false],
    ['oracle', 'oracle', 'plsql', true],
    ['dameng', 'dameng', 'plsql', false],
  ] as const)('%s / %s → %s，标准档 %s', (driver, variant, dialect, strict) => {
    expect(sqlDialect(driver, variant)).toMatchObject({ dialect, strict })
  })

  it('人大金仓、openGauss 的 Oracle 兼容模式按 PL/SQL 处理（兼容档）', () => {
    expect(sqlDialect('postgres', 'kingbase', 'oracle')).toEqual({ dialect: 'plsql', strict: false, grammar: 'Oracle' })
    expect(sqlDialect('postgres', 'opengauss', 'native')).toMatchObject({ dialect: 'postgres' })
    expect(sqlDialect('mysql', 'tidb', 'oracle')).toMatchObject({ dialect: 'mysql' })
  })

  it('通用 JDBC 按驱动的引号选写法：双引号按 PG，反引号按 MySQL', () => {
    expect(sqlDialect('jdbc', 'jdbc', 'native')).toMatchObject({ dialect: 'postgres', strict: false })
    expect(sqlDialect('jdbc', 'jdbc', 'mysql')).toEqual({ dialect: 'mysql', strict: false, grammar: 'MySQL' })
  })

  it('SQL Server 用 T-SQL 语法（标准档）', () => {
    expect(sqlDialect('sqlserver', 'sqlserver')).toEqual({ dialect: 'tsql', strict: true, grammar: 'T-SQL' })
  })

  it('Db2 按 PL/SQL 宽松检查：名字转大写，补全时同样按大写决定要不要加引号', () => {
    expect(sqlDialect('db2', 'db2')).toEqual({ dialect: 'plsql', strict: false, grammar: 'Oracle' })
    expect(sqlDialect('h2', 'h2')).toEqual({ dialect: 'plsql', strict: false, grammar: 'Oracle' })
  })

  it('变体未知时按驱动选解析器，按兼容档处理', () => {
    expect(sqlDialect('oracle', null)).toEqual({ dialect: 'plsql', strict: false, grammar: 'Oracle' })
    expect(sqlDialect('mysql')).toEqual({ dialect: 'mysql', strict: false, grammar: 'MySQL' })
  })
})

describe('maskDb2Registers', () => {
  it('joins two-word special registers without changing length', () => {
    const sql = 'SELECT CURRENT TIMESTAMP, current date, CURRENT  SCHEMA FROM T'
    const out = maskDb2Registers(sql)
    expect(out).toBe('SELECT CURRENT_TIMESTAMP, current_date, CURRENT  SCHEMA FROM T')
    expect(out.length).toBe(sql.length)
  })
})
