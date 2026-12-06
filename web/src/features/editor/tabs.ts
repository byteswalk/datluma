// 查询标签页（M1 设计文档 1 节）：每个标签绑定一个连接，有自己的 SQL。打开的标签和其中的 SQL 存进设置
// （ui.tabs），下次启动时恢复；会话不恢复，第一次执行时再打开。
// 数据标签（M1c2 设计文档第 5 节）：带 data 的标签，只读地浏览一张表 / 视图 / 物化视图，同一对象只开一个。
// 设计器标签（M3 设计文档 7.1 节）：带 design 的标签，设计一张已有的表（同一张表只开一个）或新建表；草稿不保存。
// 设计模型中的表（M4a）时 design.model 是模型目录，标签不绑定连接（profileId 为空串）。
// 比对标签（M4a 设计文档第 7 节）：带 compare 的标签，两边是模型或连接的一个 schema；也不绑定连接。
// ER 图标签（M4b 设计文档 4.1 节）：带 er 的标签，模型的一张图（不绑定连接）或连接的一个 schema（只读）。
// 迁移标签（M5a 设计文档第 5 节）：带 migrate 的标签，内容是整个迁移方案（一并保存，切换标签不丢）；不绑定连接。
// 账号权限标签（M9 设计文档第 8 节）：带 privileges 的标签，同一连接只开一个；focus 是对象反查的目标。

import { create } from 'zustand'

import type { MigrationPlan, TargetKind } from '../../shared/api'
import { t } from '../../shared/i18n'
import { useSettings } from '../../shared/settings'
import { parsePlan } from '../migrate/plan'

export const TABS_KEY = 'ui.tabs'

/** 数据标签浏览的对象，以及当前的过滤条件和排序（一并保存）。 */
export interface DataTarget {
  schema: string
  object: string
  objectKind: TargetKind
  /** WHERE 后的条件；空表示不过滤。 */
  filter?: string
  order?: { column: string; desc: boolean } | null
}

/** 设计器标签设计的表：`table` 为 null 时是新建表（`schema` 为空串时由用户在"选项"中选）。
 * `model` 是模型目录：有值时设计模型中的表。 */
export interface DesignTarget {
  schema: string
  table: string | null
  model?: string
}

/** 比对的一边：模型（按目录）或连接的一个 schema。 */
export type CompareSide = { kind: 'model'; path: string; schema: string } | { kind: 'database'; profile: string; schema: string }

/** ER 图标签画的图：模型（按目录）的一张图，或连接的一个 schema。 */
export type ErTarget = { kind: 'model'; path: string; schema: string; diagram: string } | { kind: 'database'; profile: string; schema: string }

/** 比对标签的两边（还没选时为 null）。 */
export interface CompareTarget {
  source: CompareSide | null
  target: CompareSide | null
  /** 从迁移结果打开的全量比对：迁移记录和迁过数据的表（源表名），比对结论写回迁移报告。换了两边就不再带。 */
  migration?: { record: string; tables: string[] }
}

export interface QueryTab {
  id: string
  /** 「查询1」这样的标题：新建时按界面语言生成，之后是数据，不随语言变化。数据标签为对象名。 */
  title: string
  profileId: string
  sql: string
  /** 有值时是数据标签。 */
  data?: DataTarget
  /** 有值时是设计器标签。 */
  design?: DesignTarget
  /** 有值时是比对标签。 */
  compare?: CompareTarget
  /** 有值时是 ER 图标签。 */
  er?: ErTarget
  /** 有值时是迁移标签。 */
  migrate?: MigrationPlan
  /** 有值时是规范检查标签：规范库或某次检查的结果。 */
  lint?: LintTab
  /** 有值时是账号权限标签。 */
  privileges?: PrivilegesTab
}

/** 规范检查标签：规范库，或某次检查的结果。 */
export type LintTab =
  | { view: 'library' }
  | { view: 'runs' }
  | { view: 'run'; run: string }
  | { view: 'diff'; before: string; after: string }

/** 账号权限标签。`focus` 有值时显示这个对象的访问者。schema 是合成值，SQL Server 含库名。 */
export interface PrivilegesTab {
  focus?: { schema: string; object: string }
  /** 打开时选中这个主体（Principal.id，从对象树的"服务器对象"进来）；选中后清掉。 */
  principal?: string
}

