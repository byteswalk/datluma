// 一个查询标签页的内容：工具栏、提示条、编辑器和结果面板（可拖动分隔线，位置存进设置）、确认框。
// 处理编辑器命令：执行当前语句（有选中时执行选中部分）、执行全部、停止、格式化、执行计划。

import { useQueryClient } from '@tanstack/react-query'
import { Alert, App, Button } from 'antd'
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Group, Panel, Separator, useDefaultLayout } from 'react-resizable-panels'

import { useApi } from '../../app/context'
import { type AiAskResponse, type Profile, errorText } from '../../shared/api'
import { useHost } from '../../shared/host'
import { hasCatalogs } from '../../shared/schemaOptions'
import { layoutStorage } from '../../shared/settings'
import { AiSqlContext } from '../ai/context'
import { useAiDialog } from '../ai/store'
import ResultsPanel from '../results/ResultsPanel'
import { useExportDialog } from '../export/dialog'
import { useFavoriteDialog } from '../favorites/dialog'
import { scriptDialect, useLintStart } from '../lint/dialog'
import { sqlDialect } from '../sql/dialects'
import { defaultSchema, metaKey, metaReader } from '../sql/metadata'
import { sqlClient } from '../sql/service'
import { useSyntax } from '../sql/syntax'
import ConfirmDialog from './ConfirmDialog'
import Toolbar from './Toolbar'
import { onCommand, onInsert, sendInsert } from './commands'
import { editorLanguage, formatSql } from './dialect'
import { errorMarks } from './markers'
import { type ExecOptions } from '../../shared/exec'
import { runnerFor, useTabRuntime } from './runner'
import { bindVars, findVars, maskVars, varNames } from './sqlVars'
import VarsDialog, { type VarsRequest } from './VarsDialog'
import { monaco } from './monaco'
import SqlEditor, { type MonacoEditor } from './SqlEditor'
import { type QueryTab, takeRun, useTabs } from './tabs'
import { watermarkImage } from '../../shared/watermark'
import type { ColumnComments } from '../results/headerComment'
import { statementComments } from '../results/statementComments'

/** 会改变对象结构的语句（按首个关键字）。 */
const DDL = new Set(['CREATE', 'ALTER', 'DROP', 'RENAME', 'TRUNCATE', 'COMMENT'])

/** 自动刷新只重跑这些语句。 */
const REFRESHABLE = new Set(['SELECT', 'WITH', 'SHOW'])

