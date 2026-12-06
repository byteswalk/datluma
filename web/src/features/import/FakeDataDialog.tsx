// 生成测试数据：每列一种生成方式（打开时按列名和类型给出建议），可预览 10 行，确认后在后台按批写入
// （导入任务，右下角通知跟踪进度）。启用 AI 时可按表结构要一份建议（只发结构），逐列或全部采用。

import { useQuery } from '@tanstack/react-query'
import { Alert, App, Button, Input, InputNumber, Modal, Select, Table, Tooltip } from 'antd'
import { useEffect, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { type CharDateFormat, type FakeColumn, type FakeGenerator, type FakePreview, schemaLabel } from '../../shared/api'
import { useAiEnabled } from '../ai/store'
import { withVault } from '../connections/vault'
import { useImportDialogs } from './dialog'
import { useTaskTracker } from './track'

type Kind = FakeGenerator['kind']

export const KINDS: Kind[] = [
  'skip',
  'null',
  'fixed',
  'sequence',
  'int_range',
  'decimal_range',
  'bool',
  'text',
  'name',
  'email',
  'phone',
  'city',
  'address',
  'company',
  'uuid',
  'date_range',
  'date_time_range',
  'pick',
  'regex',
  'query',
  'id_card',
  'credit_code',
  'region',
  'gender',
  'ethnic',
  'landline',
  'post_code',
  'char_date',
]

const CHAR_DATE_FORMATS: CharDateFormat[] = ['yyyymmdd', 'yyyy-mm-dd', 'yyyymmddhhmiss', 'yyyy-mm-dd hh:mi:ss']

const today = () => new Date().toISOString().slice(0, 10)

/** 换成另一种生成方式时的默认参数。 */
export function defaultGenerator(kind: Kind): FakeGenerator {
  switch (kind) {
    case 'fixed':
      return { kind, value: '' }
    case 'sequence':
      return { kind, start: 1, step: 1 }
    case 'int_range':
      return { kind, min: 0, max: 100 }
    case 'decimal_range':
      return { kind, min: 0, max: 1000, scale: 2 }
    case 'text':
      return { kind, min_len: 4, max_len: 20 }
    case 'date_range':
      return { kind, from: '2025-01-01', to: today() }
    case 'date_time_range':
      return { kind, from: '2025-01-01T00:00:00', to: `${today()}T23:59:59` }
    case 'pick':
      return { kind, values: ['A', 'B', 'C'] }
    case 'regex':
      return { kind, pattern: '[A-Z]{2}[0-9]{6}' }
    case 'query':
      return { kind, sql: '' }
    case 'id_card':
      return { kind, from: '1960-01-01', to: '2005-12-31' }
    case 'char_date':
      return { kind, from: '2025-01-01', to: today(), format: 'yyyymmdd' }
    case 'region':
    case 'gender':
    case 'ethnic':
      return { kind, name: false }
    default:
      return { kind } as FakeGenerator
  }
}

/** 生成方式的参数输入。 */
export function Params({ gen, onChange }: { gen: FakeGenerator; onChange(g: FakeGenerator): void }) {
  const { t } = useTranslation()
  const num = (key: string, value: number, extra: { min?: number; precision?: number } = {}) => (
    <InputNumber
      size="small"
      style={{ width: 96 }}
      value={value}
      {...extra}
      onChange={(v) => onChange({ ...gen, [key]: v ?? 0 } as FakeGenerator)}
    />
  )
  const text = (key: string, value: string, width = 160, placeholder?: string) => (
    <Input
      size="small"
      style={{ width }}
      value={value}
      placeholder={placeholder}
      onChange={(e) => onChange({ ...gen, [key]: e.target.value } as FakeGenerator)}
    />
  )
  const sep = <span className="muted">–</span>
  switch (gen.kind) {
    case 'fixed':
      return text('value', gen.value, 220)
    case 'sequence':
      return (
        <span className="row" style={{ gap: 6 }}>
          {num('start', gen.start)}
          <span className="muted">{t('import.fake.step')}</span>
          {num('step', gen.step)}
        </span>
      )
    case 'int_range':
      return (
        <span className="row" style={{ gap: 6 }}>
          {num('min', gen.min)}
          {sep}
          {num('max', gen.max)}
        </span>
      )
    case 'decimal_range':
      return (
        <span className="row" style={{ gap: 6 }}>
          {num('min', gen.min)}
          {sep}
          {num('max', gen.max)}
          <span className="muted">{t('import.fake.scale')}</span>
          {num('scale', gen.scale, { min: 0 })}
        </span>
      )
    case 'text':
      return (
        <span className="row" style={{ gap: 6 }}>
          <span className="muted">{t('import.fake.length')}</span>
          {num('min_len', gen.min_len, { min: 0 })}
          {sep}
          {num('max_len', gen.max_len, { min: 1 })}
        </span>
      )
    case 'date_range':
    case 'date_time_range': {
      const w = gen.kind === 'date_range' ? 110 : 170
      return (
        <span className="row" style={{ gap: 6 }}>
          {text('from', gen.from, w)}
          {sep}
          {text('to', gen.to, w)}
        </span>
      )
    }
    case 'pick':
      return (
        <Input
          size="small"
          style={{ width: 220 }}
          value={gen.values.join(',')}
          placeholder={t('import.fake.pickPlaceholder')}
          onChange={(e) => onChange({ ...gen, values: e.target.value.split(',') })}
        />
      )
    case 'regex':
      return text('pattern', gen.pattern, 220)
    case 'query':
      return text('sql', gen.sql, 300, t('import.fake.queryPlaceholder'))
    case 'id_card':
      return (
        <span className="row" style={{ gap: 6 }}>
          <span className="muted">{t('import.fake.birth')}</span>
          {text('from', gen.from, 110)}
          {sep}
          {text('to', gen.to, 110)}
        </span>
      )
    case 'char_date':
      return (
        <span className="row" style={{ gap: 6 }}>
          {text('from', gen.from, 110)}
          {sep}
          {text('to', gen.to, 110)}
          <Select
            size="small"
            style={{ width: 170 }}
            value={gen.format}
            onChange={(format: CharDateFormat) => onChange({ ...gen, format })}
            options={CHAR_DATE_FORMATS.map((f) => ({ value: f, label: f }))}
          />
        </span>
      )
    case 'region':
    case 'gender':
    case 'ethnic':
      return (
        <Select
          size="small"
          style={{ width: 96 }}
          value={gen.name}
          onChange={(name: boolean) => onChange({ ...gen, name })}
          options={[
            { value: false, label: t('import.fake.asCode') },
            { value: true, label: t('import.fake.asName') },
          ]}
        />
      )
    default:
      return null
  }
}

export default function FakeDataDialog() {
  const api = useApi()
  const { t } = useTranslation()
  const { modal } = App.useApp()
  const target = useImportDialogs((s) => s.fakeTarget)
  const close = useImportDialogs((s) => s.closeFake)
  const track = useTaskTracker()
  const [columns, setColumns] = useState<FakeColumn[]>([])
  const [rows, setRows] = useState(1000)
  const [preview, setPreview] = useState<FakePreview | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const aiEnabled = useAiEnabled()
  const [aiAsk, setAiAsk] = useState('')
  const [aiBusy, setAiBusy] = useState(false)
  const [aiSuggest, setAiSuggest] = useState<Record<string, { gen: FakeGenerator; reason: string }>>({})

  const suggest = useQuery({
    queryKey: ['fake-suggest', target?.profileId, target?.schema, target?.table],
    queryFn: () => withVault(api, () => api.fakeSuggest(target!.profileId, target!.schema, target!.table)),
    enabled: !!target,
    retry: false,
    gcTime: 0,
  })
  const { data: profiles = [] } = useQuery({ queryKey: ['profiles'], queryFn: () => api.profiles() })
  // 哪些列可空（空值比例只对可空的列有效）
  const info = useQuery({
    queryKey: ['table-info', target?.profileId, target?.schema, target?.table],
    queryFn: () => withVault(api, () => api.table(target!.profileId, target!.schema, target!.table)),
    enabled: !!target,
    retry: false,
  })
  const nullable = new Set((info.data?.columns ?? []).filter((c) => c.nullable).map((c) => c.name))

  useEffect(() => {
    setColumns(suggest.data ?? [])
    setPreview(null)
    setError(null)
    setAiSuggest({})
  }, [suggest.data])
  useEffect(() => {
    setRows(1000)
    setAiAsk('')
  }, [target])

  if (!target) return null
  const prod = profiles.find((p) => p.id === target.profileId)?.environment === 'prod'
  const req = () => ({ profile_id: target.profileId, schema: target.schema, table: target.table, rows, columns })
  const setGen = (i: number, gen: FakeGenerator) => {
    setColumns((cs) => cs.map((c, k) => (k === i ? { ...c, gen } : c)))
    setPreview(null)
  }
  const setNulls = (i: number, ratio: number) => {
    setColumns((cs) => cs.map((c, k) => (k === i ? { ...c, null_ratio: ratio } : c)))
    setPreview(null)
  }
  const adopt = (names: string[]) => {
    setColumns((cs) => cs.map((c) => (names.includes(c.name) && aiSuggest[c.name] ? { ...c, gen: aiSuggest[c.name].gen } : c)))
    setPreview(null)
  }
  const same = (a: FakeGenerator, b: FakeGenerator) => JSON.stringify(a) === JSON.stringify(b)
  const askAi = async () => {
    setAiBusy(true)
    setError(null)
    try {
      const r = await withVault(api, () =>
        api.aiAsk({
          task: 'test_data',
          profile_id: target.profileId,
          schema: target.schema,
          tables: [target.table],
          instruction: aiAsk.trim() || undefined,
        }),
      )
      const got = Object.fromEntries((r.fake ?? []).map((f) => [f.name, { gen: f.gen, reason: f.reason }]))
      setAiSuggest(got)
      if (!Object.keys(got).length) setError(t('import.fake.aiNone'))
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setAiBusy(false)
    }
  }
  const hasAi = Object.keys(aiSuggest).length > 0
  const gov = columns.some((c) => c.gen.kind === 'id_card' || c.gen.kind === 'credit_code')

  const runPreview = async () => {
    setError(null)
    try {
      setPreview(await withVault(api, () => api.fakePreview(req())))
    } catch (e) {
      setError((e as Error).message)
    }
  }
  const start = async () => {
    setBusy(true)
    setError(null)
    try {
      const id = await withVault(api, () => api.startFake(req()))
      close()
      void track(id, {
        title: t('import.fake.taskTitle', { table: target.table, rows }),
        profileId: target.profileId,
        schema: target.schema,
        table: target.table,
      })
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }
  const confirmStart = () => {
    if (!prod) return void start()
    modal.confirm({
      title: t('import.fake.prodTitle'),
      content: t('import.fake.prodContent', { table: `${schemaLabel(target.schema)}.${target.table}`, rows }),
      okType: 'danger',
      okText: t('import.fake.start'),
      onOk: start,
    })
  }

  return (
    <Modal
      open
      width={940}
      title={t('import.fake.title', { table: `${schemaLabel(target.schema)}.${target.table}` })}
      onCancel={close}
      footer={
        <div className="row" style={{ gap: 8 }}>
          <span className="muted">{t('import.fake.rows')}</span>
          <InputNumber size="small" min={1} max={1_000_000} value={rows} onChange={(v) => setRows(v ?? 1)} style={{ width: 120 }} />
          <span className="grow" />
          <Button onClick={() => void runPreview()} disabled={!columns.length}>
            {t('import.fake.preview')}
          </Button>
          <Button onClick={close}>{t('import.fake.cancel')}</Button>
          <Button type="primary" danger={prod} loading={busy} disabled={!columns.length} onClick={confirmStart}>
            {t('import.fake.start')}
          </Button>
        </div>
      }
    >
      {prod && <Alert type="error" showIcon title={t('import.fake.prodNote')} style={{ marginBottom: 8 }} />}
      {gov && <Alert type="info" showIcon title={t('import.fake.testOnly')} style={{ marginBottom: 8 }} />}
      {(error || suggest.error) && (
        <Alert type="error" showIcon title={error ?? (suggest.error as Error).message} style={{ marginBottom: 8 }} />
      )}
      {aiEnabled && (
        <div className="row" style={{ gap: 8, marginBottom: 8 }}>
          <Input
            size="small"
            className="grow"
            value={aiAsk}
            placeholder={t('import.fake.aiPlaceholder')}
            onChange={(e) => setAiAsk(e.target.value)}
            onPressEnter={() => void askAi()}
          />
          <Button size="small" loading={aiBusy} disabled={!columns.length} onClick={() => void askAi()}>
            {t('import.fake.ai')}
          </Button>
          {hasAi && (
            <Button size="small" onClick={() => adopt(Object.keys(aiSuggest))}>
              {t('import.fake.adoptAll')}
            </Button>
          )}
        </div>
      )}
      <Table
        size="small"
        rowKey="name"
        loading={suggest.isLoading}
        pagination={false}
        scroll={{ y: 300 }}
        dataSource={columns}
        columns={[
          { title: t('import.fake.column'), dataIndex: 'name', width: 160, ellipsis: true },
          {
            title: t('import.fake.generator'),
            width: 150,
            render: (_, c, i) => (
              <Select
                size="small"
                style={{ width: 140 }}
                value={c.gen.kind}
                onChange={(k: Kind) => setGen(i, defaultGenerator(k))}
                options={KINDS.map((k) => ({ value: k, label: t(`import.fake.kinds.${k}`) }))}
              />
            ),
          },
          { title: t('import.fake.params'), render: (_, c, i) => <Params gen={c.gen} onChange={(g) => setGen(i, g)} /> },
          {
            title: t('import.fake.nullRatio'),
            width: 84,
            render: (_, c, i) =>
              nullable.has(c.name) && c.gen.kind !== 'null' && c.gen.kind !== 'skip' ? (
                <InputNumber
                  size="small"
                  min={0}
                  max={100}
                  style={{ width: 64 }}
                  value={c.null_ratio ?? 0}
                  onChange={(v) => setNulls(i, v ?? 0)}
                />
              ) : null,
          },
          ...(hasAi
            ? [
                {
                  title: t('import.fake.aiColumn'),
                  width: 170,
                  render: (_: unknown, c: FakeColumn) => {
                    const s = aiSuggest[c.name]
                    if (!s) return null
                    const { kind, ...params } = s.gen
                    const detail = Object.keys(params).length ? JSON.stringify(params) : ''
                    return (
                      <span className="row" style={{ gap: 6 }}>
                        <Tooltip title={[s.reason, detail].filter(Boolean).join(' · ')}>
                          <span className="grow" style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
                            {t(`import.fake.kinds.${kind}`)}
                          </span>
                        </Tooltip>
                        {same(s.gen, c.gen) ? (
                          <span className="muted">{t('import.fake.adopted')}</span>
                        ) : (
                          <Button size="small" type="link" style={{ padding: 0 }} onClick={() => adopt([c.name])}>
                            {t('import.fake.adopt')}
                          </Button>
                        )}
                      </span>
                    )
                  },
                },
              ]
            : []),
        ]}
      />
      {preview && (
        <Table
          size="small"
          style={{ marginTop: 12 }}
          pagination={false}
          scroll={{ x: true, y: 160 }}
          rowKey={(_, i) => String(i)}
          dataSource={preview.rows.map((r) => Object.fromEntries(r.map((v, k) => [k, v])))}
          columns={preview.columns.map((name, k) => ({
            title: name,
            dataIndex: k,
            ellipsis: true,
            width: 140,
            render: (v: string | null) => (v === null ? <span className="muted">NULL</span> : v),
          }))}
        />
      )}
    </Modal>
  )
}
