import { describe, expect, it } from 'vitest'

import { fakeOrder, withParents } from './fakeBatch'

describe('fakeOrder', () => {
  it('puts parents first, ignores self references and unselected tables', () => {
    const r = fakeOrder(['kq', 'ry', 'bm'], { kq: ['ry'], ry: ['bm', 'outside'], bm: ['bm'] })
    expect(r).toEqual({ order: ['bm', 'ry', 'kq'], cycle: [] })
  })
  it('reports the tables in a cycle', () => {
    const r = fakeOrder(['a', 'b', 'c'], { a: ['b'], b: ['a'] })
    expect(r).toEqual({ order: ['c'], cycle: ['a', 'b'] })
  })
})

describe('withParents', () => {
  it('adds direct and indirect parents in schema order', () => {
    expect(withParents(['kq'], { kq: ['ry'], ry: ['bm', 'ghost'] }, ['bm', 'kq', 'ry', 'x'])).toEqual(['bm', 'kq', 'ry'])
  })
})
