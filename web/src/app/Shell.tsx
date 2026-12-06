// 主窗口布局（M1 设计稿第 1 部分）：标题栏；活动栏 + 可拖动、可折叠的侧栏 + 工作区；状态栏。
// 侧栏宽度经 useDefaultLayout 存进设置（ui.layout.*），下次启动恢复。
// 没有查询标签时工作区显示欢迎页；工作区（Monaco、结果表格）懒加载。

import { Button, Spin } from 'antd'
import { IconDatabase, IconFileCode, IconHistory, IconPlus, IconCube, IconSettings, IconStar, IconTool } from '@tabler/icons-react'
import { Suspense, lazy, useEffect, useRef } from 'react'
import { useTranslation } from 'react-i18next'
import { Group, Panel, type PanelImperativeHandle, Separator, useDefaultLayout } from 'react-resizable-panels'

import AiDialog from '../features/ai/AiDialog'
import { useQueryActions } from '../features/editor/actions'
import { type EditorCommand, sendCommand } from '../features/editor/commands'
import { useTabs } from '../features/editor/tabs'
import ExportDialog from '../features/export/ExportDialog'
import BackupDialog from '../features/import/BackupDialog'
import ArchiveDialog from '../features/import/ArchiveDialog'
import BackupRunsDialog from '../features/import/BackupRunsDialog'
import FakeBatchDialog from '../features/import/FakeBatchDialog'
import FakeDataDialog from '../features/import/FakeDataDialog'
import ImportDialog from '../features/import/ImportDialog'
import SqlFileDialog from '../features/import/SqlFileDialog'
import FavoriteDialog from '../features/favorites/FavoriteDialog'
import FavoritesPanel from '../features/favorites/FavoritesPanel'
import HistoryPanel from '../features/history/HistoryPanel'
import ExportDocDialog from '../features/document/ExportDocDialog'
import { LintStartDialog } from '../features/lint/LintStartDialog'
import ModelDialogs from '../features/model/ModelDialogs'
import SearchDialog from '../features/tree/SearchDialog'
import ModelsPanel from '../features/model/ModelsPanel'
import OpsPanel from '../features/ops/OpsPanel'
import LocateButton from '../features/tree/LocateButton'
import ObjectTree from '../features/tree/ObjectTree'
import { useHost } from '../shared/host'
import { layoutStorage } from '../shared/settings'
import StatusBar from './StatusBar'
import TitleBar from './TitleBar'
import NoticeHost from './NoticeHost'
import { type SideKey, useUi } from './ui'
import auditDark from './brand/logo-audit-dark.svg'
import auditLight from './brand/logo-audit.svg'
import sloth from './brand/sloth-flat.webp'
import standaloneDark from './brand/logo-standalone-dark.svg'
import standaloneLight from './brand/logo-standalone.svg'

const LOCKUPS = { standalone: [standaloneLight, standaloneDark], audit: [auditLight, auditDark] } as const

// Monaco 自带文字的语言要在它加载前设定，所以先加载语言包再加载工作区
const Workspace = lazy(async () => {
  const { loadMonacoLocale } = await import('../features/editor/monacoLocale')
  await loadMonacoLocale()
  return import('../features/editor/Workspace')
})

// 侧栏名称在渲染时按 app.side.<key> 取
const SIDES: { key: SideKey; icon: typeof IconDatabase }[] = [
  { key: 'db', icon: IconDatabase },
  { key: 'models', icon: IconCube },
  { key: 'history', icon: IconHistory },
  { key: 'favorites', icon: IconStar },
  { key: 'ops', icon: IconTool },
]

function SideContent({ side }: { side: SideKey }) {
  if (side === 'db') return <ObjectTree />
  if (side === 'models') return <ModelsPanel />
  if (side === 'history') return <HistoryPanel />
  if (side === 'favorites') return <FavoritesPanel />
  return <OpsPanel />
}

function Welcome() {
  const { t } = useTranslation()
  const openConnection = useUi((s) => s.openConnection)
  const { newQuery } = useQueryActions()
  const { hidden, edition = 'standalone' } = useHost()
  const [light, dark] = LOCKUPS[edition]
  return (
    <div className="welcome">
      <img className="welcome-mascot" src={sloth} width={128} height={128} alt="" />
      {/* 品牌组合用矢量原件整体缩放；深浅两张按 data-tone 显示一张 */}
      <div className="welcome-brand" role="img" aria-label={t('common.appName')}>
        <img className="brand-light" src={light} height={48} alt="" />
        <img className="brand-dark" src={dark} height={48} alt="" />
      </div>
      <div className="row" style={{ gap: 8 }}>
        {!hidden?.('new-connection') && (
          <Button type="primary" icon={<IconPlus size={14} />} onClick={() => openConnection(null)}>
            {t('app.welcome.newConnection')}
          </Button>
        )}
        <Button icon={<IconFileCode size={14} />} onClick={() => newQuery()}>
          {t('app.welcome.newQuery')}
        </Button>
      </div>
      <div className="muted">{t('app.welcome.hint')}</div>
    </div>
  )
}

