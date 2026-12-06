// 多表生成测试数据（测试数据做深 T4）的纯函数：生成顺序、补上引用的表。服务端开始时还会再排一次。

/** 生成顺序：被引用的表在前；自引用和没选上的表不算依赖。有循环时 `cycle` 列出排不进去的表。 */
export function fakeOrder(names: string[], parents: Record<string, string[]>): { order: string[]; cycle: string[] } {
  const left = new Set(names)
  const order: string[] = []
  for (;;) {
    const ready = [...left].filter((n) => !(parents[n] ?? []).some((p) => p !== n && left.has(p)))
    if (!ready.length) break
    for (const n of ready) {
      order.push(n)
      left.delete(n)
    }
  }
  return { order, cycle: [...left].sort() }
}

/** 加上选中的表（直接和间接）引用的表。 */
export function withParents(selected: string[], parents: Record<string, string[]>, all: string[]): string[] {
  const out = new Set(selected)
  const known = new Set(all)
  const stack = [...selected]
  while (stack.length) {
    for (const p of parents[stack.pop()!] ?? []) {
      if (known.has(p) && !out.has(p)) {
        out.add(p)
        stack.push(p)
      }
    }
  }
  return all.filter((n) => out.has(n))
}
