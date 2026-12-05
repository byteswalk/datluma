// ER 图标签（M4b 设计文档第 4 节）：模型的一张图（可编辑布局、逻辑外键、主题图的表，Ctrl+S 保存），
// 或连接的一个 schema（布局、显示方式、本机逻辑外键保存在本机，不写入数据库；审计版只读）。画布用 React Flow，布局用 dagre，导出用 html-to-image。
// 引入 React Flow，由工作区懒加载。

import {
  IconAlertTriangle,
  IconDeviceFloppy,
  IconFocusCentered,
  IconLayoutDistributeHorizontal,
  IconPhoto,
  IconPlus,
  IconRefresh,
  IconCube,
} from '@tabler/icons-react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import {
  Background,
  type Connection,
  Controls,
  type Edge,
  MiniMap,
  ReactFlow,
  ReactFlowProvider,
  SelectionMode,
  getNodesBounds,
  useNodesState,
  useReactFlow,
} from '@xyflow/react'
import '@xyflow/react/dist/style.css'
import { Alert, App, AutoComplete, Badge, Button, Checkbox, Dropdown, Empty, Form, Input, Menu, type MenuProps, Modal, Popover, Segmented, Select, Spin } from 'antd'
import { type KeyboardEvent, type MouseEvent, useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { useCapabilities } from '../../shared/capabilities'
import { type DesignTableModel, type ErDiagram, type LogicalKey, type ErDisplay, type ErPosition, type ErTable, DEFAULT_DIAGRAM, schemaLabel } from '../../shared/api'
import { useSetting, useSettings } from '../../shared/settings'
import { desktop } from '../../shared/shell'
import { THEME_KEY, isDarkTheme, parseThemePref, resolveTheme, useSystemDark } from '../../shared/theme'
import { withVault } from '../connections/vault'
import { type QueryTab, useTabs } from '../editor/tabs'
import { useDocExport } from '../document/dialog'
import { useModelDialogs } from '../model/dialogs'
import { type ErTabState, useErTabs } from './events'
import { type ImageFormat, dataUrlBase64, dataUrlBlob, imageName, renderImage } from './export'
import { EDGE_TYPES, NODE_TYPES, flowEdges, flowNodes, frameNode } from './flow'
import {
  type Direction,
  type ErPage,
  type PageOrientation,
  TABLE_HANDLE,
  buildGraph,
  type ErEdge as ErEdgeModel,
  groupFrames,
  inferKeys,
  layout,
  layoutPage,
  layoutPages,
  layoutTopics,
  searchTables,
} from './graph'
import { LARGE } from './limits'
import type { FrameNodeType, TableNodeType } from './TableNode'
import type { ElkDirection, ElkPoint } from './elk'
import TopicPanel from './TopicPanel'
import TopicTablesDialog from './TopicTablesDialog'
import { EMPTY_EDITS, type TopicEdits, deleteTopic, moveTables, parseEdits, resolveTopics, setTopicTables, topicOfTable, topicsKey } from './topics'


interface Loaded {
  /** 可画的表：模型为 schema 的全部表（按图中的表过滤后画出），库为整个 schema。 */
  tables: ErTable[]
  diagram: ErDiagram
  fingerprint: string | null
  warnings: string[]
}

/** 拖线建逻辑外键时要填的名称、注释。 */
interface PendingKey {
  table: string
  column: string
  refTable: string
  refColumn: string
}

function Canvas({ tab }: { tab: QueryTab }) {
  const api = useApi()
  const { t } = useTranslation()
  const { message, modal } = App.useApp()
  const qc = useQueryClient()
  const flow = useReactFlow()
  const theme = resolveTheme(parseThemePref(useSetting(THEME_KEY)), useSystemDark())
  const target = tab.er!
  const isModel = target.kind === 'model'
  const schema = target.schema

  const modelQ = useQuery({
    queryKey: ['model-open', isModel ? target.path : null],
    queryFn: () => api.openModel((target as { path: string }).path),
    enabled: isModel,
    staleTime: Infinity,
  })
  const modelId = modelQ.data?.id
  const audit = useCapabilities(api).edition === 'audit'
  /** 模型：文件可写；库：本机保存（审计版不开放）。 */
  const editable = isModel ? !!modelQ.data && !modelQ.data.read_only : !audit
  const diagramName = isModel ? target.diagram : DEFAULT_DIAGRAM
  // 键以 model-tables 开头：设计器保存、模型面板中改表后一起刷新
  const dataQ = useQuery({
    queryKey: isModel ? ['model-tables', modelId, 'er', schema, diagramName] : ['er-db', target.profile, schema],
    queryFn: async (): Promise<Loaded> => {
      if (isModel) {
        const v = await api.diagram(modelId!, schema, diagramName)
        const warnings = v.warnings.map((w) =>
          w.kind === 'missing_table'
            ? t('er.warning.missingTable', { name: w.name })
            : t('er.warning.brokenKey', { table: w.table, name: w.name ?? `#${w.index + 1}` }),
        )
        for (const x of v.tables) if (x.error) warnings.push(t('er.warning.badFile', { name: x.table.name, message: x.error.message }))
        // 主题图：表从全部表中取（"添加表…"可选、加进来的表不必先保存就能画出来），按图中的表过滤
        const all = diagramName === DEFAULT_DIAGRAM ? v : await api.diagram(modelId!, schema, DEFAULT_DIAGRAM)
        return { tables: all.tables, diagram: v.diagram, fingerprint: v.fingerprint, warnings }
      }
      const [tables, local] = await Promise.all([
        withVault(api, () => api.schemaTables(target.profile, schema)),
        audit ? Promise.resolve({ diagram: null, keys: {} as Record<string, LogicalKey[]> }) : api.erLocal(target.profile, schema),
      ])
      // 本机保存的位置、逻辑外键所在的表已不在库中
      const names = new Set(tables.map((x) => x.name))
      const gone = new Set([...Object.keys(local.diagram?.positions ?? {}), ...Object.keys(local.keys)].filter((n) => !names.has(n)))
      return {
        tables: tables.map((table) => ({ table, logical_keys: local.keys[table.name] ?? [] })),
        diagram: local.diagram ?? { name: DEFAULT_DIAGRAM, tables: 'all', display: tables.length > LARGE ? 'names' : 'columns' },
        // 保存过的库图按保存的显示方式；没保存过的大库只画表名
        fingerprint: local.diagram ? 'local' : null,
        warnings: [...gone].map((name) => t('er.warning.missingTable', { name })),
      }
    },
    enabled: !isModel || !!modelId,
  })
  const data = dataQ.data

  // 本地的编辑：位置、显示方式、主题图的表；dirty 时标题标"未保存"
  // 编辑状态放在 store 中：切换到设计器等标签再回来时保留未保存的改动
  const st = useErTabs((s) => s.tabs[tab.id])
  const positions = useMemo(() => st?.positions ?? {}, [st?.positions])
  const display = st?.display ?? 'columns'
  const tableList = st?.tables ?? 'all'
  const fingerprint = st?.fingerprint ?? null
  const dirty = st?.dirty ?? false
  const patch = useCallback((p: Partial<ErTabState>) => useErTabs.getState().patch(tab.id, p), [tab.id])
  const setPositions = (p: Record<string, ErPosition>) => patch({ positions: p })
  const [exporting, setExporting] = useState(false)
  // 白底导出时画布临时换成浅色主题
  const [lightExport, setLightExport] = useState(false)
  const [pending, setPending] = useState<PendingKey | null>(null)
  const [adding, setAdding] = useState(false)

  // 第一次读到、文件变了（且没有未保存的改动）时取文件中的布局；之后的刷新保留未保存的改动
  useEffect(() => {
    if (!data) return
    const key = `${tab.id}:${data.fingerprint ?? 'none'}`
    const cur = useErTabs.getState().tabs[tab.id]
    if (!cur || (!cur.dirty && cur.loadedKey !== key)) {
      const large = data.fingerprint === null && data.tables.length > LARGE
      useErTabs.getState().set(tab.id, {
        positions: data.diagram.positions ?? {},
        display: large ? 'names' : data.diagram.display,
        tables: data.diagram.tables,
        fingerprint: data.fingerprint,
        dirty: false,
        loadedKey: key,
      })
    }
  }, [data, tab.id])

  const tables = useMemo(
    () => (data?.tables ?? []).filter((x) => tableList === 'all' || tableList.includes(x.table.name)),
    [data, tableList],
  )
  const inferred = useSetting(INFERRED_KEY) !== 'off'
  const comments = useSetting(COMMENTS_KEY) === 'on'
  const cnNames = useSetting(NAMES_KEY) === 'cn'
  const grouped = useSetting(GROUPS_KEY) === 'on'
  const [topic, setTopic] = useState<string | null>(null)
  const [editingTopic, setEditingTopic] = useState<string | null>(null)
  const [pages, setPages] = useState<ErPage[]>([])
  const topicKey = topicsKey(`${target.kind === 'database' ? target.profile : target.path} ${schema}`)
  const rawEdits = useSetting(topicKey)
  const edits = useMemo(() => parseEdits(rawEdits), [rawEdits])
  const saveEdits = (next: TopicEdits) => useSettings.getState().set(topicKey, JSON.stringify(next))
  const topics = useMemo(() => resolveTopics(tables, edits, t('er.groups.other')), [tables, edits, t])
  const groups = useMemo(() => topicOfTable(topics), [topics])
  const shown = useMemo(() => {
    const only = grouped && topic ? topics.find((x) => x.id === topic) : null
    return only ? tables.filter((x) => only.tables.includes(x.table.name)) : tables
  }, [tables, grouped, topic, topics])
  const graph = useMemo(
    () => buildGraph(shown, display, schema, { inferred, comments, cnNames }),
    [shown, display, schema, inferred, comments, cnNames],
  )

  // 没有位置的表自动排
  useEffect(() => {
    if (!st || !graph.nodes.length || graph.nodes.every((n) => positions[n.id])) return
    const empty = !graph.nodes.some((n) => positions[n.id])
    patch({ positions: grouped && empty ? layoutTopics(graph, groups) : layout(graph, positions) })
  }, [st, graph, positions, patch, grouped, groups])

  const [nodes, setNodes, onNodesChange] = useNodesState<ErFlowNode>([])
  const frames = useMemo(
    () => [
      ...pages.map((p, i) => frameNode(`page${i}`, p, t('er.pageNo', { n: i + 1 }), 'page')),
      ...(grouped
        ? groupFrames(graph, positions, groups, pages).map((g, i) => frameNode(`group${i}`, g, g.label, 'group'))
        : []),
    ],
    [pages, grouped, graph, positions, groups, t],
  )
  useEffect(() => {
    setNodes((prev) =>
      [...frames, ...flowNodes(graph, positions)].map((n) => ({ ...n, selected: prev.find((p) => p.id === n.id)?.selected ?? false })),
    )
  }, [graph, positions, frames, setNodes])

  const cardLabel = useCallback(
    (e: ErEdgeModel) => t(e.sourceCard === '1' ? 'er.relation.oneToOne' : 'er.relation.manyToOne'),
    [t],
  )
  const [routes, setRoutes] = useState<Record<string, ElkPoint[]>>({})
  const selectedTables = useMemo(() => new Set(nodes.filter((n) => n.selected).map((n) => n.id)), [nodes])
  const edges: Edge[] = useMemo(() => flowEdges(graph, (count) => t('er.columns', { count }), positions, t('er.inferred.tip'), display === 'relations' ? cardLabel : undefined, routes).map((e) =>
    selectedTables.has(e.source) || selectedTables.has(e.target) ? { ...e, className: `${e.className} on`, zIndex: 10 } : e,
  ), [graph, positions, routes, selectedTables, t])

  const markDirty = () => editable && patch({ dirty: true })

  const autoLayout = (direction: Direction, all: boolean) => {
    setPositions(layout(graph, positions, { direction, all }))
    setPages([])
    markDirty()
    setTimeout(() => void flow.fitView({ padding: 0.1 }), 50)
  }

  // 选中的布局方式。显示的列变了、业务主题变了，都按它重排：表的高度和归属变了，旧位置会重叠
  const [layoutMode, setLayoutMode] = useState('LR:all')
  const [layouting, setLayouting] = useState(false)
  const pendingTopicLayout = useRef(false)
  const elkRun = useRef(0)
  const elkLayout = async (direction: ElkDirection) => {
    const run = ++elkRun.current
    setLayouting(true)
    try {
      const { layoutElk } = await import('./elk')
      const r = await layoutElk(graph, direction, grouped ? groups : undefined)
      if (run !== elkRun.current) return
      setPositions(r.positions)
      setRoutes(r.routes)
      setPages([])
      markDirty()
      setTimeout(() => void flow.fitView({ padding: 0.1 }), 50)
    } catch (e) {
      message.error((e as Error).message)
    } finally {
      if (run === elkRun.current) setLayouting(false)
    }
  }

  const applyLayout = (mode: string) => {
    const [kind, arg] = mode.split(':')
    setRoutes({})
    if (kind === 'elk') void elkLayout(arg as ElkDirection)
    else if (kind === 'page' || kind === 'pages') pageLayout(arg as PageOrientation, kind === 'pages')
    else if (grouped) {
      setPositions(layoutTopics(graph, groups))
      setPages([])
      markDirty()
      setTimeout(() => void flow.fitView({ padding: 0.1 }), 50)
    } else autoLayout(kind as Direction, true)
  }
  useEffect(() => {
    if (!pendingTopicLayout.current) return
    pendingTopicLayout.current = false
    applyLayout(layoutMode)
    // 只在需要重排时执行
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [graph, groups, grouped])

  const moveToTopic = (names: string[], id: string) => {
    pendingTopicLayout.current = true
    saveEdits(moveTables(edits, names, id))
  }

  const pageLayout = (orientation: PageOrientation, multi: boolean) => {
    if (multi) {
      const r = layoutPages(graph, orientation, grouped ? groups : undefined)
      setPositions(r.positions)
      setPages(r.pages)
    } else {
      setPositions(layoutPage(graph, orientation))
      setPages([])
    }
    markDirty()
    setTimeout(() => void flow.fitView({ padding: 0.1 }), 50)
  }

  const save = useCallback(async () => {
    if (!editable || !data || !dirty) return
    const diagram: ErDiagram = { ...data.diagram, display, tables: tableList, positions }
    try {
      if (target.kind === 'database') {
        await api.saveErLocal(target.profile, schema, diagram)
        patch({ fingerprint: 'local', dirty: false, loadedKey: `${tab.id}:local` })
        message.success(t('er.saved'))
        void dataQ.refetch()
        return
      }
      if (!modelId) return
      const fp = await api.saveDiagram(modelId, schema, diagramName, diagram, fingerprint)
      patch({ fingerprint: fp, dirty: false, loadedKey: `${tab.id}:${fp}` })
      message.success(t('er.saved'))
      void qc.invalidateQueries({ queryKey: ['model-diagrams', modelId] })
      void dataQ.refetch()
    } catch (e) {
      message.error((e as Error).message)
    }
  }, [editable, target, modelId, data, dirty, display, tableList, positions, api, schema, diagramName, fingerprint, message, t, qc, dataQ, patch, tab.id])

  const reload = () => {
    const go = async () => {
      useErTabs.getState().clear(tab.id)
      // 库：先让服务端的元数据缓存失效，否则读到的还是缓存中的表
      if (target.kind === 'database') await api.refresh(target.profile, schema).catch(() => {})
      void dataQ.refetch()
    }
    if (dirty) modal.confirm({ title: t('er.reloadConfirm'), okType: 'danger', onOk: go })
    else void go()
  }


  const onConnect = (c: Connection) => {
    if (!editable || !c.sourceHandle || !c.targetHandle) return
    const col = (h: string) => h.replace(/:(in|out)$/, '')
    const column = col(c.sourceHandle)
    const refColumn = col(c.targetHandle)
    if (column === TABLE_HANDLE || refColumn === TABLE_HANDLE) {
      message.info(t('er.key.needColumns'))
      return
    }
    setPending({ table: c.source, column, refTable: c.target, refColumn })
  }

  const deleteKey = (e: Edge) => {
    const index = (e.data as { logicalIndex: number | null } | undefined)?.logicalIndex
    if (!editable || index === null || index === undefined) return
    modal.confirm({
      title: t('er.key.deleteTitle'),
      content: (e.data as { title: string }).title,
      okType: 'danger',
      onOk: async () => {
        if (target.kind === 'database') await api.deleteErKey(target.profile, schema, e.source, index)
        else await api.deleteLogicalKey(modelId!, schema, e.source, index)
        void dataQ.refetch()
      },
    })
  }

  // 推测外键：当前画出的表中推出来的（与图上的虚线一致）
  const guessed = useMemo(
    () => (inferred ? [...inferKeys(shown).entries()].flatMap(([table, keys]) => keys.map((key) => ({ table, key }))) : []),
    [inferred, shown],
  )
  const confirmKeys = async (list: { table: string; key: LogicalKey }[]) => {
    try {
      for (const { table, key } of list) {
        if (target.kind === 'database') await api.addErKey(target.profile, schema, table, key)
        else await api.addLogicalKey(modelId!, schema, table, key)
      }
      message.success(t('er.inferred.confirmed', { count: list.length }))
    } catch (e) {
      message.error((e as Error).message)
    }
    void dataQ.refetch()
  }
  const confirmAll = () =>
    modal.confirm({
      title: t('er.inferred.confirmAllTitle', { count: guessed.length }),
      content: (
        <ul className="er-warnings">
          {guessed.map(({ table, key }) => (
            <li key={`${table}.${key.columns[0]}`}>
              {table}.{key.columns.join(', ')} → {key.ref_table}.{key.ref_columns.join(', ')}
            </li>
          ))}
        </ul>
      ),
      onOk: () => confirmKeys(guessed),
    })

  const openTable = (name: string) => {
    if (target.kind === 'model') useTabs.getState().openDesign('', { schema, table: name, model: target.path })
    else useTabs.getState().openData(target.profile, { schema, object: name, objectKind: 'table' })
  }

  const newTable = () => {
    if (target.kind !== 'model') return
    const id = useTabs.getState().openDesign('', { schema, table: null, model: target.path })
    useErTabs.getState().wait(id, tab.id)
  }

  // 右键既拖动画布又弹菜单：按下后移动过就是拖动。React Flow 在右键拖动时吞掉画布上的菜单事件，所以在这里处理
  const rightDown = useRef<{ x: number; y: number } | null>(null)
  const moveItems = () =>
    grouped
      ? [{ key: 'topics', label: `${t('er.groups.moveTo')} ›` }]
      : []

  const onCanvasMenu = (e: MouseEvent) => {
    e.preventDefault()
    const down = rightDown.current
    rightDown.current = null
    if (down && Math.hypot(e.clientX - down.x, e.clientY - down.y) > 4) {
      e.stopPropagation()
      return
    }
    // 表和连线的菜单由 onNodeContextMenu、onEdgeContextMenu 处理
    if ((e.target as HTMLElement).closest('.react-flow__node-table, .react-flow__edge')) return
    e.stopPropagation()
    const picked = nodes.filter((n) => n.selected && n.type === 'table').map((n) => n.id)
    if (picked.length) {
      const items = [{ key: 'copy', label: t('er.menu.copyImage') }, ...moveItems()]
      setMenu({
        x: e.clientX,
        y: e.clientY,
        items,
        on: (key) => {
          if (key === 'copy') void copyImage(picked)
          else if (key.startsWith('topic:')) moveToTopic(picked, key.slice(6))
        },
      })
    } else if (isModel && !readOnly) {
      setMenu({
        x: e.clientX,
        y: e.clientY,
        items: [{ key: 'new', label: t('er.menu.newTable') }],
        on: newTable,
      })
    }
  }

  /** 把选中的表（连同它们之间的线）画成图片放进剪贴板。 */
  const copyImage = async (ids: string[]) => {
    const picked = new Set(ids)
    setExporting(true)
    setNodes((ns) => ns.map((x) => ({ ...x, hidden: !picked.has(x.id), selected: false })))
    // 写剪贴板要在用户点击时立刻发起，图片用 Promise 交给它，渲染完再写入
    const rendered = (async () => {
      await new Promise((r) => setTimeout(r, 150))
      const viewport = document.querySelector<HTMLElement>(`[data-er-tab="${tab.id}"] .react-flow__viewport`)
      if (!viewport) throw new Error('viewport')
      const bg = getComputedStyle(document.documentElement).getPropertyValue('--panel').trim() || '#ffffff'
      return renderImage(viewport, getNodesBounds(flow.getNodes().filter((n) => picked.has(n.id))), 'png', bg)
    })()
    let saveInstead = false
    const written = navigator.clipboard
      .write([new ClipboardItem({ 'image/png': rendered.then(dataUrlBlob) })])
      .catch(() => {
        saveInstead = true
      })
    try {
      await written
      const url = await rendered
      if (saveInstead) {
        await savePng(url, `${schema}.png`)
        return
      }
      await written
      message.success(t('er.copied'))
    } catch (e) {
      message.error((e as Error).message)
    } finally {
      setNodes((ns) => ns.map((x) => ({ ...x, hidden: false })))
      setExporting(false)
    }
  }

  /** 把图片存成文件；取消时不提示。 */
  const savePng = async (url: string, name: string) => {
    if (desktop) {
      const path = await desktop.saveDialog(name, [{ name: 'PNG', extensions: ['png'] }])
      if (!path) return
      await api.saveImage(path, dataUrlBase64(url))
      message.info(t('er.copyFallback'))
    } else {
      const a = document.createElement('a')
      a.href = url
      a.download = name
      a.click()
      message.info(t('er.copyFallback'))
    }
  }

  const exportImage = async (format: ImageFormat, white: boolean) => {
    setExporting(true)
    setLightExport(white)
    // 去掉选中的标记；关掉"只渲染可见区域"，等全部节点画出来
    setNodes((ns) => ns.map((x) => ({ ...x, selected: false })))
    await new Promise((r) => setTimeout(r, 150))
    try {
      const viewport = document.querySelector<HTMLElement>(`[data-er-tab="${tab.id}"] .react-flow__viewport`)
      if (!viewport) return
      const bg = white ? '#ffffff' : getComputedStyle(document.body).getPropertyValue('--bg').trim() || '#ffffff'
      const url = await renderImage(viewport, getNodesBounds(flow.getNodes()), format, bg)
      const base = isModel ? (diagramName === DEFAULT_DIAGRAM ? schema : diagramName) : schema
      const name = imageName(base, format)
      if (desktop) {
        const path = await desktop.saveDialog(name, [{ name: format.toUpperCase(), extensions: [format] }])
        if (path) {
          await api.saveImage(path, dataUrlBase64(url))
          message.success(t('er.exported'))
        }
      } else {
        const a = document.createElement('a')
        a.href = url
        a.download = name
        a.click()
      }
    } catch (e) {
      message.error((e as Error).message)
    } finally {
      setExporting(false)
      setLightExport(false)
    }
  }

  /** 导出设计文档：范围默认为当前这张图。 */
  const openDoc = () => {
    if (target.kind === 'database') {
      useDocExport.getState().open({ kind: 'database', profile: target.profile, schema })
      return
    }
    const m = modelQ.data
    if (!m) return
    useDocExport.getState().open({
      kind: 'model',
      model: m.id,
      path: m.path,
      name: m.info.name,
      description: m.info.description ?? null,
      schemas: m.info.schemas.includes(schema) ? m.info.schemas : [...m.info.schemas, schema],
      schema,
      diagram: diagramName,
    })
  }

  const [search, setSearch] = useState('')
  const locate = (name: string) => {
    const n = flow.getNode(name)
    if (!n) return
    setNodes((ns) => ns.map((x) => ({ ...x, selected: x.id === name })))
    void flow.setCenter(n.position.x + (n.measured?.width ?? 240) / 2, n.position.y + 40, { zoom: 1, duration: 300 })
  }

  const [hover, setHover] = useState<{ x: number; y: number; text: string } | null>(null)
  const [menu, setMenu] = useState<{ x: number; y: number; items: MenuItem[]; on(key: string): void } | null>(null)
  // 点菜单以外的地方关闭
  useEffect(() => {
    if (!menu) return
    const close = () => setMenu(null)
    window.addEventListener('mousedown', close)
    return () => window.removeEventListener('mousedown', close)
  }, [menu])

  const onKeyDown = (e: KeyboardEvent) => {
    if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {
      e.preventDefault()
      void save()
    }
  }

  if (modelQ.error) return <Alert type="error" style={{ margin: 12 }} title={(modelQ.error as Error).message} />
  if (dataQ.error) return <Alert type="error" style={{ margin: 12 }} title={(dataQ.error as Error).message} action={<Button onClick={reload}>{t('er.reload')}</Button>} />
  if (!data) return <Spin style={{ margin: 48 }} />

  const readOnly = !editable
  const isTopic = tableList !== 'all'
  const title = isModel
    ? `${modelQ.data?.info.name ?? ''} / ${schema} · ${diagramName === DEFAULT_DIAGRAM ? t('er.defaultDiagram') : diagramName}`
    : `${schemaLabel(schema)} · ${t(readOnly ? 'er.readOnly' : 'er.localOnly')}`
  return (
    <div className="er-view" data-er-tab={tab.id} onKeyDown={onKeyDown} tabIndex={-1}>
      <div className="row toolbar" style={{ gap: 6, flexWrap: 'wrap' }}>
        <b>{title}</b>
        {dirty && <span className="err">● {t('er.unsaved')}</span>}
        <span className="grow" />
        <AutoComplete
          size="small"
          style={{ width: 160 }}
          placeholder={t('er.search')}
          value={search}
          onChange={setSearch}
          options={searchTables(tables.map((x) => x.table), search).map((n) => ({ value: n }))}
          onSelect={(v: string) => locate(v)}
        />
        <Segmented
          size="small"
          value={display}
          onChange={(v) => {
            pendingTopicLayout.current = true
            patch({ display: v as ErDisplay })
            markDirty()
          }}
          options={[
            { value: 'columns', label: t('er.display.columns') },
            { value: 'keys', label: t('er.display.keys') },
            { value: 'names', label: t('er.display.names') },
            { value: 'relations', label: t('er.display.relations') },
          ]}
        />
        <Segmented
          size="small"
          value={cnNames ? 'cn' : 'physical'}
          title={t('er.names.hint')}
          onChange={(v) => useSettings.getState().set(NAMES_KEY, v === 'cn' ? 'cn' : null)}
          options={[
            { value: 'physical', label: t('er.names.physical') },
            { value: 'cn', label: t('er.names.cn') },
          ]}
        />
        <Dropdown
          menu={{
            items: [
              { key: 'LR:all', label: t('er.layout.horizontal') },
              { key: 'TB:all', label: t('er.layout.vertical') },
              { type: 'divider' },
              { key: 'elk:RIGHT', label: t('er.layout.elkRight') },
              { key: 'elk:DOWN', label: t('er.layout.elkDown') },
              { type: 'divider' },
              { key: 'pages:portrait', label: t('er.layout.a4PagesPortrait') },
              { key: 'pages:landscape', label: t('er.layout.a4PagesLandscape') },
              { type: 'divider' },
              { key: 'page:portrait', label: t('er.layout.a4Portrait') },
              { key: 'page:landscape', label: t('er.layout.a4Landscape') },
            ],
            selectable: true,
            selectedKeys: [layoutMode],
            onClick: ({ key }) => {
              setLayoutMode(key)
              applyLayout(key)
            },
          }}
        >
          <Button size="small" type="text" loading={layouting} icon={<IconLayoutDistributeHorizontal size={16} />}>
            {t(LAYOUT_LABELS[layoutMode as keyof typeof LAYOUT_LABELS])}
          </Button>
        </Dropdown>
        <Checkbox
          checked={comments}
          onChange={(e) => useSettings.getState().set(COMMENTS_KEY, e.target.checked ? 'on' : null)}
        >
          {t('er.comments')}
        </Checkbox>
        <Checkbox
          checked={grouped}
          title={t('er.groups.hint')}
          onChange={(e) => {
            pendingTopicLayout.current = true
            useSettings.getState().set(GROUPS_KEY, e.target.checked ? 'on' : null)
            setTopic(null)
          }}
        >
          {t('er.groups.label')}
        </Checkbox>
        <Checkbox
          checked={inferred}
          title={t('er.inferred.hint')}
          onChange={(e) => useSettings.getState().set(INFERRED_KEY, e.target.checked ? null : 'off')}
        >
          {t('er.inferred.label')}
        </Checkbox>
        {!readOnly && guessed.length > 0 && (
          <Button size="small" type="text" onClick={confirmAll}>
            {t('er.inferred.confirmAll')}
          </Button>
        )}
        <Button size="small" type="text" icon={<IconFocusCentered size={16} />} title={t('er.fit')} onClick={() => void flow.fitView({ padding: 0.1 })} />
        {data.warnings.length > 0 && (
          <Popover
            content={
              <ul className="er-warnings">
                {data.warnings.map((w) => (
                  <li key={w}>{w}</li>
                ))}
              </ul>
            }
          >
            <Badge count={data.warnings.length} size="small">
              <Button size="small" type="text" icon={<IconAlertTriangle size={16} />} />
            </Badge>
          </Popover>
        )}
        {isModel && isTopic && !readOnly && (
          <Button size="small" type="text" icon={<IconPlus size={16} />} onClick={() => setAdding(true)}>
            {t('er.addTables')}
          </Button>
        )}
        <Dropdown
          menu={{
            items: [
              { key: 'svg', label: t('er.export.svg') },
              { key: 'png', label: t('er.export.png') },
              { key: 'svg:white', label: t('er.export.svgWhite') },
              { key: 'png:white', label: t('er.export.pngWhite') },
              { type: 'divider' },
              { key: 'doc', label: t('er.export.designDoc') },
            ],
            onClick: ({ key }) => {
              if (key === 'doc') {
                openDoc()
                return
              }
              const [f, w] = key.split(':')
              void exportImage(f as ImageFormat, w === 'white')
            },
          }}
        >
          <Button size="small" type="text" loading={exporting} icon={<IconPhoto size={16} />}>
            {t('er.export.title')}
          </Button>
        </Dropdown>
        <Button size="small" type="text" icon={<IconRefresh size={16} />} title={t('er.reload')} onClick={reload} />
        {!isModel && (
          <Button
            size="small"
            icon={<IconCube size={16} />}
            onClick={() => useModelDialogs.getState().openReverse({ profileId: target.profile, schema })}
          >
            {t('er.saveAsModel')}
          </Button>
        )}
        {(isModel || !readOnly) && (
          <Button size="small" type="primary" icon={<IconDeviceFloppy size={16} />} disabled={!dirty || readOnly} onClick={() => void save()}>
            {t('er.save')}
          </Button>
        )}
      </div>
      <div
        className="er-canvas grow"
        data-theme={lightExport ? 'light' : undefined}
        onPointerDownCapture={(e) => {
          if (e.button === 2) rightDown.current = { x: e.clientX, y: e.clientY }
        }}
        onContextMenuCapture={onCanvasMenu}
      >
        {data && !data.tables.length && <Empty className="er-empty" description={t(tableList === 'all' ? 'er.empty' : 'er.emptyDiagram')} />}
        <ReactFlow
          nodes={nodes}
          edges={edges}
          nodeTypes={NODE_TYPES}
          edgeTypes={EDGE_TYPES}
          onNodesChange={onNodesChange}
          selectionOnDrag
          panOnDrag={[1, 2]}
          selectionMode={SelectionMode.Partial}
          onNodeDragStop={(_, __, dragged) => {
            const next = { ...positions }
            setRoutes({})
            for (const n of dragged) next[n.id] = { x: Math.round(n.position.x), y: Math.round(n.position.y) }
            setPositions(next)
            markDirty()
          }}
          onNodeDoubleClick={(_, n) => n.type === 'table' && !n.data.error && openTable(n.id)}
          onConnect={onConnect}
          nodesConnectable={!readOnly}
          edgesFocusable
          onEdgesDelete={(es) => es.forEach(deleteKey)}
          deleteKeyCode={readOnly ? null : 'Delete'}
          onBeforeDelete={async ({ nodes: ns, edges: es }) => ns.length === 0 && es.every((e) => e.id.startsWith('lk:'))}
          onNodeContextMenu={(e, n) => {
            e.preventDefault()
            if (n.type !== 'table') return
            const copy = { key: 'copy', label: t('er.menu.copyImage') }
            const moveTo = moveItems()
            const items = isModel
              ? [
                  { key: 'design', label: t('er.menu.design') },
                  ...(isTopic && !readOnly ? [{ key: 'remove', label: t('er.menu.remove') }] : []),
                  copy,
                  ...moveTo,
                ]
              : [
                  { key: 'data', label: t('er.menu.data') },
                  { key: 'design-db', label: t('er.menu.design') },
                  copy,
                  ...moveTo,
                ]
            setMenu({
              x: e.clientX,
              y: e.clientY,
              items,
              on: (key) => {
                if (key.startsWith('topic:')) {
                  const chosen = nodes.filter((x) => x.selected && x.type === 'table').map((x) => x.id)
                  moveToTopic(chosen.includes(n.id) ? chosen : [n.id], key.slice(6))
                } else if (key === 'copy') {
                  const picked = nodes.filter((x) => x.selected && x.type === 'table').map((x) => x.id)
                  void copyImage(picked.includes(n.id) ? picked : [n.id])
                } else if (key === 'design' || key === 'data') openTable(n.id)
                else if (key === 'design-db' && target.kind === 'database') useTabs.getState().openDesign(target.profile, { schema, table: n.id })
                else if (key === 'remove' && isTopic) {
                  patch({ tables: (tableList as string[]).filter((x) => x !== n.id), dirty: true })
                }
              },
            })
          }}
          onEdgeContextMenu={(e, edge) => {
            e.preventDefault()
            if (readOnly) return
            if (edge.id.startsWith('ik:')) {
              // id 是 ik:表名:序号，表名里可能有冒号
              const rest = edge.id.slice(3)
              const cut = rest.lastIndexOf(':')
              const table = rest.slice(0, cut)
              const key = inferKeys(shown).get(table)?.[Number(rest.slice(cut + 1))]
              if (key) setMenu({ x: e.clientX, y: e.clientY, items: [{ key: 'confirm', label: t('er.inferred.confirm') }], on: () => void confirmKeys([{ table, key }]) })
              return
            }
            if (!edge.id.startsWith('lk:')) return
            setMenu({ x: e.clientX, y: e.clientY, items: [{ key: 'delete', label: t('er.key.delete'), danger: true }], on: () => deleteKey(edge) })
          }}
          onPaneClick={() => setMenu(null)}
          onEdgeMouseEnter={(e, edge) => setHover({ x: e.clientX, y: e.clientY, text: (edge.data as { title: string }).title })}
          onEdgeMouseLeave={() => setHover(null)}
          onlyRenderVisibleElements={!exporting}
          colorMode={lightExport ? 'light' : isDarkTheme(theme) ? 'dark' : 'light'}
          fitView
          minZoom={0.05}
          maxZoom={2}
          proOptions={{ hideAttribution: true }}
        >
          <Background gap={16} color="var(--border-strong)" />
          <Controls showInteractive={false} />
          <MiniMap
            pannable
            zoomable
            nodeColor="var(--text-2)"
            nodeStrokeColor="var(--text)"
            bgColor="var(--panel)"
            maskColor="color-mix(in srgb, var(--text) 14%, transparent)"
            style={{ border: '1px solid var(--border-strong)' }}
          />
        </ReactFlow>
        {grouped && (
          <TopicPanel
            topics={topics}
            current={topic}
            onSelect={setTopic}
            onRename={(id, name) => saveEdits({ ...edits, names: { ...edits.names, [id]: name } })}
            onAdd={() => {
              const id = `t${Date.now()}`
              saveEdits({ ...edits, names: { ...edits.names, [id]: t('er.groups.new') } })
              setEditingTopic(id)
            }}
            onEditTables={setEditingTopic}
            onDelete={(id) => {
              const found = topics.find((x) => x.id === id)
              if (!found) return
              pendingTopicLayout.current = true
              saveEdits(deleteTopic(edits, found))
              if (topic === id) setTopic(null)
            }}
            onReset={() => {
              const reset = () => {
                pendingTopicLayout.current = true
                saveEdits(EMPTY_EDITS)
                setTopic(null)
              }
              if (Object.keys(edits.names).length === 0 && Object.keys(edits.tables).length === 0) reset()
              else {
                modal.confirm({
                  title: t('er.groups.resetConfirm'),
                  content: t('er.groups.resetConfirmHint'),
                  okType: 'danger',
                  onOk: reset,
                })
              }
            }}
          />
        )}
        {editingTopic && topics.some((x) => x.id === editingTopic) && (
          <TopicTablesDialog
            topic={topics.find((x) => x.id === editingTopic)!}
            tables={tables}
            groups={groups}
            onCancel={() => setEditingTopic(null)}
            onOk={(names) => {
              pendingTopicLayout.current = true
              saveEdits(setTopicTables(edits, topics.find((x) => x.id === editingTopic)!, names))
              setEditingTopic(null)
            }}
          />
        )}
        {hover && (
          <div className="er-tip" style={{ left: hover.x + 12, top: hover.y + 12 }}>
            {hover.text}
          </div>
        )}
        {menu && (
          <div
            className="er-menu"
            style={{ left: Math.min(menu.x, window.innerWidth - 200), top: Math.min(menu.y, window.innerHeight - 40 * menu.items.length - 16) }}
            onMouseDown={(e) => e.stopPropagation()}
          >
            <Menu
              selectable={false}
              items={menu.items}
              onClick={({ key }) => {
                // 主题列表在同一个菜单里展开：子菜单的弹层定位不到 fixed 的菜单上
                if (key === 'topics') {
                  setMenu({ ...menu, items: topics.map((x) => ({ key: `topic:${x.id}`, label: x.name })) })
                  return
                }
                menu.on(key)
                setMenu(null)
              }}
            />
          </div>
        )}
      </div>
      {pending && (
        <KeyDialog
          pending={pending}
          onCancel={() => setPending(null)}
          onOk={async (name, comment) => {
            try {
              const key = {
                name: name || null,
                columns: [pending.column],
                ref_table: pending.refTable,
                ref_columns: [pending.refColumn],
                comment: comment || null,
              }
              if (target.kind === 'database') await api.addErKey(target.profile, schema, pending.table, key)
              else await api.addLogicalKey(modelId!, schema, pending.table, key)
              setPending(null)
              void dataQ.refetch()
            } catch (e) {
              message.error((e as Error).message)
            }
          }}
        />
      )}
      {adding && data && (
        <AddTablesDialog
          all={data.tables.map((x) => x.table)}
          current={tableList === 'all' ? [] : tableList}
          onCancel={() => setAdding(false)}
          onOk={(names) => {
            patch({ tables: [...(tableList === 'all' ? [] : tableList), ...names], dirty: true })
            setAdding(false)
          }}
        />
      )}
    </div>
  )
}

function KeyDialog({ pending, onOk, onCancel }: { pending: PendingKey; onOk(name: string, comment: string): void; onCancel(): void }) {
  const { t } = useTranslation()
  const [name, setName] = useState(`lk_${pending.table}_${pending.refTable}`)
  const [comment, setComment] = useState('')
  return (
    <Modal open title={t('er.key.title')} onCancel={onCancel} onOk={() => onOk(name.trim(), comment.trim())}>
      <p>
        {pending.table}.{pending.column} → {pending.refTable}.{pending.refColumn}
      </p>
      <Form layout="vertical">
        <Form.Item label={t('er.key.name')}>
          <Input value={name} onChange={(e) => setName(e.target.value)} />
        </Form.Item>
        <Form.Item label={t('er.key.comment')}>
          <Input value={comment} onChange={(e) => setComment(e.target.value)} />
        </Form.Item>
      </Form>
    </Modal>
  )
}

function AddTablesDialog({ all, current, onOk, onCancel }: {
  all: DesignTableModel[]
  current: string[]
  onOk(names: string[]): void
  onCancel(): void
}) {
  const { t } = useTranslation()
  const [picked, setPicked] = useState<string[]>([])
  const options = all.filter((x) => !current.includes(x.name)).map((x) => ({ value: x.name }))
  return (
    <Modal open title={t('er.addTables')} onCancel={onCancel} onOk={() => onOk(picked)} okButtonProps={{ disabled: !picked.length }}>
      <Select mode="multiple" style={{ width: '100%' }} value={picked} onChange={setPicked} options={options} showSearch />
    </Modal>
  )
}

const INFERRED_KEY = 'ui.er.inferred'
const COMMENTS_KEY = 'ui.er.comments'
const NAMES_KEY = 'ui.er.names'
const GROUPS_KEY = 'ui.er.groups'

type ErFlowNode = TableNodeType | FrameNodeType
type MenuItem = NonNullable<MenuProps['items']>[number]

const LAYOUT_LABELS = {
  'LR:all': 'er.layout.horizontal',
  'TB:all': 'er.layout.vertical',
  'elk:RIGHT': 'er.layout.elkRight',
  'elk:DOWN': 'er.layout.elkDown',
  'pages:portrait': 'er.layout.a4PagesPortrait',
  'pages:landscape': 'er.layout.a4PagesLandscape',
  'page:portrait': 'er.layout.a4Portrait',
  'page:landscape': 'er.layout.a4Landscape',
} as const

export default function ErView({ tab }: { tab: QueryTab }) {
  return (
    <ReactFlowProvider>
      <Canvas tab={tab} />
    </ReactFlowProvider>
  )
}
