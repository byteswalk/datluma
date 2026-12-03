import { describe, expect, it } from 'vitest'

import type { Profile } from '../../shared/api'
import { arrange, folderNames, groupKey, groupOf } from './folders'

const p = (id: string, folder?: string | null) => ({ id, name: id, folder }) as Profile

describe('连接分组', () => {
  it('分组节点的 key 能认出来，普通 key 不会被当成分组', () => {
    expect(groupOf(groupKey('生产'))).toBe('生产')
    expect(groupOf('c\u0001abc')).toBeNull()
  })

  it('分组按名称排在前面，空白分组名当作不在分组里', () => {
    const list = [p('a'), p('b', '线上'), p('c', '  '), p('d', '测试'), p('e', '线上')]
    expect(folderNames(list)).toEqual(['测试', '线上'].sort((x, y) => x.localeCompare(y)))
    const { folders, loose } = arrange(list)
    expect(folders.map(([n, ps]) => [n, ps.map((x) => x.id)])).toEqual(
      folderNames(list).map((n) => [n, n === '线上' ? ['b', 'e'] : ['d']]),
    )
    expect(loose.map((x) => x.id)).toEqual(['a', 'c'])
  })
})
