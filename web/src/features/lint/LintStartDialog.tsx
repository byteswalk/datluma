// 发起检查：选一份规范，对当前对象开始检查。连接来源可多选模式；脚本来源选方言、选文件或粘贴。

import { useQuery } from '@tanstack/react-query'
import { App, Button, Input, Modal, Select, Tag } from 'antd'
import { useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { schemaLabel, splitCatalog } from '../../shared/api'
import { SCRIPT_DIALECTS, SCRIPT_MAX, useLintStart } from './dialog'
import { useLintTracker } from './track'

export function LintStartDialog() {
  const api = useApi()
  const { t } = useTranslation()
  const { message } = App.useApp()
  const track = useLintTracker()
  const source = useLintStart((s) => s.source)
  const close = useLintStart((s) => s.close)
  const [ruleset, setRuleset] = useState<string | undefined>(undefined)
  const [starting, setStarting] = useState(false)
  const [schemas, setSchemas] = useState<string[]>([])
  const [dialect, setDialect] = useState('mysql')
  const [fileName, setFileName] = useState('')
  const [text, setText] = useState('')
  const fileRef = useRef<HTMLInputElement>(null)

  const open = source !== null
  const script = source?.kind === 'script'
  // 带库名的 schema（SQL Server 等）只查当前这一个
  const multi = source?.kind === 'database' && splitCatalog(source.schema).catalog === undefined
  const rulesets = useQuery({ queryKey: ['lint', 'rulesets'], queryFn: () => api.lintRulesets(), enabled: open })
  const allSchemas = useQuery({
    queryKey: ['lint', 'schemas', source?.kind === 'database' ? source.profile : ''],
    queryFn: async () =>
      source?.kind === 'database' ? (await api.schemas(source.profile)).map((s) => s.name) : [],
    enabled: open && multi,
  })

  useEffect(() => {
    if (source?.kind === 'database') setSchemas([source.schema])
    if (source?.kind === 'script') {
      setText(source.text)
      setFileName(source.name)
      setDialect(source.dialect)
    }
  }, [source])

  const target =
    source?.kind === 'script'
      ? fileName || t('lint.start.pasted')
      : source
        ? schemas.length > 1
          ? schemas.join('、')
          : schemaLabel(source.schema)
        : ''

  async function pick(file: File) {
    if (file.size > SCRIPT_MAX) {
      message.error(t('lint.start.too_large'))
      return
    }
    setText(await file.text())
    setFileName(file.name)
  }

  async function start() {
    if (!source) return
    const id = ruleset ?? rulesets.data?.[0]?.id
    if (!id) return
    if (script && !text.trim()) {
      message.warning(t('lint.start.no_script'))
      return
    }
    setStarting(true)
    try {
      const req =
        source.kind === 'script'
          ? { ruleset: id, source: { kind: 'script' as const, dialect, name: target, text } }
          : source.kind === 'database' && schemas.length > 1
            ? { ruleset: id, source, schemas }
            : { ruleset: id, source }
      const task = await api.startLint(req)
      close()
      void track(task, target)
    } catch (e) {
      message.error(e instanceof Error ? e.message : String(e))
    } finally {
      setStarting(false)
    }
  }

  return (
    <Modal
      title={script ? t('lint.start.script_title') : t('lint.start.title')}
      open={open}
      onCancel={close}
      onOk={() => void start()}
      okText={t('lint.start.run')}
      confirmLoading={starting}
      okButtonProps={{ disabled: !rulesets.data?.length || (multi && !schemas.length) }}
      width={script ? 640 : 520}
      destroyOnHidden
    >
      {script ? (
        <div style={{ display: 'flex', flexDirection: 'column', gap: 8, margin: '12px 0' }}>
          <div className="row" style={{ gap: 8 }}>
            <span className="muted">{t('lint.start.dialect')}</span>
            <Select
              style={{ width: 200 }}
              value={dialect}
              onChange={setDialect}
              options={SCRIPT_DIALECTS.map((d) => ({ value: d, label: t(`lint.dialect.${d}`) }))}
            />
            <Button onClick={() => fileRef.current?.click()}>{t('lint.start.pick_file')}</Button>
            <span className="muted" style={{ overflow: 'hidden', textOverflow: 'ellipsis', whiteSpace: 'nowrap' }}>
              {fileName}
            </span>
            <input
              ref={fileRef}
              type="file"
              accept=".sql,.ddl,.txt"
              style={{ display: 'none' }}
              onChange={(e) => {
                const f = e.target.files?.[0]
                e.target.value = ''
                if (f) void pick(f)
              }}
            />
          </div>
          <Input.TextArea
            value={text}
            onChange={(e) => {
              setText(e.target.value)
              setFileName('')
            }}
            placeholder={t('lint.start.paste')}
            autoSize={{ minRows: 8, maxRows: 16 }}
            style={{ fontFamily: 'var(--font-mono, monospace)', fontSize: 12 }}
          />
          <div className="muted" style={{ fontSize: 12 }}>
            {t('lint.start.script_hint')}
          </div>
        </div>
      ) : multi ? (
        <div style={{ margin: '12px 0' }}>
          <div className="muted" style={{ marginBottom: 4 }}>
            {t('lint.start.target')}
          </div>
          <Select
            mode="multiple"
            style={{ width: '100%' }}
            value={schemas}
            onChange={setSchemas}
            loading={allSchemas.isLoading}
            options={(allSchemas.data ?? (source?.kind === 'database' ? [source.schema] : [])).map((s) => ({
              value: s,
              label: s,
            }))}
          />
        </div>
      ) : (
        <div style={{ margin: '12px 0', color: 'var(--text-muted, #666)' }}>
          {t('lint.start.target')}：{target}
        </div>
      )}
      <Select
        style={{ width: '100%' }}
        placeholder={t('lint.start.pick')}
        loading={rulesets.isLoading}
        value={ruleset ?? rulesets.data?.[0]?.id}
        onChange={setRuleset}
        options={(rulesets.data ?? []).map((r) => ({
          value: r.id,
          label: (
            <span>
              {r.name}
              {r.builtin ? (
                <Tag style={{ marginLeft: 8 }}>{t('lint.builtin')}</Tag>
              ) : (
                <Tag style={{ marginLeft: 8 }} color="blue">
                  {t('lint.custom')}
                </Tag>
              )}
            </span>
          ),
        }))}
      />
    </Modal>
  )
}