function isPrivilegesTab(v: unknown): v is PrivilegesTab {
  const p = v as PrivilegesTab | null
  if (typeof p !== 'object' || p === null) return false
  if (p.principal !== undefined && typeof p.principal !== 'string') return false
  return p.focus === undefined || (typeof p.focus?.schema === 'string' && typeof p.focus.object === 'string')
}

function isLintTab(v: unknown): v is LintTab {
  const l = v as LintTab | null
  if (l?.view === 'diff') return typeof l.before === 'string' && typeof l.after === 'string'
  return l?.view === 'library' || l?.view === 'runs' || (l?.view === 'run' && typeof l.run === 'string')
}

const TARGET_KINDS: readonly unknown[] = ['table', 'view', 'materialized_view'] satisfies TargetKind[]

function isDataTarget(v: unknown): v is DataTarget {
  const d = v as DataTarget | null
  const o = d?.order
  return (
    typeof d?.schema === 'string' &&
    typeof d.object === 'string' &&
    TARGET_KINDS.includes(d.objectKind) &&
    (d.filter === undefined || typeof d.filter === 'string') &&
    (o === undefined || o === null || (typeof o.column === 'string' && typeof o.desc === 'boolean'))
  )
}

function isDesignTarget(v: unknown): v is DesignTarget {
  const d = v as DesignTarget | null
  return (
    typeof d?.schema === 'string' &&
    (d.table === null || typeof d.table === 'string') &&
    (d.model === undefined || typeof d.model === 'string')
  )
}

function isCompareSide(v: unknown): v is CompareSide | null {
  if (v === null) return true
  const s = v as CompareSide | undefined
  if (typeof s?.schema !== 'string') return false
  return s.kind === 'model' ? typeof s.path === 'string' : s.kind === 'database' && typeof s.profile === 'string'
}

function isErTarget(v: unknown): v is ErTarget {
  const e = v as ErTarget | null
  if (typeof e?.schema !== 'string') return false
  return e.kind === 'model' ? typeof e.path === 'string' && typeof e.diagram === 'string' : e.kind === 'database' && typeof e.profile === 'string'
}

function isMigratePlan(v: unknown): v is MigrationPlan {
  const m = v as MigrationPlan | null
  return typeof m?.source?.profile === 'string' && typeof m.target?.profile === 'string' && typeof m.settings === 'object'
}

function isCompareTarget(v: unknown): v is CompareTarget {
  const c = v as CompareTarget | null
  const m = c?.migration
  const migrationOk = m === undefined || (typeof m?.record === 'string' && Array.isArray(m.tables))
  return !!c && isCompareSide(c.source) && isCompareSide(c.target) && migrationOk
}

/** 是否同一个对象的数据标签。 */
export function sameData(tab: QueryTab, profileId: string, d: DataTarget): boolean {
  return (
    tab.profileId === profileId &&
    tab.data?.schema === d.schema &&
    tab.data.object === d.object &&
    tab.data.objectKind === d.objectKind
  )
}

interface Persisted {
  tabs: QueryTab[]
  active: string | null
  /** 下一个新标签的编号。 */
  seq: number
}

/** 解析保存的标签；格式不对时丢弃（界面设置不值得报错）。 */
export function parseTabs(raw: string | undefined): Persisted {
  const empty: Persisted = { tabs: [], active: null, seq: 1 }
  if (!raw) return empty
  try {
    const v = JSON.parse(raw) as Partial<Persisted>
    const tabs = (Array.isArray(v.tabs) ? v.tabs : []).filter(
      (t): t is QueryTab =>
        typeof t?.id === 'string' &&
        typeof t.title === 'string' &&
        typeof t.profileId === 'string' &&
        typeof t.sql === 'string' &&
        (t.data === undefined || isDataTarget(t.data)) &&
        (t.design === undefined || isDesignTarget(t.design)) &&
        (t.compare === undefined || isCompareTarget(t.compare)) &&
        (t.er === undefined || isErTarget(t.er)) &&
        (t.migrate === undefined || isMigratePlan(t.migrate)) &&
        (t.lint === undefined || isLintTab(t.lint)) &&
        (t.privileges === undefined || isPrivilegesTab(t.privileges)),
    )
    // 迁移标签的方案补上后来加的项（M5b 的模式、数据选项），格式不对的丢掉
    for (const t of tabs) {
      if (t.migrate) t.migrate = parsePlan(JSON.stringify(t.migrate)) ?? undefined
    }
    const active = tabs.some((t) => t.id === v.active) ? (v.active as string) : (tabs[0]?.id ?? null)
    return { tabs, active, seq: typeof v.seq === 'number' && v.seq > 0 ? v.seq : tabs.length + 1 }
  } catch {
    return empty
  }
}

