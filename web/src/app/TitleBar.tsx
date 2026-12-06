// 自绘标题栏（M1 设计稿第 1、5 部分）：菜单、居中标题、置顶按钮、窗口按钮。
// 空白处按下鼠标开始拖动窗口，双击最大化或还原。macOS 不画菜单（用系统菜单栏），左侧给红黄绿按钮留位置；
// 浏览器模式只有菜单和标题。

import { App, Dropdown, type MenuProps } from 'antd'
import { useQuery } from '@tanstack/react-query'
import {
  type Icon,
  IconAlignLeft,
  IconBell,
  IconCheck,
  IconChevronDown,
  IconChevronUp,
  IconCopy,
  IconDatabase,
  IconDatabaseImport,
  IconDeviceDesktop,
  IconDownload,
  IconFileCode,
  IconFileImport,
  IconFilePlus,
  IconFlower,
  IconFocusCentered,
  IconFolderOpen,
  IconGitCompare,
  IconHistory,
  IconInfoCircle,
  IconListTree,
  IconMinus,
  IconMoon,
  IconMountain,
  IconPin,
  IconPlayerPlay,
  IconPlayerStop,
  IconPlayerTrackNext,
  IconPlug,
  IconPower,
  IconRefresh,
  IconCube,
  IconSearch,
  IconSettings,
  IconSquare,
  IconStar,
  IconSun,
  IconTablePlus,
  IconTool,
  IconX,
} from '@tabler/icons-react'
import { type MouseEvent, useEffect } from 'react'
import { useTranslation } from 'react-i18next'

import { useConnectionImport } from '../features/connections/ImportConnectionsDialog'
import { useQueryActions } from '../features/editor/actions'
import { type EditorCommand, sendCommand } from '../features/editor/commands'
import { useTabs } from '../features/editor/tabs'
import { useImportDialogs } from '../features/import/dialog'
import { useLintStart } from '../features/lint/dialog'
import { useModelDialogs } from '../features/model/dialogs'
import { useSearchDialog } from '../features/tree/SearchDialog'
import { useHost, withoutHidden } from '../shared/host'
import { useSetting, useSettings } from '../shared/settings'
import { type WindowAction, desktop, titleBarInset } from '../shared/shell'
import { THEME_KEY, type ThemePref, parseThemePref } from '../shared/theme'
import { type MenuGroup, buildMenus } from './menus'
import { useApi } from './context'
import logo from './logo.svg'
import { type SideKey, useUi } from './ui'
import { useShellInfo } from './useShellInfo'

const RELEASES = 'https://github.com/byteswalk/datluma/releases'

const MENU_ICONS: Record<string, Icon> = {
  'new-connection': IconPlug,
  'import-connections': IconDatabaseImport,
  'new-query': IconFilePlus,
  'close-tab': IconX,
  'global-search': IconSearch,
  'new-table': IconTablePlus,
  import: IconFileImport,
  'sql-file': IconFileCode,
  'open-model': IconFolderOpen,
  'new-model': IconCube,
  compare: IconGitCompare,
  settings: IconSettings,
  quit: IconPower,
  'side:db': IconDatabase,
  'side:models': IconCube,
  'side:history': IconHistory,
  'side:favorites': IconStar,
  'side:ops': IconTool,
  'theme:system': IconDeviceDesktop,
  'theme:light': IconSun,
  'theme:dark': IconMoon,
  'theme:slate': IconMountain,
  'theme:rose': IconFlower,
  'sql:run-current': IconPlayerPlay,
  'sql:run-all': IconPlayerTrackNext,
  'sql:cancel': IconPlayerStop,
  'sql:format': IconAlignLeft,
  'sql:explain': IconListTree,
  'sql:favorite': IconStar,
  'window:on-top': IconPin,
  'window:reset': IconRefresh,
  'help:check-update': IconDownload,
  'help:auto-check': IconBell,
  'help:about': IconInfoCircle,
}

const QUICKBAR_KEY = 'ui.quickbar'

/** 快捷栏的按钮（菜单项的 key），`null` 是分隔线。 */
const QUICK: (string | null)[] = ['new-connection', 'new-query', null, 'global-search', 'new-table', 'import', 'sql-file', null, 'compare', 'open-model']

function toAntItems(g: MenuGroup): MenuProps['items'] {
  return g.items.map((i, n) =>
    i === 'divider'
      ? { type: 'divider', key: `d${n}` }
      : {
          key: i.key,
          label: (
            <span className="row" style={{ gap: 24, minWidth: 180 }}>
              <span className="grow">{i.label}</span>
              {i.shortcut && <span className="muted">{i.shortcut}</span>}
              {i.checked && <IconCheck size={14} color="var(--accent)" />}
            </span>
          ),
          icon: <MenuIcon id={i.key} />,
        },
  )
}

