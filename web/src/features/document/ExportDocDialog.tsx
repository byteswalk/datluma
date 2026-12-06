// 导出文档对话框（M4c 设计文档 3.2 节）：文档种类、格式、范围、文档信息、模板；开始前检查，
// 设计文档先在屏幕外画 ER 图并上传，再开始后台任务，由右下角的通知跟踪。

import { useQuery } from '@tanstack/react-query'
import { App, Button, Checkbox, Form, Input, Modal, Progress, Radio, Segmented, Select, Space, Tabs } from 'antd'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { type AiTableComments, DEFAULT_DIAGRAM, type DocChapterSpec, type DocFormat, type DocSpecText, type DocumentProblem, errorText, schemaLabel } from '../../shared/api'
import { useSetting, useSettings } from '../../shared/settings'
import { desktop } from '../../shared/shell'
import { useAiEnabled } from '../ai/store'
import { withVault } from '../connections/vault'
import { LARGE } from '../er/limits'
import { parseEdits, resolveTopics, topicsKey } from '../er/topics'
import { useDocExport } from './dialog'
import {
  type DocOptions,
  type DocTarget,
  buildRequest,
  extensionOf,
  fileName,
  fixFormat,
  formatsFor,
  isAppendix,
  isDesign,
  loadOptions,
  optionsKey,
} from './options'
import type { DiagramJob } from './render'
import SpecEditor from './SpecEditor'

/** AI 补注释每次问几张表（服务端上限）。 */
const AI_BATCH = 10
import { useDocTracker } from './track'

const SEP = '\u0000'

