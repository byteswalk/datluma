// 多表生成测试数据（测试数据做深 T4）：先选表和行数（可补上引用的表），再逐表设置各列；
// 外键列固定为“引用父表”（可空的可改为 NULL），按外键排好顺序，一个任务依次生成写入。

import { useQuery } from '@tanstack/react-query'
import { Alert, App, Button, InputNumber, Modal, Select, Table } from 'antd'
import { useEffect, useMemo, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { type FakeColumn, type FakeGenerator, type FakePreview, schemaLabel } from '../../shared/api'
import { withVault } from '../connections/vault'
import { useImportDialogs } from './dialog'
import { KINDS, Params, defaultGenerator } from './FakeDataDialog'
import { fakeOrder, withParents } from './fakeBatch'
import { useTaskTracker } from './track'

type Kind = FakeGenerator['kind']

export default function FakeBatchDialog() {
  const target = useImportDialogs((s) => s.fakeBatchTarget)
  return target ? <Dialog key={`${target.profileId} ${target.schema}`} /> : null
}

function Dialog() {
  const api = useApi()
  const { t } = useTranslation()
  const { modal } = App.useApp()
  const target = useImportDialogs((s) => s.fakeBatchTarget)!
  const close = useImportDialogs((s) => s.closeFakeBatch)
  const track = useTaskTracker()
  const [step, setStep] = useState<'tables' | 'columns'>('tables')
  const [selected, setSelected] = useState<string[]>(target.tables)
  const [rows, setRows] = useState<Record<string, number>>({})
  const [columns, setColumns] = useState<Record<string, FakeColumn[]>>({})
  // 建议的生成方式：外键列改成 NULL 后再改回“引用父表”时用
  const [suggested, setSuggested] = useState<Record<string, FakeColumn[]>>({})
  const [parents, setParents] = useState<Record<string, string[]>>({})
  const [active, setActive] = useState<string | null>(null)
  const [preview, setPreview] = useState<FakePreview | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  // 模式的全部表和外键：列出可选的表、补上引用的表、可空的列
  const tablesQ = useQuery({
    queryKey: ['fake-batch-tables', target.profileId, target.schema],
    queryFn: () => withVault(api, () => api.schemaTables(target.profileId, target.schema)),
    retry: false,
    gcTime: 0,
  })
  // 库图上建的本机逻辑外键也算（审计版等没有时为空）
  const localQ = useQuery({
    queryKey: ['fake-batch-local', target.profileId, target.schema],
    queryFn: () => api.erLocal(target.profileId, target.schema).catch(() => null),
    gcTime: 0,
  })
  const { data: profiles = [] } = useQuery({ queryKey: ['profiles'], queryFn: () => api.profiles() })
  const all = useMemo(() => (tablesQ.data ?? []).map((x) => x.name), [tablesQ.data])
  const fkParents = useMemo(
    () =>
      Object.fromEntries(
        (tablesQ.data ?? []).map((x) => [
          x.name,
          [...new Set([...x.foreign_keys.map((f) => f.ref_table), ...(localQ.data?.keys[x.name] ?? []).map((k) => k.ref_table)])],
        ]),
      ),
    [tablesQ.data, localQ.data],
  )
  const nullable = (table: string, col: string) =>
    !!tablesQ.data?.find((x) => x.name === table)?.columns.find((c) => c.name === col)?.nullable
  useEffect(() => setPreview(null), [active])

  const rowsOf = (n: string) => rows[n] ?? 100
  const prod = profiles.find((p) => p.id === target.profileId)?.environment === 'prod'
  const plan = fakeOrder(selected, parents)
  const outside = [...new Set(selected.flatMap((n) => (parents[n] ?? []).filter((p) => p !== n && !selected.includes(p))))]

  const next = async () => {
    setBusy(true)
    setError(null)
    try {
      const got = await withVault(api, () => api.fakeBatchSuggest(target.profileId, target.schema, selected))
      setColumns(Object.fromEntries(got.map((s) => [s.table, s.columns])))
      setSuggested(Object.fromEntries(got.map((s) => [s.table, s.columns])))
      setParents(Object.fromEntries(got.map((s) => [s.table, s.parents])))
      setActive(fakeOrder(selected, Object.fromEntries(got.map((s) => [s.table, s.parents]))).order[0] ?? selected[0])
      setStep('columns')
    } catch (e) {
      setError((e as Error).message)
    } finally {
      setBusy(false)
    }
  }

  const setGen = (i: number, gen: FakeGenerator) => {
    if (!active) return
    setColumns((m) => ({ ...m, [active]: m[active].map((c, k) => (k === i ? { ...c, gen } : c)) }))
    setPreview(null)
  }
  const setNulls = (i: number, ratio: number) => {
    if (!active) return
    setColumns((m) => ({ ...m, [active]: m[active].map((c, k) => (k === i ? { ...c, null_ratio: ratio } : c)) }))
    setPreview(null)
  }

  const runPreview = async () => {
    if (!active) return
    setError(null)
    try {
      setPreview(
        await withVault(api, () =>
          api.fakePreview({ profile_id: target.profileId, schema: target.schema, table: active, rows: 10, columns: columns[active] }),
        ),
      )
    } catch (e) {
      setError((e as Error).message)
    }
  }

  const start = async () => {
    setBusy(true)
    setError(null)
    try {
      const total = selected.reduce((n, x) => n + rowsOf(x), 0)
      const id = await withVault(api, () =>
        api.startFakeBatch({
          profile_id: target.profileId,
          schema: target.schema,
          tables: plan.order.map((table) => ({ table, rows: rowsOf(table), columns: columns[table] })),
        }),
      )
      close()
      void track(id, {
        title: t('import.fakeBatch.taskTitle', { count: selected.length, rows: total }),
        profileId: target.profileId,
        schema: target.schema,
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
      content: t('import.fakeBatch.prodContent', { schema: schemaLabel(target.schema), count: selected.length }),
      okType: 'danger',
      okText: t('import.fake.start'),
      onOk: start,
    })
  }

  const cols = active ? (columns[active] ?? []) : []
  const kindOptions = (c: FakeColumn) =>
    refOf(c)?.gen.kind === 'reference'
      ? (['reference', ...(active && nullable(active, c.name) ? (['null'] as Kind[]) : [])] as Kind[])
      : KINDS
  const refOf = (c: FakeColumn) => (active ? (suggested[active] ?? []) : []).find((x) => x.name === c.name)

  return (
    <Modal
      open
      width={980}
      title={t('import.fakeBatch.title', { schema: schemaLabel(target.schema) })}
      onCancel={close}
      footer={
        step === 'tables' ? (
          <div className="row" style={{ gap: 8 }}>
            <span className="grow" />
            <Button onClick={close}>{t('import.fake.cancel')}</Button>
            <Button type="primary" loading={busy} disabled={!selected.length} onClick={() => void next()}>
              {t('import.fakeBatch.next')}
            </Button>
          </div>
        ) : (
          <div className="row" style={{ gap: 8 }}>
            <Button onClick={() => setStep('tables')}>{t('import.fakeBatch.back')}</Button>
            <span className="grow" />
            <Button onClick={() => void runPreview()} disabled={!cols.length}>
              {t('import.fake.preview')}
            </Button>
            <Button onClick={close}>{t('import.fake.cancel')}</Button>
            <Button type="primary" danger={prod} loading={busy} disabled={plan.cycle.length > 0} onClick={confirmStart}>
              {t('import.fake.start')}
            </Button>
          </div>
        )
      }
    >
      {prod && <Alert type="error" showIcon title={t('import.fake.prodNote')} style={{ marginBottom: 8 }} />}
      {(error || tablesQ.error) && (
        <Alert type="error" showIcon title={error ?? (tablesQ.error as Error).message} style={{ marginBottom: 8 }} />
      )}
      {step === 'tables' ? (
        <>
          <div className="row" style={{ gap: 8, marginBottom: 8 }}>
            <span className="muted grow">{t('import.fakeBatch.tablesHint')}</span>
            <Button size="small" disabled={!selected.length} onClick={() => setSelected(withParents(selected, fkParents, all))}>
              {t('import.fakeBatch.addParents')}
            </Button>
          </div>
          <Table
            size="small"
            rowKey="name"
            loading={tablesQ.isLoading}
            pagination={false}
            scroll={{ y: 380 }}
            dataSource={tablesQ.data ?? []}
            rowSelection={{ selectedRowKeys: selected, onChange: (keys) => setSelected(all.filter((n) => keys.includes(n))) }}
            columns={[
              { title: t('import.fakeBatch.table'), dataIndex: 'name', ellipsis: true },
              { title: t('import.fakeBatch.comment'), dataIndex: 'comment', ellipsis: true },
              {
                title: t('import.fakeBatch.refs'),
                ellipsis: true,
                render: (_, x) => (fkParents[x.name] ?? []).join(', '),
              },
              {
                title: t('import.fake.rows'),
                width: 130,
                render: (_, x) => (
                  <InputNumber
                    size="small"
                    min={1}
                    max={1_000_000}
                    disabled={!selected.includes(x.name)}
                    value={rowsOf(x.name)}
                    onChange={(v) => setRows((r) => ({ ...r, [x.name]: v ?? 1 }))}
                    style={{ width: 110 }}
                  />
                ),
              },
            ]}
          />
        </>
      ) : (
        <>
          {plan.cycle.length > 0 ? (
            <Alert type="error" showIcon title={t('import.fakeBatch.cycle', { tables: plan.cycle.join(', ') })} style={{ marginBottom: 8 }} />
          ) : (
            <div className="muted" style={{ marginBottom: 6 }}>
              {t('import.fakeBatch.order')}
              {plan.order.join(' → ')}
            </div>
          )}
          {outside.length > 0 && (
            <div className="muted" style={{ marginBottom: 6 }}>
              {t('import.fakeBatch.outside', { tables: outside.join(', ') })}
            </div>
          )}
          <div className="row" style={{ alignItems: 'stretch', gap: 12 }}>
            <div style={{ width: 200, flex: 'none', maxHeight: 380, overflow: 'auto' }}>
              {[...plan.order, ...plan.cycle].map((n, i) => (
                <div
                  key={n}
                  className={`fake-batch-table${n === active ? ' active' : ''}`}
                  onClick={() => setActive(n)}
                  title={n}
                >
                  <span className="muted" style={{ width: 22, flex: 'none' }}>{i + 1}</span>
                  <span className="grow ellipsis">{n}</span>
                  <span className="muted">{rowsOf(n)}</span>
                </div>
              ))}
            </div>
            <div className="grow" style={{ minWidth: 0 }}>
              <Table
                size="small"
                rowKey="name"
                pagination={false}
                scroll={{ y: 300 }}
                dataSource={cols}
                columns={[
                  { title: t('import.fake.column'), dataIndex: 'name', width: 150, ellipsis: true },
                  {
                    title: t('import.fake.generator'),
                    width: 150,
                    render: (_, c, i) => (
                      <Select
                        size="small"
                        style={{ width: 140 }}
                        value={c.gen.kind}
                        onChange={(k: Kind) => {
                          const was = refOf(c)?.gen
                          setGen(i, k === 'reference' && was?.kind === 'reference' ? was : defaultGenerator(k))
                        }}
                        options={kindOptions(c).map((k) => ({ value: k, label: t(`import.fake.kinds.${k}`) }))}
                      />
                    ),
                  },
                  {
                    title: t('import.fake.params'),
                    render: (_, c, i) =>
                      c.gen.kind === 'reference' ? (
                        <span>
                          → {c.gen.table}.{c.gen.column}
                        </span>
                      ) : (
                        <Params gen={c.gen} onChange={(g) => setGen(i, g)} />
                      ),
                  },
                  {
                    title: t('import.fake.nullRatio'),
                    width: 84,
                    render: (_, c, i) =>
                      active && nullable(active, c.name) && c.gen.kind !== 'null' && c.gen.kind !== 'skip' ? (
                        <InputNumber size="small" min={0} max={100} style={{ width: 64 }} value={c.null_ratio ?? 0} onChange={(v) => setNulls(i, v ?? 0)} />
                      ) : null,
                  },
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
            </div>
          </div>
        </>
      )}
    </Modal>
  )
}