interface TabsState extends Persisted {
  /** 把标签 id 移到 before 所在的位置。 */
  moveTab(id: string, before: string): void
  /** 新建标签并切换过去，返回它的 id。 */
  open(profileId: string, sql?: string): string
  /** 打开对象的数据标签：已经打开过时切换过去。返回标签的 id。 */
  openData(profileId: string, target: DataTarget): string
  /** 打开表设计器：已有的表已经打开过时切换过去；新建表每次开一个新标签。返回标签的 id。 */
  openDesign(profileId: string, target: DesignTarget): string
  /** 新建的表保存后，标签转为设计这张表。 */
  setDesign(id: string, target: DesignTarget): void
  /** 新开比对标签，返回它的 id。 */
  openCompare(target: CompareTarget): string
  /** 修改比对标签的两边。 */
  setCompare(id: string, target: CompareTarget): void
  /** 打开 ER 图：同一张图已经打开过时切换过去。`title` 是标签标题。返回标签的 id。 */
  openEr(target: ErTarget, title: string): string
  /** 图改名后，标签跟着改。 */
  setEr(id: string, target: ErTarget, title: string): void
  /** 新开迁移标签，返回它的 id。 */
  openMigrate(plan: MigrationPlan): string
  /** 修改迁移标签的方案。 */
  setMigrate(id: string, plan: MigrationPlan): void
  /** 打开规范库标签：已打开时切换过去。返回标签的 id。 */
  openLintLibrary(title: string): string
  /** 打开某次检查的结果标签：已打开时切换过去。返回标签的 id。 */
  openLintRun(run: string, title: string): string
  /** 打开检查记录标签：已打开时切换过去。返回标签的 id。 */
  openLintRuns(title: string): string
  /** 打开两次检查的对比标签：已打开时切换过去。返回标签的 id。 */
  openLintDiff(before: string, after: string, title: string): string
  /** 打开连接的账号权限标签：已打开时切换过去。`focus` 有值时定位到对象。返回标签的 id。 */
  openPrivileges(profileId: string, title: string, focus?: PrivilegesTab['focus'], principal?: string): string
  /** 修改定位：undefined 回到按主体浏览。 */
  setPrivilegesFocus(id: string, focus: PrivilegesTab['focus']): void
  /** 修改数据标签的过滤条件和排序。 */
  setData(id: string, patch: Pick<DataTarget, 'filter' | 'order'>): void
  close(id: string): void
  activate(id: string): void
  setSql(id: string, sql: string): void
  setProfile(id: string, profileId: string): void
  restore(raw: string | undefined): void
}

/** 和某张表绑定的标签：它的数据页、设计器页（不含模型里的表）、定位到它的"谁能访问"页。查询页不算。 */
export function tabsOfTable(tabs: QueryTab[], profileId: string, schema: string, table: string): QueryTab[] {
  return tabs.filter(
    (x) =>
      x.profileId === profileId &&
      ((x.data?.objectKind === 'table' && x.data.schema === schema && x.data.object === table) ||
        (x.design !== undefined && x.design.model === undefined && x.design.schema === schema && x.design.table === table) ||
        (x.privileges?.focus?.schema === schema && x.privileges.focus.object === table)),
  )
}

/** 删除库或模式后要关的标签：其中对象的数据页、设计器页（不含模型）。`inside` 判断 schema（SQL Server 含库名）是否在被删的范围里。 */
export function tabsInSchemas(tabs: QueryTab[], profileId: string, inside: (schema: string) => boolean): QueryTab[] {
  return tabs.filter(
    (x) =>
      x.profileId === profileId &&
      ((x.data !== undefined && inside(x.data.schema)) ||
        (x.design !== undefined && x.design.model === undefined && inside(x.design.schema))),
  )
}

let ids = 0
const newId = () => `t${Date.now().toString(36)}${(ids++).toString(36)}`

