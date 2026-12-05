// Chromium 84 之前 flex 布局不认 gap（只有 grid 认），元素会挤在一起，如麒麟 V10 SP1 的奇安信浏览器（Chromium 83）。
// 老内核上 getComputedStyle 照样能读出写给 flex 容器的 column-gap / row-gap，这里把它们换成子元素的外边距：
// 给容器打 data-fg 标记、把间距写进 CSS 变量，再给前面有内容的子元素标 data-fg-a、后面紧跟文字的标 data-fg-b
// （按钮、列表项里图标后面常是裸文字，文字节点加不了边距，只能加在图标上）。
// 样式表放在 <head> 最前面，组件自己写的边距（如 margin-left: auto）优先级相同，照样生效。

const STYLE = `
[data-fg="r"] > [data-fg-a] { margin-left: var(--fg-c); }
[data-fg="r"] > [data-fg-b] { margin-right: var(--fg-c); }
[data-fg="c"] > [data-fg-a] { margin-top: var(--fg-r); }
[data-fg="c"] > [data-fg-b] { margin-bottom: var(--fg-r); }
[data-fg="w"] > * { margin-right: var(--fg-c); margin-bottom: var(--fg-r); }
`

function px(v: string): number {
  return v.endsWith('px') ? parseFloat(v) : 0
}

function toggle(el: HTMLElement, name: 'fgA' | 'fgB', on: boolean) {
  if (on && el.dataset[name] === undefined) el.dataset[name] = ''
  else if (!on && el.dataset[name] !== undefined) delete el.dataset[name]
}

/** 参与 flex 排列的子节点：非空文字和不脱离文档流的元素 */
function laidOut(n: Node): boolean {
  if (n.nodeType === Node.TEXT_NODE) return (n.textContent ?? '').trim() !== ''
  if (!(n instanceof Element)) return false
  const s = getComputedStyle(n)
  return s.display !== 'none' && s.position !== 'absolute' && s.position !== 'fixed'
}

function mark(el: Element) {
  const s = getComputedStyle(el)
  const h = el as HTMLElement
  let kind = ''
  if (s.display === 'flex' || s.display === 'inline-flex') {
    const col = px(s.columnGap)
    const row = px(s.rowGap)
    if (s.flexWrap === 'wrap' ? col || row : s.flexDirection === 'row' ? col : s.flexDirection === 'column' ? row : 0) {
      kind = s.flexWrap === 'wrap' ? 'w' : s.flexDirection === 'row' ? 'r' : 'c'
      h.style.setProperty('--fg-c', `${col}px`)
      h.style.setProperty('--fg-r', `${row}px`)
    }
  }
  if ((h.dataset.fg ?? '') !== kind) {
    if (kind) h.dataset.fg = kind
    else delete h.dataset.fg
  }
  if (kind !== 'r' && kind !== 'c') return
  const nodes = [...el.childNodes].filter(laidOut)
  nodes.forEach((n, i) => {
    if (!(n instanceof HTMLElement || n instanceof SVGElement)) return
    toggle(n as HTMLElement, 'fgA', i > 0)
    toggle(n as HTMLElement, 'fgB', nodes[i + 1]?.nodeType === Node.TEXT_NODE)
  })
}

export function installFlexGapFallback() {
  const style = document.createElement('style')
  style.textContent = STYLE
  document.head.prepend(style)

  // DOM 变化后集中到下一帧处理；新插入的样式表（antd 按需注入）可能改变已有元素，整页重扫
  const pending = new Set<Element>()
  let all = false
  let scheduled = false
  const flush = () => {
    scheduled = false
    const roots = all ? [document.body] : [...pending]
    all = false
    pending.clear()
    for (const root of roots) {
      if (!root.isConnected) continue
      mark(root)
      root.querySelectorAll('*').forEach(mark)
    }
  }
  const queue = (el: Element | null, whole = false) => {
    if (whole) all = true
    else if (el) pending.add(el)
    if (!scheduled) {
      scheduled = true
      requestAnimationFrame(flush)
    }
  }
  new MutationObserver((records) => {
    for (const r of records) {
      if (r.type === 'childList' && [...r.addedNodes].some((n) => n.nodeName === 'STYLE' || n.nodeName === 'LINK')) {
        queue(null, true)
        continue
      }
      // 子节点增删（含文字）、换了类名，都从变化处的元素重新量
      const target = r.target instanceof Element ? r.target : r.target.parentElement
      queue(target)
      // 元素换类名后可能隐藏或显示，它的父容器要重排其余子元素的边距
      if (r.type === 'attributes') queue(target?.parentElement ?? null)
    }
  }).observe(document.documentElement, {
    childList: true,
    subtree: true,
    characterData: true,
    attributes: true,
    attributeFilter: ['class'],
  })
  if (document.body) queue(null, true)
  else document.addEventListener('DOMContentLoaded', () => queue(null, true))
}