export default function QueryView({ tab, profiles }: { tab: QueryTab; profiles: Profile[] }) {
  const api = useApi()
  const qc = useQueryClient()
  const { t } = useTranslation()
  const { message, modal } = App.useApp()
  const runner = runnerFor(api, tab.id)
  const rt = useTabRuntime(tab.id)
  const profile = profiles.find((p) => p.id === tab.profileId)
  const editor = useRef<MonacoEditor | null>(null)
  const layout = useDefaultLayout({ id: 'query', storage: layoutStorage })
  // AI 用的当前位置：SQL Server 为会话的库和默认架构，其他为会话的 schema
  const aiCatalog = profile && hasCatalogs(profile.driver) ? (rt.session?.schema ?? profile.database ?? undefined) : undefined
  const aiSchema = profile
    ? hasCatalogs(profile.driver)
      ? defaultSchema(profile.driver, profile.user, profile.database)
      : (rt.session?.schema ?? defaultSchema(profile.driver, profile.user, profile.database))
    : undefined
  const aiScope = useMemo(() => ({ catalog: aiCatalog, schema: aiSchema ?? undefined }), [aiCatalog, aiSchema])
  // SQL 变量：执行前弹框填值
  const [varsReq, setVarsReq] = useState<VarsRequest | null>(null)
  const backslash = profile?.driver === 'mysql'
  const askVars = useCallback(
    (names: string[]) =>
      new Promise<Record<string, string> | null>((resolve) =>
        setVarsReq({
          names,
          resolve: (v) => {
            setVarsReq(null)
            resolve(v)
          },
        }),
      ),
    [],
  )
  /** 执行一段 SQL；里面有变量时先问值。 */
  const runPart = useCallback(
    async (sql: string, base: number, opts: ExecOptions, source: string) => {
      const names = varNames(findVars(sql, backslash))
      if (!names.length) return runner.run(sql, base, opts, source)
      const values = await askVars(names)
      if (values) await runner.run(sql, base, opts, source, { values, backslash })
    },
    [runner, askVars, backslash],
  )
  /** 有变量时把一段原文换成提交的样子（确认框、导出用）。 */
  const boundText = (text: string) => {
    const v = rt.submission?.vars
    return v ? bindVars(text, v.values, v.backslash).sql : text
  }
  const onReady = useCallback((e: MonacoEditor | null) => {
    editor.current = e
  }, [])

  useEffect(
    () =>
      onCommand((cmd) => {
        const ed = editor.current
        const model = ed?.getModel()
        if (!ed || !model) return
        const sel = ed.getSelection()
        const selected = sel && !sel.isEmpty() ? sel : null
        const part = () =>
          selected
            ? { sql: model.getValueInRange(selected), base: model.getOffsetAt(selected.getStartPosition()) }
            : null
        const cursor = model.getOffsetAt(ed.getPosition() ?? { lineNumber: 1, column: 1 })
        const variant = rt.session?.variant ?? profile?.variant ?? null
        /** 选中的部分，没有选中时为光标所在的语句（解析器不可用时为全文）。 */
        const statementText = async (sel: typeof selected, at: number, v: typeof variant) => {
          if (sel) return model.getValueInRange(sel).trim()
          const all = model.getValue()
          const r = profile
            ? await sqlClient.statementAt(sqlDialect(profile.driver, v, rt.session?.compat).dialect, all, at)
            : null
          return (r?.ok && r.value ? all.slice(r.value.start, r.value.end) : all).trim()
        }
        switch (cmd) {
          case 'run-current':
          case 'explain': {
            const explain = cmd === 'explain'
            const p = part()
            const all = model.getValue()
            if (p) void runPart(p.sql, p.base, { explain }, all)
            else if (!findVars(all, backslash).length || !profile) void runner.run(all, 0, { cursor, explain })
            else {
              // 有变量：只问光标所在那条语句里的
              void sqlClient
                .statementAt(sqlDialect(profile.driver, variant, rt.session?.compat).dialect, maskVars(all, backslash), cursor)
                .then((r) =>
                  r?.ok && r.value
                    ? runPart(all.slice(r.value.start, r.value.end), r.value.start, { explain }, all)
                    : runPart(all, 0, { cursor, explain }, all),
                )
            }
            break
          }
          case 'run-all': {
            const p = part() ?? { sql: model.getValue(), base: 0 }
            void runPart(p.sql, p.base, {}, model.getValue())
            break
          }
          case 'cancel':
            runner.cancel()
            break
          case 'ai-generate':
          case 'ai-explain':
          case 'ai-optimize': {
            if (!profile) return
            const scope = { profile_id: profile.id, catalog: aiScope.catalog, schema: aiScope.schema }
            const insert = { label: t('ai.dialog.insert'), needsSql: true, run: (r: AiAskResponse) => sendInsert(r.sql!) }
            if (cmd === 'ai-generate') {
              useAiDialog.getState().open({
                title: t('ai.task.generate'),
                req: { task: 'generate', ...scope },
                askInstruction: true,
                actions: [insert],
              })
              return
            }
            void statementText(selected, cursor, variant).then((sql) => {
              if (!sql) return void message.info(t('ai.dialog.noStatement'))
              const explain = cmd === 'ai-explain'
              useAiDialog.getState().open({
                title: t(explain ? 'ai.task.explain' : 'ai.task.optimize'),
                req: { task: explain ? 'explain' : 'optimize', ...scope, sql },
                actions: explain ? [] : [insert],
              })
            })
            break
          }
          case 'lint': {
            // 选中的部分，没有选中时为全文；为空时对话框里再粘贴
            const text = (part()?.sql ?? model.getValue()).trim()
            useLintStart.getState().openScript({ dialect: scriptDialect(variant, profile?.driver), name: tab.title, text })
            break
          }
          case 'favorite': {
            // 收藏选中的部分，没有选中时收藏光标所在的语句（解析器不可用时收藏全文）
            void statementText(selected, cursor, variant).then((sql) => {
              if (!sql) message.info(t('app.favorites.nothing'))
              else useFavoriteDialog.getState().open({ mode: 'create', kind: 'item', sql, driver: profile?.driver, variant })
            })
            break
          }
          case 'first-problem': {
            const first = useSyntax.getState().tabs[tab.id]?.first
            if (first) {
              const pos = { lineNumber: first.line, column: first.column }
              ed.setPosition(pos)
              ed.revealPositionInCenter(pos)
              ed.focus()
            }
            break
          }
          case 'format': {
            if (!profile) return
            const range = selected ?? model.getFullModelRange()
            try {
              const text = formatSql(model.getValueInRange(range), profile.driver, rt.session?.variant)
              ed.executeEdits('format', [{ range, text }])
            } catch (e) {
              message.error(t('editor.query.formatFailed', { message: e instanceof Error ? e.message : String(e) }))
            }
            break
          }
        }
      }),
    [runner, runPart, backslash, profile, rt.session?.variant, rt.session?.compat, message, t, tab.id, tab.title, aiScope],
  )

  // 运维查询打开的标签：打开后立即执行全文
  useEffect(() => {
    if (takeRun(tab.id)) void runner.run(tab.sql, 0)
  }, [tab.id]) // 只在标签第一次显示时检查

  // 协议层面的错误（如上一段还没执行完）用全局提示（M1 设计文档第 5 节），同时记在"消息"里
  const protocolError = rt.exec.protocolError
  useEffect(() => {
    if (protocolError) message.error(errorText(protocolError))
  }, [protocolError, message])

  const marks = useMemo(() => errorMarks(rt.exec, rt.source), [rt.exec, rt.source])

  // 历史、收藏侧栏插入 SQL
  useEffect(
    () =>
      onInsert((sql) => {
        const ed = editor.current
        const sel = ed?.getSelection()
        const model = ed?.getModel()
        if (!ed || !sel || !model) return
        // 光标前、后已有内容时各另起一行，不和原有的 SQL 连在一起
        const before = model.getLineContent(sel.startLineNumber).slice(0, sel.startColumn - 1)
        const after = model.getLineContent(sel.endLineNumber).slice(sel.endColumn - 1)
        const text = `${before.trim() ? '\n' : ''}${sql}${after.trim() ? '\n' : ''}`
        ed.executeEdits('insert', [{ range: sel, text, forceMoveMarkers: true }])
        ed.focus()
      }),
    [],
  )

  // 结果单元格里的 SQL（如慢 SQL 列表）交给 AI 优化
  const aiOptimize = useMemo(
    () =>
      profile
        ? (sql: string) =>
            useAiDialog.getState().open({
              title: t('ai.task.optimize'),
              req: { task: 'optimize', profile_id: profile.id, ...aiScope, sql },
              actions: [{ label: t('ai.dialog.insert'), needsSql: true, run: (r) => sendInsert(r.sql!) }],
            })
        : null,
    [profile, aiScope, t],
  )

  /** 把编辑器里原来那条语句换成修好的；编辑器内容已变、找不到原文时插入到光标处。 */
  const replaceStatement = (original: string, start: number, fixed: string) => {
    const ed = editor.current
    const model = ed?.getModel()
    if (!ed || !model) return
    const all = model.getValue()
    const at = all.slice(start, start + original.length) === original ? start : all.indexOf(original)
    if (at < 0) return sendInsert(fixed)
    const s = model.getPositionAt(at)
    const e = model.getPositionAt(at + original.length)
    ed.executeEdits('ai-fix', [{ range: new monaco.Range(s.lineNumber, s.column, e.lineNumber, e.column), text: fixed }])
    ed.focus()
  }

  // 执行结束：刷新历史侧栏（服务端在后台写入历史，稍等片刻）；
  // 执行成功的语句中有 DDL 时，补全用的元数据（连同后端的元数据缓存）失效，新建的表马上能补全
  const refreshed = useRef<unknown>(null)
  useEffect(() => {
    if (rt.running || !profile || refreshed.current === rt.exec) return
    refreshed.current = rt.exec
    if (rt.exec.statements.length) setTimeout(() => void qc.invalidateQueries({ queryKey: ['history'] }), 300)
    if (!rt.exec.statements.some((s) => !s.error && DDL.has(s.keyword))) return
    void api
      .refresh(profile.id, null)
      .catch(() => {})
      .then(() => qc.invalidateQueries({ queryKey: metaKey(profile.id) }))
  }, [rt.running, rt.exec, profile, api, qc])
  // SQL Server：会话的当前 schema 是库，补全在这个库的架构中查找
  const catalog = profile && hasCatalogs(profile.driver) ? (rt.session?.schema ?? profile.database) : null
  const meta = useMemo(
    () => (profile ? metaReader(qc, api, profile.id, profile.driver, catalog) : null),
    [qc, api, profile?.id, profile?.driver, catalog],
  )
  const sql = useMemo(
    () =>
      profile && meta
        ? {
            driver: profile.driver,
            variant: rt.session?.variant ?? profile.variant,
            compat: rt.session?.compat,
            schema:
              hasCatalogs(profile.driver)
                ? defaultSchema(profile.driver, profile.user, profile.database)
                : (rt.session?.schema ?? defaultSchema(profile.driver, profile.user, profile.database)),
            meta,
          }
        : null,
    [profile, meta, rt.session?.variant, rt.session?.compat, rt.session?.schema],
  )
  // 结果的列注释（悬停列头显示）：每条有结果集的语句各查一次，结果到达后在后台算，不影响执行
  const [comments, setComments] = useState<Map<number, ColumnComments>>(new Map())
  const withResults = rt.exec.statements.map((s, i) => (s.results.length > 0 ? i : -1)).filter((i) => i >= 0)
  const commentKey = `${rt.source.length}:${withResults.join(',')}`
  // 补全的元数据最多等 1.5 秒、超时当作空；注释不急，多等一会儿（刚建的表、刚刷新的缓存第一次取会慢）
  const slowMeta = useMemo(
    () => (profile ? metaReader(qc, api, profile.id, profile.driver, catalog, 10_000) : null),
    [qc, api, profile?.id, profile?.driver, catalog],
  )
  useEffect(() => {
    if (!sql || !slowMeta || withResults.length === 0) return
    let live = true
    const statements = rt.exec.statements
    const ctx = { ...sql, meta: slowMeta }
    void Promise.all(
      withResults.map(async (i) => [i, await statementComments(rt.source.slice(statements[i].start, statements[i].end), ctx)] as const),
    ).then((entries) => {
      if (live) setComments(new Map(entries))
    })
    return () => {
      live = false
    }
    // 只在执行的语句或出结果的语句变化时重算；连接上下文换了（换连接、换 schema）也重算
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [commentKey, sql, slowMeta])
  const confirm = !rt.running && !rt.declined ? rt.exec.confirm : null
  const sub = rt.submission

  // 要走工单的语句：连同后面没执行的一起交给宿主，同一次执行只问一次
  const { onTicket } = useHost()
  const blocked = rt.running ? undefined : rt.exec.statements.find((s) => s.error?.kind === 'ticket_required')
  const asked = useRef<unknown>(null)
  useEffect(() => {
    if (!blocked?.error || !sub || !onTicket || !profile || asked.current === blocked) return
    asked.current = blocked
    const from = blocked.start - sub.base
    onTicket({
      kind: 'sql',
      profileId: profile.id,
      schema: rt.session?.schema ?? null,
      sql: sub.opts.cursor === undefined ? sub.sql.slice(from) : sub.sql.slice(from, blocked.end - sub.base),
      reason: errorText(blocked.error),
    })
  }, [blocked, sub, onTicket, profile, rt.session?.schema])

  // 自动刷新：上一轮结束后隔 refresh 秒重跑同样的语句。只重跑查询，出错或有写操作时关掉
  const [refresh, setRefresh] = useState(0)
  const changeRefresh = (seconds: number) => {
    if (seconds && !refresh && profile?.environment === 'prod') {
      modal.confirm({
        title: t('editor.refresh.prodTitle'),
        content: t('editor.refresh.prodContent', { seconds }),
        onOk: () => setRefresh(seconds),
      })
    } else setRefresh(seconds)
  }
  const idle = !rt.running || rt.exec.waitingForMore
  useEffect(() => {
    if (!refresh || !idle || !sub) return
    if (!rt.exec.statements.every((s) => !s.error && REFRESHABLE.has(s.keyword))) {
      setRefresh(0)
      message.warning(t('editor.refresh.stopped'))
      return
    }
    const timer = setTimeout(() => {
      void runner.stop().then(() => runner.run(sub.sql, sub.base, sub.opts, rt.source, sub.vars))
    }, refresh * 1000)
    return () => clearTimeout(timer)
  }, [refresh, idle, sub, rt.exec, rt.source, runner, message, t])

  return (
    <div className="query">
      <Toolbar tab={tab} rt={rt} runner={runner} profiles={profiles} refresh={refresh} onRefreshChange={changeRefresh} />
      {!profile && <Alert type="error" banner title={t('editor.query.profileDeleted')} />}
      {rt.session?.broken && (
        <Alert
          type="warning"
          banner
          title={t('editor.query.disconnected')}
          action={
            <Button size="small" onClick={() => runner.reconnect().catch((e: Error) => message.error(e.message))}>
              {t('editor.query.reconnect')}
            </Button>
          }
        />
      )}
      <Group orientation="vertical" className="grow" {...layout}>
        <Panel id="editor" minSize={80}>
          <div className="editor-wrap">
            <SqlEditor
              path={tab.id}
              language={profile ? editorLanguage(profile.driver, rt.session?.compat) : 'sql'}
              defaultValue={tab.sql}
              marks={marks}
              sql={sql}
              onChange={(v) => useTabs.getState().setSql(tab.id, v)}
              onReady={onReady}
            />
            {/* 生产连接：编辑区始终铺满斜向的淡色水印，写着连的是哪个库 */}
            {profile?.environment === 'prod' && (
              <div
                className="prod-watermark"
                style={{ backgroundImage: watermarkImage(t('editor.query.prodWatermark'), profile.name) }}
              />
            )}
          </div>
        </Panel>
        <Separator className="splitter-h" />
        <Panel id="results" defaultSize="40%" minSize={60}>
          <AiSqlContext.Provider value={aiOptimize}>
          <ResultsPanel
            rt={rt}
            onFetchMore={() => runner.fetchMore()}
            commentsFor={(i) => comments.get(i)}
            onExport={(i) => {
              // 导出这条语句的原文（取自执行时的全文）
              const s = rt.exec.statements[i]
              // 结果已取完且一行都没有：导出只会得到空文件
              if (s.results.length > 0 && s.results.every((r) => r.complete && r.rows.length === 0)) {
                return void message.info(t('editor.query.exportEmpty'))
              }
              useExportDialog.getState().open({
                profileId: tab.profileId,
                source: { sql: boundText(rt.source.slice(s.start, s.end)) },
                baseName: 'export',
                inTransaction: !!rt.session?.in_transaction,
              })
            }}
            onAiFix={(i) => {
              if (!profile) return
              const st = rt.exec.statements[i]
              const sql = rt.source.slice(st.start, st.end)
              useAiDialog.getState().open({
                title: t('ai.task.fix'),
                req: { task: 'fix', profile_id: profile.id, ...aiScope, sql, error: errorText(st.error!) },
                actions: [{ label: t('ai.dialog.replace'), needsSql: true, run: (r) => replaceStatement(sql, st.start, r.sql!) }],
              })
            }}
            onAiPlan={(i, plan) => {
              if (!profile) return
              const st = rt.exec.statements[i]
              useAiDialog.getState().open({
                title: t('ai.task.optimize'),
                req: { task: 'optimize', profile_id: profile.id, ...aiScope, sql: rt.source.slice(st.start, st.end), plan },
                actions: [{ label: t('ai.dialog.insert'), needsSql: true, run: (r) => sendInsert(r.sql!) }],
              })
            }}
          />
          </AiSqlContext.Provider>
        </Panel>
      </Group>
      <ConfirmDialog
        open={confirm !== null}
        sql={confirm && sub ? boundText(sub.sql.slice(confirm.start - sub.base, confirm.end - sub.base)) : ''}
        reason={confirm?.reason ?? ''}
        onConfirm={() => void runner.confirm()}
        onCancel={() => runner.dismissConfirm()}
      />
      <VarsDialog request={varsReq} />
    </div>
  )
}