export const useTabs = create<TabsState>()((set, get) => ({
  tabs: [],
  active: null,
  seq: 1,
  open: (profileId, sql = '') => {
    const { tabs, seq } = get()
    const tab = { id: newId(), title: t('editor.tab.untitled', { n: seq }), profileId, sql }
    set({ tabs: [...tabs, tab], active: tab.id, seq: seq + 1 })
    return tab.id
  },
  openData: (profileId, target) => {
    const { tabs } = get()
    const same = tabs.find((x) => sameData(x, profileId, target))
    if (same) {
      set({ active: same.id })
      return same.id
    }
    const data = { schema: target.schema, object: target.object, objectKind: target.objectKind }
    const tab: QueryTab = { id: newId(), title: target.object, profileId, sql: '', data }
    set({ tabs: [...tabs, tab], active: tab.id })
    return tab.id
  },
  openDesign: (profileId, target) => {
    const { tabs } = get()
    const same =
      target.table !== null &&
      tabs.find(
        (x) =>
          x.profileId === profileId &&
          x.design?.schema === target.schema &&
          x.design.table === target.table &&
          x.design.model === target.model,
      )
    if (same) {
      set({ active: same.id })
      return same.id
    }
    const title = target.table ?? t('design.newTable')
    const tab: QueryTab = { id: newId(), title, profileId, sql: '', design: { ...target } }
    set({ tabs: [...tabs, tab], active: tab.id })
    return tab.id
  },
  setDesign: (id, target) =>
    set({
      tabs: get().tabs.map((x) => (x.id === id ? { ...x, design: { ...target }, title: target.table ?? x.title } : x)),
    }),
  openCompare: (target) => {
    const tab: QueryTab = { id: newId(), title: t('model.compare.title'), profileId: '', sql: '', compare: target }
    set({ tabs: [...get().tabs, tab], active: tab.id })
    return tab.id
  },
  openEr: (target, title) => {
    const { tabs } = get()
    const same = tabs.find((x) => x.er && JSON.stringify(x.er) === JSON.stringify(target))
    if (same) {
      set({ active: same.id })
      return same.id
    }
    const tab: QueryTab = {
      id: newId(),
      title,
      profileId: target.kind === 'database' ? target.profile : '',
      sql: '',
      er: { ...target },
    }
    set({ tabs: [...tabs, tab], active: tab.id })
    return tab.id
  },
  setEr: (id, target, title) =>
    set({ tabs: get().tabs.map((x) => (x.id === id && x.er ? { ...x, er: { ...target }, title } : x)) }),
  setCompare: (id, target) =>
    set({ tabs: get().tabs.map((x) => (x.id === id && x.compare ? { ...x, compare: target } : x)) }),
  openMigrate: (plan) => {
    const tab: QueryTab = { id: newId(), title: t('migrate.title'), profileId: '', sql: '', migrate: plan }
    set({ tabs: [...get().tabs, tab], active: tab.id })
    return tab.id
  },
  setMigrate: (id, plan) =>
    set({ tabs: get().tabs.map((x) => (x.id === id && x.migrate ? { ...x, migrate: plan } : x)) }),
  openLintLibrary: (title) => {
    const { tabs } = get()
    const same = tabs.find((x) => x.lint?.view === 'library')
    if (same) {
      set({ active: same.id })
      return same.id
    }
    const tab: QueryTab = { id: newId(), title, profileId: '', sql: '', lint: { view: 'library' } }
    set({ tabs: [...tabs, tab], active: tab.id })
    return tab.id
  },
  openLintRun: (run, title) => {
    const { tabs } = get()
    const same = tabs.find((x) => x.lint?.view === 'run' && x.lint.run === run)
    if (same) {
      set({ active: same.id })
      return same.id
    }
    const tab: QueryTab = { id: newId(), title, profileId: '', sql: '', lint: { view: 'run', run } }
    set({ tabs: [...tabs, tab], active: tab.id })
    return tab.id
  },
  openLintRuns: (title) => {
    const { tabs } = get()
    const same = tabs.find((x) => x.lint?.view === 'runs')
    if (same) {
      set({ active: same.id })
      return same.id
    }
    const tab: QueryTab = { id: newId(), title, profileId: '', sql: '', lint: { view: 'runs' } }
    set({ tabs: [...tabs, tab], active: tab.id })
    return tab.id
  },
  openLintDiff: (before, after, title) => {
    const { tabs } = get()
    const same = tabs.find((x) => x.lint?.view === 'diff' && x.lint.before === before && x.lint.after === after)
    if (same) {
      set({ active: same.id })
      return same.id
    }
    const tab: QueryTab = { id: newId(), title, profileId: '', sql: '', lint: { view: 'diff', before, after } }
    set({ tabs: [...tabs, tab], active: tab.id })
    return tab.id
  },
  openPrivileges: (profileId, title, focus, principal) => {
    const { tabs } = get()
    const same = tabs.find((x) => x.privileges && x.profileId === profileId)
    const privileges: PrivilegesTab = { ...(focus ? { focus } : {}), ...(principal ? { principal } : {}) }
    if (same) {
      set({
        active: same.id,
        tabs: focus || principal ? tabs.map((x) => (x.id === same.id ? { ...x, privileges } : x)) : tabs,
      })
      return same.id
    }
    const tab: QueryTab = { id: newId(), title, profileId, sql: '', privileges }
    set({ tabs: [...tabs, tab], active: tab.id })
    return tab.id
  },
  setPrivilegesFocus: (id, focus) =>
    set({ tabs: get().tabs.map((x) => (x.id === id && x.privileges ? { ...x, privileges: focus ? { focus } : {} } : x)) }),
  setData: (id, patch) =>
    set({ tabs: get().tabs.map((x) => (x.id === id && x.data ? { ...x, data: { ...x.data, ...patch } } : x)) }),
  close: (id) => {
    const { tabs, active } = get()
    const i = tabs.findIndex((t) => t.id === id)
    if (i < 0) return
    const rest = tabs.filter((t) => t.id !== id)
    // 关闭当前标签时切到右边的，没有就左边的
    const next = active === id ? (rest[i] ?? rest[i - 1])?.id ?? null : active
    set({ tabs: rest, active: next })
  },
  activate: (active) => set({ active }),
  moveTab: (id, before) => {
    const tabs = [...get().tabs]
    const from = tabs.findIndex((x) => x.id === id)
    const to = tabs.findIndex((x) => x.id === before)
    if (from < 0 || to < 0 || from === to) return
    tabs.splice(to, 0, tabs.splice(from, 1)[0])
    set({ tabs })
  },
  setSql: (id, sql) => set({ tabs: get().tabs.map((t) => (t.id === id ? { ...t, sql } : t)) }),
  setProfile: (id, profileId) => set({ tabs: get().tabs.map((t) => (t.id === id ? { ...t, profileId } : t)) }),
  restore: (raw) => set(parseTabs(raw)),
}))

