import { describe, expect, it } from 'vitest'

import { andFilter, columnCondition } from './columnFilter'

describe('列头筛选', () => {
  it('按方言给列名加引号，值写成字符串字面量', () => {
    expect(columnCondition('name', 'eq', "O'Neil", 'mysql', 'mysql')).toBe("name = 'O''Neil'")
    expect(columnCondition('Order Id', 'eq', '5', 'tsql', 'sqlserver')).toBe("[Order Id] = '5'")
    expect(columnCondition('NAME', 'null', '', 'plsql', 'oracle')).toBe('NAME IS NULL')
  })

  it('包含：PG 系先转成文本，SQLite 不转', () => {
    expect(columnCondition('id', 'contains', '12', 'postgres', 'postgres')).toBe("CAST(id AS TEXT) LIKE '%12%'")
    expect(columnCondition('id', 'contains', '12', 'postgres', 'sqlite')).toBe("id LIKE '%12%'")
    expect(columnCondition('id', 'contains', '12', 'plsql', 'postgres')).toBe("ID LIKE '%12%'".replace('ID', '"id"'))
  })

  it('接到已有条件后面，有 OR 时加括号', () => {
    expect(andFilter(undefined, 'a = 1')).toBe('a = 1')
    expect(andFilter('  ', 'a = 1')).toBe('a = 1')
    expect(andFilter('b > 2', 'a = 1')).toBe('b > 2 AND a = 1')
    expect(andFilter('b > 2 or c < 1', 'a = 1')).toBe('(b > 2 or c < 1) AND a = 1')
    // 列名里含 or 不算
    expect(andFilter('color = 1', 'a = 1')).toBe('color = 1 AND a = 1')
  })
})