/** 全局快捷键（M1 设计文档 1.3 节）。焦点在编辑器里时由 Monaco 的动作处理，这里处理焦点在别处的情况。 */
function shortcut(e: KeyboardEvent): EditorCommand | 'new-connection' | 'new-query' | 'close-tab' | null {
  const ctrl = e.ctrlKey || e.metaKey
  const key = e.key.toLowerCase()
  if (ctrl && !e.shiftKey && !e.altKey && key === 'n') return 'new-connection'
  if (ctrl && !e.shiftKey && !e.altKey && key === 't') return 'new-query'
  if (ctrl && !e.shiftKey && !e.altKey && key === 'w') return 'close-tab'
  if (ctrl && key === 'enter') return 'run-current'
  if (!ctrl && !e.altKey && key === 'f5') return 'run-all'
  if ((ctrl && key === 'pause') || (e.metaKey && key === '.')) return 'cancel'
  if (e.shiftKey && e.altKey && key === 'f') return 'format'
  if (ctrl && !e.shiftKey && !e.altKey && key === 'd') return 'favorite'
  return null
}

export default function Shell() {
  const { t } = useTranslation()
  const { side, toggleSide, setSettingsOpen, openConnection } = useUi()
  const { hidden } = useHost()
  const { newQuery, closeActive } = useQueryActions()
  const hasTabs = useTabs((s) => s.tabs.length > 0)
  const sidePanel = useRef<PanelImperativeHandle | null>(null)
  const layout = useDefaultLayout({ id: 'main', storage: layoutStorage })

  // 侧栏折叠状态跟随 side
  useEffect(() => {
    const p = sidePanel.current
    if (!p) return
    if (side === null) p.collapse()
    else if (p.isCollapsed()) p.expand()
  }, [side])

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const cmd = shortcut(e)
      if (!cmd) return
      e.preventDefault()
      if (cmd === 'new-connection') {
        if (!hidden?.('new-connection')) openConnection(null)
      } else if (cmd === 'new-query') newQuery()
      else if (cmd === 'close-tab') closeActive()
      else sendCommand(cmd)
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [openConnection, newQuery, closeActive])

  const current = SIDES.find((s) => s.key === side)
  return (
    <div className="shell">
      <TitleBar />
      <NoticeHost />
      <div className="row grow" style={{ alignItems: 'stretch', minHeight: 0 }}>
        <div className="activity">
          {SIDES.filter(({ key }) => !hidden?.(`side:${key}`)).map(({ key, icon: Icon }) => (
            <button
              type="button"
              key={key}
              className={`a${side === key ? ' on' : ''}`}
              title={t(`app.side.${key}` as const)}
              aria-label={t(`app.side.${key}` as const)}
              aria-pressed={side === key}
              onClick={() => toggleSide(key)}
            >
              <Icon size={20} aria-hidden />
            </button>
          ))}
          <span className="grow" />
          {!hidden?.('settings') && (
            <button
              type="button"
              className="a"
              title={t('app.settings.title')}
              aria-label={t('app.settings.title')}
              onClick={() => setSettingsOpen(true)}
            >
              <IconSettings size={20} aria-hidden />
            </button>
          )}
        </div>
        <Group orientation="horizontal" className="grow" {...layout}>
          <Panel id="side" panelRef={sidePanel} defaultSize={270} minSize={200} maxSize={600} collapsible>
            {current && (
              <div className="side">
                <div className="row side-h">
                  <span className="grow">{t(`app.side.${current.key}` as const)}</span>
                  {/* 各侧栏都放，点了切到对象树或模型面板 */}
                  <LocateButton />
                </div>
                <div className="side-body">
                  <SideContent side={current.key} />
                </div>
              </div>
            )}
          </Panel>
          <Separator className="splitter" />
          <Panel id="work" minSize={400}>
            {hasTabs ? (
              <Suspense fallback={<Spin style={{ margin: 48 }} />}>
                <Workspace />
              </Suspense>
            ) : (
              <Welcome />
            )}
          </Panel>
        </Group>
      </div>
      <StatusBar />
      <FavoriteDialog />
      <SearchDialog />
      <ExportDialog />
      <ImportDialog />
      <FakeDataDialog />
      <FakeBatchDialog />
      <BackupDialog />
      <BackupRunsDialog />
      <ArchiveDialog />
      <SqlFileDialog />
      <ModelDialogs />
      <ExportDocDialog />
      <LintStartDialog />
      <AiDialog />
    </div>
  )
}
