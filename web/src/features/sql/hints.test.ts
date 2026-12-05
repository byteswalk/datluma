import { describe, expect, it } from 'vitest'

import { dialectHints, maskLiterals } from './hints'

const t = (k: string) => k.replace('editor.hints.', '')
const found = (sql: string, ctx: Parameters<typeof dialectHints>[1]) =>
  dialectHints(sql, ctx, t).map((h) => `${h.message}:${sql.slice(h.start, h.end)}`)

describe('方言差异提示', () => {
  it('字符串和注释里的内容换成空格，引号保留', () => {
    expect(maskLiterals("a = 'it''s' -- x = NULL\n/* '' */ b", false)).toBe("a = '     '            \n         b")
    expect(maskLiterals('a = "x\\"y"', true)).toBe('a = "    "')
  })

  it('Oracle 和 Oracle 兼容模式里比较空串', () => {
    const sql = "select * from t where a = '' or b <> '' or c = 'x'"
    expect(found(sql, { driver: 'oracle' })).toEqual(["emptyString:= ''", "emptyString:<> ''"])
    expect(found(sql, { driver: 'postgres', compat: 'oracle' })).toHaveLength(2)
    // 达梦默认（COMPATIBLE_MODE=0）空串不是 NULL：实测 2026-12-03
    expect(found(sql, { driver: 'dameng', compat: 'native' })).toEqual([])
    expect(found("update t set a = '' where id = 1", { driver: 'oracle' })).toEqual([])
  })

  it('= NULL 不成立，SET 和 VALUES 里的赋值不算', () => {
    expect(found('select * from t where a = null and b != NULL and c is null', { driver: 'postgres' })).toEqual([
      'eqNull:= null',
      'eqNull:!= NULL',
    ])
    expect(found('update t set a = NULL, b = 1 where c = NULL', { driver: 'mysql' })).toEqual(['eqNull:= NULL'])
    expect(found("select 'a = NULL' -- b = NULL", { driver: 'mysql' })).toEqual([])
    expect(found('x := NULL; y <= NULL', { driver: 'oracle' })).toEqual([])
  })

  it('MySQL 的 ||', () => {
    expect(found("select 'a' || 'b'", { driver: 'mysql' })).toEqual(['mysqlPipes:||'])
    expect(found("select 'a' || 'b'", { driver: 'postgres' })).toEqual([])
  })

  it('引号里的大小写和不带引号时相反', () => {
    expect(found('select "Name", "id" from "Users"', { driver: 'postgres' })).toEqual(['quotedUpper:"Name"', 'quotedUpper:"Users"'])
    expect(found('select "Name", "ID" from t', { driver: 'dameng' })).toEqual(['quotedLower:"Name"'])
    expect(found('select "Name", "ID" from t', { driver: 'db2' })).toEqual(['quotedLower:"Name"'])
    expect(found('select "Name", "ID" from t', { driver: 'h2' })).toEqual(['quotedLower:"Name"'])
    expect(found('select "Name" from t', { driver: 'mysql' })).toEqual([])
  })
})