/** 打开后要立即执行的标签（运维查询，M1c3）。不随标签保存：重新打开页面时不会再执行。 */
const pendingRuns = new Set<string>()

export function markRun(tabId: string) {
  pendingRuns.add(tabId)
}

/** 取走"打开后执行"的标记：有标记时返回 true，只返回一次。 */
export function takeRun(tabId: string): boolean {
  return pendingRuns.delete(tabId)
}

let stopPersist: (() => void) | null = null

/** 标签有变化时延迟保存到设置（输入 SQL 时不必每个字都保存）。重复调用不会重复订阅。返回取消订阅的函数。 */
export function persistTabs(delayMs = 800): () => void {
  if (stopPersist) return stopPersist
  let timer: ReturnType<typeof setTimeout> | undefined
  const unsubscribe = useTabs.subscribe((s, prev) => {
    if (s.tabs === prev.tabs && s.active === prev.active) return
    clearTimeout(timer)
    timer = setTimeout(() => {
      const { tabs, active, seq } = useTabs.getState()
      useSettings.getState().set(TABS_KEY, JSON.stringify({ tabs, active, seq }))
    }, delayMs)
  })
  stopPersist = () => {
    clearTimeout(timer)
    unsubscribe()
    stopPersist = null
  }
  return stopPersist
}

/**
 * 滚轮滚一格后的 scrollLeft：下一个标签的左边对齐。当前标签已经贴在左边时，
 * 其余标签要从它右边开始，不能滑到它下面露出半截。
 */
export function wheelTarget(lefts: number[], active: number, activeWidth: number, scroll: number, forward: boolean) {
  const stops = lefts.flatMap((x, i) => (i === active ? [] : [active >= 0 && i > active ? x - activeWidth : x]))
  return forward ? stops.find((x) => x > scroll + 1) : stops.filter((x) => x < scroll - 1).at(-1)
}
