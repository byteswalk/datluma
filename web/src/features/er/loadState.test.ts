// @vitest-environment jsdom
// ER 图标签读到图后放进状态；刷新清掉状态后，即使数据没变（同一个 data）也要重新放进去。

import { act, cleanup, renderHook } from '@testing-library/react'
import { afterEach, describe, expect, it } from 'vitest'

import { type ErLoaded, useErTabs, useLoadErState } from './events'

const data: ErLoaded = {
  diagram: { tables: 'all', display: 'columns', positions: { A: { x: 10, y: 20 } } },
  fingerprint: 'local',
  tables: [{}, {}],
}

afterEach(() => {
  cleanup()
  useErTabs.setState({ tabs: {} })
})

describe('useLoadErState', () => {
  it('第一次读到时取图中的布局', () => {
    renderHook(() => useLoadErState('t1', data, 300))
    expect(useErTabs.getState().tabs.t1?.positions).toEqual({ A: { x: 10, y: 20 } })
    expect(useErTabs.getState().tabs.t1?.loadedKey).toBe('t1:local')
  })

  it('刷新清掉状态后，数据没变也重新放进去，之后的 patch 生效', () => {
    renderHook(() => useLoadErState('t1', data, 300))
    act(() => useErTabs.getState().clear('t1'))
    expect(useErTabs.getState().tabs.t1?.positions).toEqual({ A: { x: 10, y: 20 } })
    act(() => useErTabs.getState().patch('t1', { positions: { A: { x: 1, y: 2 } } }))
    expect(useErTabs.getState().tabs.t1?.positions).toEqual({ A: { x: 1, y: 2 } })
  })

  it('有未保存的改动时，同一份数据不覆盖', () => {
    renderHook(() => useLoadErState('t1', data, 300))
    act(() => useErTabs.getState().patch('t1', { positions: { A: { x: 5, y: 5 } }, dirty: true }))
    expect(useErTabs.getState().tabs.t1?.positions).toEqual({ A: { x: 5, y: 5 } })
  })
})
