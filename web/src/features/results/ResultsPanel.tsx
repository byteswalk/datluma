// 结果面板（设计稿第 2 部分）：结果集、失败的语句、消息各一个标签。每次执行后自动选中第一个结果集，
// 没有结果集时选中第一个失败的语句，再没有就选"消息"。结果集标签右侧有"导出"按钮（M1c3，执行计划的结果除外）。

import { IconAlertCircle, IconArrowAutofitWidth, IconBinaryTree, IconDownload, IconMessage, IconSparkles, IconTable } from '@tabler/icons-react'
import { Button, Segmented, Spin } from 'antd'
import { type ReactNode, useEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { errorText } from '../../shared/api'
import type { ResultSet } from '../../shared/exec'
import { useAiEnabled } from '../ai/store'
import type { TabRuntime } from '../editor/runner'
import type { Order } from '../data/sort'
import PlanTreeView from './PlanTreeView'
import ResultGrid from './ResultGrid'
import { planTree } from './planTree'
import type { ColumnComments } from './headerComment'
import { type ResultTab, messageLines, resultTabs } from './results'

export interface ResultsPanelProps {
  rt: TabRuntime
  onFetchMore(): void
  /** 数据标签的排序（见 ResultGrid）。 */
  sort?: Order
  onSort?(column: string): void
  /** 右键列头（数据标签的列筛选）。 */
  onHeaderMenu?(column: string, at: { x: number; y: number }): void
  /** 导出第 `stmt` 条语句的结果；不给时不显示导出按钮。 */
  onExport?(stmt: number): void
  /** 自己画结果集（数据标签的可编辑表格，M2a）；不给时用只读的结果表格。 */
  renderResult?(result: ResultSet, waiting: boolean): ReactNode
  /** 第 `stmt` 条语句结果的列注释，悬停列头时显示。 */
  commentsFor?(stmt: number): ColumnComments | undefined
  /** AI 修复第 `stmt` 条失败的语句；不给或未启用 AI 时不显示。 */
  onAiFix?(stmt: number): void
  /** AI 分析第 `stmt` 条语句的执行计划。 */
  onAiPlan?(stmt: number, plan: string): void
}

/** 执行计划结果集转成文字，给 AI 看。 */
export function planText(r: ResultSet): string {
  const cell = (v: unknown) => (v === null || v === undefined ? '' : typeof v === 'object' ? JSON.stringify(v) : String(v))
  const lines = r.rows.map((row) => row.map(cell).join(' | '))
  return r.columns.length > 1 ? [r.columns.map((c) => c.name).join(' | '), ...lines].join('\n') : lines.join('\n')
}

function TabIcon({ tab, explain }: { tab: ResultTab; explain: boolean }) {
  if (tab.kind === 'error') return <IconAlertCircle size={16} />
  if (tab.kind === 'messages') return <IconMessage size={16} />
  return explain ? <IconBinaryTree size={16} /> : <IconTable size={16} />
}

export default function ResultsPanel({
  rt,
  onFetchMore,
  sort,
  onSort,
  onHeaderMenu,
  onExport,
  renderResult,
  onAiFix,
  onAiPlan,
  commentsFor,
}: ResultsPanelProps) {
  const ai = useAiEnabled()
  const { t } = useTranslation()
  const { exec, explain, capped, running } = rt
  const tabs = resultTabs(exec, explain, capped)
  // null 表示自动：跟着执行进度选中第一个结果；用户点过标签后保持用户的选择，直到下一次执行
  const [selected, setSelected] = useState<string | null>(null)
  // 自动刷新时语句没变，保持选中的标签
  useEffect(() => setSelected(null), [rt.submission?.sql])
  const [fitKey, setFitKey] = useState(0)
  const first = tabs.find((x) => x.kind === 'result') ?? tabs.find((x) => x.kind === 'error') ?? tabs.at(-1)!
  const current = tabs.find((x) => x.key === selected) ?? first

  const lastStmt = exec.statements.length - 1
  // 执行计划：认得出层级时默认显示树，可以切回表格
  const [planView, setPlanView] = useState<'tree' | 'table'>('tree')
  const currentResult = current.kind === 'result' ? exec.statements[current.stmt]?.results[current.result] : undefined
  const plan = useMemo(
    () => (explain && currentResult && currentResult.complete ? planTree(currentResult) : null),
    [explain, currentResult],
  )
  const showTree = plan !== null && planView === 'tree'
  return (
    <div className="results">
      <div className="row rtabs">
        {tabs.map((tab) => (
          <span
            key={tab.key}
            className={`rtab${tab.key === current.key ? ' on' : ''}${tab.kind === 'error' ? ' bad' : ''}`}
            onClick={() => setSelected(tab.key)}
          >
            <TabIcon tab={tab} explain={explain} />
            {tab.label}
            {tab.kind === 'result' && (
              <span className="muted">
                {t(tab.capped ? 'results.tab.rowsCapped' : 'results.tab.rows', { count: tab.rows })}
              </span>
            )}
          </span>
        ))}
        <span className="grow" />
        {running && <Spin size="small" style={{ marginRight: 8 }} />}
        {plan && (
          <Segmented
            size="small"
            value={planView}
            onChange={(v) => setPlanView(v as 'tree' | 'table')}
            options={[
              { value: 'tree', label: t('results.plan.tree') },
              { value: 'table', label: t('results.plan.table') },
            ]}
            style={{ marginRight: 8 }}
          />
        )}
        {current.kind === 'result' && !renderResult && !showTree && (
          <Button
            type="text"
            size="small"
            icon={<IconArrowAutofitWidth size={16} />}
            onClick={() => setFitKey((k) => k + 1)}
            style={{ marginRight: 4 }}
          >
            {t('results.fitColumns')}
          </Button>
        )}
        {ai && onAiFix && current.kind === 'error' && !running && (
          <Button
            type="text"
            size="small"
            icon={<IconSparkles size={16} />}
            onClick={() => onAiFix(current.stmt)}
            style={{ marginRight: 4 }}
          >
            {t('results.ai.fix')}
          </Button>
        )}
        {ai && onAiPlan && current.kind === 'result' && explain && !running && (
          <Button
            type="text"
            size="small"
            icon={<IconSparkles size={16} />}
            onClick={() => onAiPlan(current.stmt, planText(exec.statements[current.stmt].results[current.result]))}
            style={{ marginRight: 4 }}
          >
            {t('results.ai.plan')}
          </Button>
        )}
        {onExport && current.kind === 'result' && !explain && (
          <Button
            type="text"
            size="small"
            icon={<IconDownload size={16} />}
            onClick={() => onExport(current.stmt)}
            style={{ marginRight: 4 }}
          >
            {t('results.export.button')}
          </Button>
        )}
      </div>
      <div className="results-body">
        {current.kind === 'result' &&
          renderResult?.(
            exec.statements[current.stmt].results[current.result],
            exec.waitingForMore && current.stmt === lastStmt,
          )}
        {showTree && <PlanTreeView plan={plan} />}
        {current.kind === 'result' && !renderResult && !showTree && (
          <ResultGrid
            key={current.key}
            result={exec.statements[current.stmt].results[current.result]}
            waiting={exec.waitingForMore && current.stmt === lastStmt}
            onFetchMore={onFetchMore}
            sort={sort}
            onSort={onSort}
            fitKey={fitKey}
            comments={explain ? undefined : commentsFor?.(current.stmt)}
            onHeaderMenu={onHeaderMenu}
          />
        )}
        {current.kind === 'error' && (
          <div className="result-error">
            <div className="err">{errorText(exec.statements[current.stmt].error!)}</div>
            <pre>{rt.source.slice(exec.statements[current.stmt].start, exec.statements[current.stmt].end)}</pre>
          </div>
        )}
        {current.kind === 'messages' && (
          <div className="messages">
            {rt.error && <div className="err">{rt.error}</div>}
            {messageLines(exec, capped, rt.declined).map((m, i) => (
              <div key={i} className={m.level === 'error' ? 'err' : m.level === 'warn' ? 'warn' : undefined}>
                {m.text}
              </div>
            ))}
          </div>
        )}
      </div>
    </div>
  )
}