function MenuIcon({ id }: { id: string }) {
  const Glyph = MENU_ICONS[id]
  return Glyph ? <Glyph size={16} /> : <span style={{ display: 'inline-block', width: 16 }} />
}

export default function TitleBar() {
  const { hidden } = useHost()
  const { t } = useTranslation()
  const info = useShellInfo()
  const { modal } = App.useApp()
  const ui = useUi()
  const theme = parseThemePref(useSetting(THEME_KEY))
  const act = (a: WindowAction) => desktop?.action(a).catch((e: unknown) => console.warn(a, e))
  const { newQuery, closeActive } = useQueryActions()
  const api = useApi()
  const { data: profiles } = useQuery({ queryKey: ['profiles'], queryFn: () => api.profiles() })
  const tab = useTabs((s) => s.tabs.find((t) => t.id === s.active))
  const profile = profiles?.find((p) => p.id === tab?.profileId)
  // 标题："当前标签 · 连接 — DATLUMA 数览"
  const appName = t('common.appName')
  const title = !tab
    ? appName
    : // 规范库、规范检查、迁移标签不绑连接，来源在标签里已写明，不加连接段（否则会退化成"模型"）
      tab.lint || tab.migrate
      ? t('app.titleBar.windowTitlePlain', { tab: tab.title, app: appName })
      : t('app.titleBar.windowTitle', {
          tab: tab.title,
          // 模型的设计器标签、比对标签不绑定连接
          connection: tab.profileId ? (profile?.name ?? t('app.status.connectionDeleted')) : t('app.side.models'),
          app: appName,
        })
  // 原生窗口标题（任务栏、Alt+Tab）跟着当前标签走
  useEffect(() => {
    document.title = title
    desktop?.setTitle(title).catch(console.warn)
  }, [title])
  // 标题栏底色跟状态栏一致，按当前标签（没有标签时按选中的连接）的环境（shell.css 的 .titlebar.env-*）
  const envProfile = tab ? profile : profiles?.find((p) => p.id === ui.selectedProfile)
  const env = envProfile?.environment && envProfile.environment !== 'none' ? ` env-${envProfile.environment}` : ''

  const run = (key: string) => {
    const [kind, arg] = key.split(':')
    if (key === 'new-connection') ui.openConnection(null)
    else if (key === 'import-connections') useConnectionImport.getState().show(true)
    else if (key === 'new-query') newQuery()
    else if (key === 'close-tab') closeActive()
    else if (key === 'global-search') {
      const id = ui.selectedProfile ?? (tab?.profileId || undefined) ?? profiles?.[0]?.id
      if (!id) ui.openConnection(null)
      else useSearchDialog.getState().open(id)
    }
    else if (key === 'new-table') {
      // 连接同"导入"；schema 用当前数据标签或设计器标签的，没有时在设计器的"选项"中选
      const id = ui.selectedProfile ?? (tab?.profileId || undefined) ?? profiles?.[0]?.id
      const schema = (tab?.profileId === id && (tab?.data?.schema ?? tab?.design?.schema)) || ''
      if (!id) ui.openConnection(null)
      else useTabs.getState().openDesign(id, { schema, table: null })
    }
    else if (key === 'import' || key === 'sql-file') {
      // 用对象树中选中的连接，没有时用当前标签的、第一个连接；一个都没有时新建连接
      const id = ui.selectedProfile ?? (tab?.profileId || undefined) ?? profiles?.[0]?.id
      if (!id) ui.openConnection(null)
      else if (key === 'import') useImportDialogs.getState().openImport({ profileId: id, schema: null, table: null, create: false })
      else useImportDialogs.getState().openSqlFile({ profileId: id, schema: null })
    }
    else if (key === 'open-model') useModelDialogs.getState().openOpen()
    else if (key === 'new-model') useModelDialogs.getState().openCreate()
    else if (key === 'compare') useTabs.getState().openCompare({ source: null, target: null })
    else if (key === 'lint') useTabs.getState().openLintLibrary(t('lint.lib.title'))
    else if (key === 'lint-script') useLintStart.getState().openScript()
    else if (key === 'lint-runs') useTabs.getState().openLintRuns(t('lint.runs.title'))
    else if (kind === 'sql') sendCommand(arg as EditorCommand)
    else if (key === 'settings') ui.setSettingsOpen(true)
    else if (key === 'quit') act('quit')
    else if (kind === 'side') ui.setSide(arg as SideKey)
    else if (kind === 'theme') useSettings.getState().set(THEME_KEY, arg as ThemePref)
    else if (key === 'window:on-top') act('toggle_always_on_top')
    else if (key === 'window:reset') act('reset_position')
    else if (key === 'help:check-update') act('check_update')
    else if (key === 'help:auto-check') desktop?.setAutoCheckUpdate(!info?.auto_check_update).catch(console.warn)
    else if (key === 'help:about') {
      if (desktop) act('about')
      else modal.info({ title: appName, content: <a href={RELEASES}>{RELEASES}</a> })
    }
  }

  const mac = info?.platform === 'macos'
  const menus = mac
    ? []
    : buildMenus({
        desktop: desktop !== null,
        alwaysOnTop: info?.always_on_top ?? false,
        autoCheckUpdate: info?.auto_check_update ?? true,
        theme,
        side: ui.side,
      }).map((g) => ({
        ...g,
        items: withoutHidden(
          g.items,
          (i) => i === 'divider' || !hidden?.(i.key),
          (i) => i === 'divider',
        ),
      }))

  // 只有空白处（不是菜单和按钮）才拖动窗口。下拉菜单挂在 body 下，但事件会沿 React 树冒泡到这里，要排除
  const onMouseDown = (e: MouseEvent<HTMLDivElement>) => {
    const target = e.target as HTMLElement
    if (!desktop || e.button !== 0 || !e.currentTarget.contains(target)) return
    if (target.closest('[data-no-drag]')) return
    act(e.detail === 2 ? 'toggle_maximize' : 'start_dragging')
  }

  const quickShown = useSetting(QUICKBAR_KEY) !== 'off'
  const toggleQuick = () => useSettings.getState().set(QUICKBAR_KEY, quickShown ? 'off' : null)

  return (
    <>
    <div className={`row titlebar${env}`} onMouseDown={onMouseDown} style={{ paddingLeft: titleBarInset(info?.platform) }}>
      <img src={logo} width={16} height={16} alt="" className="logo" />
      <div className="row" data-no-drag>
        {menus.map((g) => (
          <Dropdown key={g.label} trigger={['click']} menu={{ items: toAntItems(g), onClick: (e) => run(e.key) }}>
            <span className="menu-btn">{g.label}</span>
          </Dropdown>
        ))}
      </div>
      <span className="title">
        {title}
      </span>
      <span className="grow" />
      <div className="row" data-no-drag>
        <span
          className="tb-btn"
          title={t(quickShown ? 'app.titleBar.hideQuickbar' : 'app.titleBar.showQuickbar')}
          onClick={toggleQuick}
        >
          {quickShown ? <IconChevronUp size={16} /> : <IconChevronDown size={16} />}
        </span>
      </div>
      {desktop && (
        <div className="row" data-no-drag>
          <span
            className={`tb-btn${info?.always_on_top ? ' on' : ''}`}
            title={t('app.titleBar.pin')}
            onClick={() => act('toggle_always_on_top')}
          >
            <IconPin size={16} />
          </span>
          <span className="tb-btn" title={t('app.titleBar.resetWindow')} onClick={() => act('reset_position')}>
            <IconFocusCentered size={16} />
          </span>
          {!mac && (
            <>
              <span className="tb-btn" title={t('app.titleBar.minimize')} onClick={() => act('minimize')}>
                <IconMinus size={16} />
              </span>
              <span className="tb-btn" title={info?.maximized ? t('app.titleBar.restore') : t('app.titleBar.maximize')} onClick={() => act('toggle_maximize')}>
                {info?.maximized ? <IconCopy size={14} /> : <IconSquare size={14} />}
              </span>
              <span className="tb-btn close" title={t('app.titleBar.close')} onClick={() => act('close')}>
                <IconX size={16} />
              </span>
            </>
          )}
        </div>
      )}
    </div>
    {quickShown && (
      <div className="row quickbar">
        {withoutHidden(
          QUICK,
          (key) => key === null || !hidden?.(key),
          (key) => key === null,
        ).map((key, n) => {
          if (key === null) return <span key={n} className="sep" />
          const entry = menus.flatMap((g) => g.items).find((i) => i !== 'divider' && i.key === key)
          if (!entry || entry === 'divider') return null
          return (
            <span key={key} className="q" onClick={() => run(key)}>
              <MenuIcon id={key} />
              {entry.label.replace(/[…]$/, '')}
            </span>
          )
        })}
      </div>
    )}
    </>
  )
}