function Dialog({ target }: { target: DocTarget }) {
  const api = useApi()
  const { t } = useTranslation()
  const { message } = App.useApp()
  const close = useDocExport((s) => s.close)
  const track = useDocTracker()
  const key = optionsKey(target)
  const [o, setO] = useState<DocOptions>(() => {
    const loaded = loadOptions(useSettings.getState().values[key], target)
    // 从 ER 图打开：设计文档
    return target.kind === 'model' && target.diagram ? { ...loaded, kind: 'design', format: fixFormat('design', loaded.format) } : loaded
  })
  const set = (p: Partial<DocOptions>) => setO((cur) => ({ ...cur, ...p }))
  const isModel = target.kind === 'model'
  const [schemas, setSchemas] = useState<string[]>(
    target.kind === 'model' ? (target.schema ? [target.schema] : target.schemas) : [target.schema],
  )
  const single = schemas.length === 1 ? schemas[0] : null
  const [tables, setTables] = useState<string[]>([])
  const [diagrams, setDiagrams] = useState<string[]>(
    target.kind === 'model' && target.diagram && target.diagram !== DEFAULT_DIAGRAM && target.schema
      ? [`${target.schema}${SEP}${target.diagram}`]
      : [],
  )
  const [problems, setProblems] = useState<DocumentProblem[]>([])
  const [busy, setBusy] = useState(false)
  const [drawing, setDrawing] = useState<{ done: number; total: number } | null>(null)
  // AI 推断空着的注释（只写进文档，不改库），每次打开默认不勾
  const ai = useAiEnabled() && target.kind === 'database'
  const [aiComments, setAiComments] = useState(false)
  const [inferring, setInferring] = useState<{ done: number; total: number } | null>(null)
  const stop = useRef(false)

  useEffect(() => setTables([]), [single])

  // 设计说明书：读来源保存的章节文字和修订记录，导出时连同请求一起保存
  const [spec, setSpec] = useState<DocSpecText | null>(null)
  const specQ = useQuery({
    queryKey: ['doc-spec', target.kind === 'model' ? target.model : `${target.profile} ${target.schema}`],
    queryFn: () =>
      api
        .documentSpec(buildRequest(target, o, schemas, [], [], null).source)
        .catch((): DocSpecText => ({ sections: {}, revisions: [] })),
    enabled: o.kind === 'spec',
    // 每次打开都读最新的（上次导出时刚保存过）
    gcTime: 0,
    staleTime: 0,
  })
  useEffect(() => {
    if (specQ.data && !spec) setSpec(specQ.data)
  }, [specQ.data, spec])

  const tablesQ = useQuery({
    queryKey: ['doc-tables', target.kind === 'model' ? target.model : target.profile, single],
    queryFn: async () =>
      target.kind === 'model'
        ? (await api.modelTables(target.model)).filter((e) => e.schema === single && !e.error).map((e) => e.name)
        : (await withVault(api, () => api.objects(target.profile, target.schema, 'tables'))).map((x) => x.name),
    enabled: !!single,
  })
  const diagramsQ = useQuery({
    queryKey: ['model-diagrams', target.kind === 'model' ? target.model : null, 'doc', schemas.join(SEP)],
    queryFn: async () => {
      if (target.kind !== 'model') return []
      const lists = await Promise.all(schemas.map((s) => api.diagrams(target.model, s)))
      return lists.flat().filter((d) => d.name !== DEFAULT_DIAGRAM)
    },
    enabled: isModel && isDesign(o.kind),
  })
  const diagramOptions = useMemo(
    () => (diagramsQ.data ?? []).map((d) => ({ value: `${d.schema}${SEP}${d.name}`, label: `${d.schema} / ${d.name}` })),
    [diagramsQ.data],
  )

  const problem = (field: DocumentProblem['field']) => problems.find((p) => p.field === field)
  const status = (field: DocumentProblem['field']) => {
    const p = problem(field)
    return p ? { validateStatus: 'error' as const, help: errorText(p.error) } : {}
  }

  const cnNames = useSetting(CN_NAMES_KEY) === 'on'

  /** 按业务主题分章：每个 schema 的默认图按 ER 图的业务主题拆开，每个主题一章、一张图（自动布局）。 */
  const chapterPlan = (list: DiagramJob[]): { jobs: DiagramJob[]; chapters: DocChapterSpec[] } => {
    const defaults = list.filter((j) => j.name === DEFAULT_DIAGRAM)
    const scope = target.kind === 'database' ? target.profile : target.path
    const out: DiagramJob[] = []
    const chapters: DocChapterSpec[] = []
    for (const j of defaults) {
      const edits = parseEdits(useSettings.getState().values[topicsKey(`${scope} ${j.schema}`)])
      resolveTopics(j.tables, edits, t('er.groups.other')).forEach((topic, i) => {
        if (!topic.tables.length) return
        const name = `topic-${i + 1}`
        const title = defaults.length > 1 ? `${j.title} / ${topic.name}` : topic.name
        const subset = j.tables.filter((x) => topic.tables.includes(x.table.name))
        const large = subset.length > LARGE
        out.push({ ...j, name, title, description: null, tables: subset, display: large ? 'names' : 'columns', positions: {}, namesOnly: large })
        chapters.push({ title, schema: j.schema, tables: topic.tables, diagram: name })
      })
    }
    return { jobs: out, chapters }
  }

  /** 设计文档要画的图：每个 schema 的默认图，加选中的主题图。 */
  const jobs = async (): Promise<DiagramJob[]> => {
    if (target.kind === 'database') {
      const list = await withVault(api, () => api.schemaTables(target.profile, target.schema))
      const picked = tables.length ? list.filter((x) => tables.includes(x.name)) : list
      const large = picked.length > LARGE
      // 本机保存的库图（布局、显示方式）和本机逻辑外键；审计版等没有时照旧自动布局
      const local = await api.erLocal(target.profile, target.schema).catch(() => null)
      const saved = local?.diagram ?? null
      return [
        {
          schema: target.schema,
          name: DEFAULT_DIAGRAM,
          title: schemaLabel(target.schema),
          description: null,
          tables: picked.map((table) => ({ table, logical_keys: local?.keys[table.name] ?? [] })),
          display: saved ? saved.display : large ? 'names' : 'columns',
          positions: saved?.positions ?? {},
          namesOnly: !saved && large,
          cnNames,
        },
      ]
    }
    const out: DiagramJob[] = []
    for (const schema of schemas) {
      const all = await api.diagram(target.model, schema, DEFAULT_DIAGRAM)
      const names = [DEFAULT_DIAGRAM, ...diagrams.filter((d) => d.startsWith(`${schema}${SEP}`)).map((d) => d.split(SEP)[1])]
      for (const name of names) {
        const v = name === DEFAULT_DIAGRAM ? all : await api.diagram(target.model, schema, name)
        const list = v.diagram.tables
        const pickedTables = name === DEFAULT_DIAGRAM && single && tables.length ? tables : null
        const desc = v.diagram.description
        out.push({
          schema,
          name,
          title: name === DEFAULT_DIAGRAM ? schema : name,
          description: typeof desc === 'string' ? desc : null,
          tables: all.tables.filter(
            (x) =>
              !x.error &&
              (list === 'all' || list.includes(x.table.name)) &&
              (!pickedTables || pickedTables.includes(x.table.name)),
          ),
          display: v.diagram.display,
          positions: v.diagram.positions ?? {},
          namesOnly: false,
          cnNames,
        })
      }
    }
    return out
  }

  const submit = async () => {
    if (isModel && !schemas.length) return
    setBusy(true)
    setProblems([])
    stop.current = false
    try {
      useSettings.getState().set(key, JSON.stringify(o))
      const draft = buildRequest(target, o, schemas, tables, [], null)
      const found = await api.checkDocument(draft)
      if (found.length) {
        setProblems(found)
        return
      }
      let output: string | null = null
      if (desktop) {
        const ext = extensionOf(o.format)
        output = await desktop.saveDialog(fileName(o.title || draft.info.title, o.format), [
          { name: o.format.toUpperCase(), extensions: [ext] },
        ])
        if (!output) return
      }
      let images: Awaited<ReturnType<typeof import('./render').renderDiagrams>> = []
      let chapters: DocChapterSpec[] | null = null
      if (isDesign(o.kind)) {
        let list = await jobs()
        if (o.byTopic) {
          const plan = chapterPlan(list)
          list = plan.jobs
          chapters = plan.chapters
        }
        setDrawing({ done: 0, total: list.length })
        const { renderDiagrams } = await import('./render')
        images = await renderDiagrams(
          api,
          list,
          (count) => t('er.columns', { count }),
          (done, total) => setDrawing({ done, total }),
          () => stop.current,
        )
        if (!images) return
      }
      let ai_comments: AiTableComments[] = []
      if (ai && aiComments && target.kind === 'database') {
        const names = tables.length ? tables : (tablesQ.data ?? [])
        setInferring({ done: 0, total: names.length })
        for (let i = 0; i < names.length; i += AI_BATCH) {
          if (stop.current) return
          const r = await api.aiAsk({
            task: 'comments',
            profile_id: target.profile,
            schema: target.schema,
            tables: names.slice(i, i + AI_BATCH),
          })
          ai_comments = ai_comments.concat(r.comments ?? [])
          setInferring({ done: Math.min(names.length, i + AI_BATCH), total: names.length })
        }
      }
      const specText = o.kind === 'spec' ? (spec ?? { sections: {}, revisions: [] }) : null
      const id = await api.startDocument({ ...buildRequest(target, o, schemas, tables, images, output), ai_comments, chapters, spec: specText })
      close()
      void track(id, o.title.trim() || draft.info.title || t('document.title'), output)
    } catch (e) {
      message.error((e as Error).message)
    } finally {
      setBusy(false)
      setDrawing(null)
      setInferring(null)
    }
  }

  const pickFile = async (field: 'template' | 'reference') => {
    if (!desktop) return
    const ext = field === 'reference' ? ['docx'] : [extensionOf(o.format)]
    const path = await desktop.openDialog([{ name: ext[0].toUpperCase(), extensions: ext }])
    if (path) set({ [field]: path })
  }

  const saveBuiltin = async () => {
    if (!desktop || (o.format !== 'html' && o.format !== 'markdown')) return
    const ext = extensionOf(o.format)
    const path = await desktop.saveDialog(`datluma-template.${ext}`, [{ name: ext.toUpperCase(), extensions: [ext] }])
    if (!path) return
    try {
      await api.exportDocTemplate(o.format, path)
      set({ template: path })
      message.success(t('document.templateSaved'))
    } catch (e) {
      message.error((e as Error).message)
    }
  }

  const textFormat = o.format === 'html' || o.format === 'markdown'
  const appendix = isAppendix(o)
  const formatLabel: Record<DocFormat, string> = { docx: 'Word (docx)', html: 'HTML', markdown: 'Markdown', xlsx: 'Excel (xlsx)' }

  return (
    <Modal
      open
      width={620}
      title={t('document.title')}
      onCancel={() => {
        stop.current = true
        if (!busy) close()
      }}
      footer={
        inferring ? (
          <div className="row" style={{ gap: 12 }}>
            <span className="grow" style={{ textAlign: 'left' }}>
              {t('document.inferring', { done: inferring.done, total: inferring.total })}
              <Progress percent={Math.round((inferring.done / Math.max(1, inferring.total)) * 100)} size="small" />
            </span>
            <Button onClick={() => (stop.current = true)}>{t('document.cancel')}</Button>
          </div>
        ) : drawing ? (
          <div className="row" style={{ gap: 12 }}>
            <span className="grow" style={{ textAlign: 'left' }}>
              {t('document.drawing', { done: drawing.done, total: drawing.total })}
              <Progress percent={Math.round((drawing.done / Math.max(1, drawing.total)) * 100)} size="small" />
            </span>
            <Button onClick={() => (stop.current = true)}>{t('document.cancel')}</Button>
          </div>
        ) : (
          <Space>
            <Button onClick={close}>{t('document.cancel')}</Button>
            <Button type="primary" loading={busy} disabled={isModel && !schemas.length} onClick={() => void submit()}>
              {t('document.export')}
            </Button>
          </Space>
        )
      }
    >
      {(() => {
      const form = (
      <Form layout="horizontal" labelCol={{ flex: '96px' }} colon={false} disabled={busy}>
        <Form.Item label={t('document.kind')}>
          <Segmented
            value={o.kind}
            options={[
              { value: 'dictionary', label: t('document.dictionary') },
              { value: 'design', label: t('document.design') },
              { value: 'spec', label: t('document.spec') },
            ]}
            onChange={(v) => set({ kind: v as DocOptions['kind'], format: fixFormat(v as DocOptions['kind'], o.format) })}
          />
        </Form.Item>
        <Form.Item label={t('document.format')} {...status('format')}>
          <Radio.Group
            optionType="button"
            value={o.format}
            options={formatsFor(o.kind).map((f) => ({ value: f, label: formatLabel[f] }))}
            onChange={(e) => set({ format: e.target.value as DocFormat })}
          />
        </Form.Item>
        {isDesign(o.kind) && (
          <Form.Item label={t('document.organize')} extra={o.byTopic ? t('document.byTopicHint') : undefined}>
            <Segmented
              value={o.byTopic ? 'topic' : 'schema'}
              options={[
                { value: 'schema', label: t('document.bySchema') },
                { value: 'topic', label: t('document.byTopic') },
              ]}
              onChange={(v) => set({ byTopic: v === 'topic' })}
            />
          </Form.Item>
        )}
        {o.kind === 'dictionary' && o.format === 'xlsx' && (
          <Form.Item label={t('document.layout')}>
            <Segmented
              value={o.xlsxLayout}
              options={[
                { value: 'standard', label: t('document.layoutStandard') },
                { value: 'appendix', label: t('document.layoutAppendix') },
              ]}
              onChange={(v) => set({ xlsxLayout: v as DocOptions['xlsxLayout'] })}
            />
          </Form.Item>
        )}
        {target.kind === 'model' ? (
          <Form.Item label="Schema" required>
            <Select mode="multiple" value={schemas} onChange={setSchemas} options={target.schemas.map((s) => ({ value: s, label: s }))} />
          </Form.Item>
        ) : (
          <Form.Item label="Schema">
            <span>{schemaLabel(target.schema)}</span>
          </Form.Item>
        )}
        {single && (
          <Form.Item label={t('document.tables')} extra={t('document.tablesHint')}>
            <Select
              mode="multiple"
              allowClear
              showSearch
              value={tables}
              onChange={setTables}
              loading={tablesQ.isLoading}
              placeholder={t('document.allTables')}
              options={(tablesQ.data ?? []).map((n) => ({ value: n, label: n }))}
              maxTagCount="responsive"
            />
          </Form.Item>
        )}
        {isDesign(o.kind) && isModel && !o.byTopic && (
          <Form.Item label={t('document.diagrams')} extra={t('document.diagramsHint')}>
            <Select
              mode="multiple"
              allowClear
              value={diagrams}
              onChange={setDiagrams}
              loading={diagramsQ.isLoading}
              placeholder={t('document.defaultDiagramsOnly')}
              options={diagramOptions}
            />
          </Form.Item>
        )}
        <Form.Item label={t('document.docTitle')}>
          <Input value={o.title} onChange={(e) => set({ title: e.target.value })} />
        </Form.Item>
        {appendix && (
          <>
            <Form.Item label={t('document.appName')}>
              <Input value={o.appName} onChange={(e) => set({ appName: e.target.value })} />
            </Form.Item>
            <Form.Item label={t('document.department')}>
              <Space.Compact style={{ width: '100%' }}>
                <Input value={o.department} onChange={(e) => set({ department: e.target.value })} />
                <Input value={o.dbType} placeholder={t('document.dbTypePlaceholder')} onChange={(e) => set({ dbType: e.target.value })} />
              </Space.Compact>
            </Form.Item>
            <Form.Item label={t('document.contacts')}>
              <Space.Compact style={{ width: '100%' }}>
                <Input value={o.vendorContact} placeholder={t('document.vendorContact')} onChange={(e) => set({ vendorContact: e.target.value })} />
                <Input value={o.businessContact} placeholder={t('document.businessContact')} onChange={(e) => set({ businessContact: e.target.value })} />
              </Space.Compact>
            </Form.Item>
            <Form.Item label={t('document.modules')} extra={t('document.modulesHint')}>
              <Input.TextArea
                autoSize={{ minRows: 2, maxRows: 6 }}
                value={o.modules}
                placeholder={'ANALYSIS=分析研判\nLOG=日志管理|日志数据'}
                style={{ fontFamily: 'var(--mono, monospace)' }}
                onChange={(e) => set({ modules: e.target.value })}
              />
            </Form.Item>
            <Form.Item label={t('document.dataSource')}>
              <Input value={o.dataSource} placeholder={t('document.dataSourcePlaceholder')} onChange={(e) => set({ dataSource: e.target.value })} />
            </Form.Item>
          </>
        )}
        {!appendix && (
        <>
        <Form.Item label={t('document.version')}>
          <Space.Compact style={{ width: '100%' }}>
            <Input value={o.version} onChange={(e) => set({ version: e.target.value })} />
            <Input value={o.author} placeholder={t('document.author')} onChange={(e) => set({ author: e.target.value })} />
          </Space.Compact>
        </Form.Item>
        <Form.Item label={t('document.description')}>
          <Input.TextArea autoSize={{ minRows: 2, maxRows: 5 }} value={o.description} onChange={(e) => set({ description: e.target.value })} />
        </Form.Item>
        </>
        )}
        {textFormat && (
          <Form.Item label={t('document.template')} {...status('template')}>
            <Space.Compact style={{ width: '100%' }}>
              <Input value={o.template} placeholder={t('document.builtinTemplate')} allowClear onChange={(e) => set({ template: e.target.value })} />
              {desktop && <Button onClick={() => void pickFile('template')}>{t('document.choose')}</Button>}
              {desktop && <Button onClick={() => void saveBuiltin()}>{t('document.saveBuiltin')}</Button>}
            </Space.Compact>
          </Form.Item>
        )}
        {o.format === 'docx' && (
          <Form.Item label={t('document.reference')} {...status('reference')} extra={t('document.referenceHint')}>
            <Space.Compact style={{ width: '100%' }}>
              <Input value={o.reference} placeholder={t('document.builtinReference')} allowClear onChange={(e) => set({ reference: e.target.value })} />
              {desktop && <Button onClick={() => void pickFile('reference')}>{t('document.choose')}</Button>}
            </Space.Compact>
          </Form.Item>
        )}
        {isDesign(o.kind) && (
          <Form.Item label=" " extra={t('document.erCnNamesHint')}>
            <Checkbox checked={cnNames} onChange={(e) => useSettings.getState().set(CN_NAMES_KEY, e.target.checked ? 'on' : null)}>
              {t('document.erCnNames')}
            </Checkbox>
          </Form.Item>
        )}
        {isDesign(o.kind) && target.kind === 'database' && (
          <Form.Item label=" ">
            <Checkbox checked={o.viewDefinitions} onChange={(e) => set({ viewDefinitions: e.target.checked })}>
              {t('document.viewDefinitions')}
            </Checkbox>
          </Form.Item>
        )}
        {ai && (
          <Form.Item label=" " extra={t('document.aiCommentsHint')}>
            <Checkbox checked={aiComments} onChange={(e) => setAiComments(e.target.checked)}>
              {t('document.aiComments')}
            </Checkbox>
          </Form.Item>
        )}
        {problem('output') && (
          <div className="err">{errorText(problem('output')!.error)}</div>
        )}
      </Form>
      )
      if (o.kind !== 'spec') return form
      return (
        <Tabs
          size="small"
          items={[
            { key: 'options', label: t('document.tabOptions'), children: form },
            {
              key: 'sections',
              label: t('document.tabSections'),
              children: <SpecEditor part="sections" value={spec} loading={specQ.isLoading} disabled={busy} onChange={setSpec} />,
            },
            {
              key: 'revisions',
              label: t('document.tabRevisions'),
              children: <SpecEditor part="revisions" value={spec} loading={specQ.isLoading} disabled={busy} onChange={setSpec} />,
            },
          ]}
        />
      )
      })()}
    </Modal>
  )
}

/** 挂在外壳中：打开时显示。 */
export default function ExportDocDialog() {
  const target = useDocExport((s) => s.target)
  return target ? <Dialog target={target} /> : null
}

const CN_NAMES_KEY = 'ui.doc.er_cn_names'
