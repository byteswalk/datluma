// 设计说明书的人写部分（ER 做深 T5）：各章文字、修订记录。按来源保存，导出时一并写回。

import { IconPlus, IconTrash } from '@tabler/icons-react'
import { Button, Form, Input, Spin } from 'antd'
import { useTranslation } from 'react-i18next'

import type { DocRevision, DocSpecText } from '../../shared/api'
import { SPEC_SECTIONS } from './options'

const EMPTY: DocSpecText = { sections: {}, revisions: [] }

function today(): string {
  const d = new Date()
  const p = (n: number) => String(n).padStart(2, '0')
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`
}

export default function SpecEditor({
  part,
  value,
  loading,
  disabled,
  onChange,
}: {
  part: 'sections' | 'revisions'
  value: DocSpecText | null
  loading: boolean
  disabled: boolean
  onChange: (v: DocSpecText) => void
}) {
  const { t } = useTranslation()
  if (loading && !value) return <Spin />
  const v = value ?? EMPTY

  if (part === 'sections') {
    return (
      <div style={{ maxHeight: 460, overflow: 'auto', paddingRight: 4 }}>
        <div className="muted" style={{ marginBottom: 8 }}>{t('document.specSectionsHint')}</div>
        <Form layout="vertical" disabled={disabled}>
          {SPEC_SECTIONS.map((id) => (
            <Form.Item key={id} label={t(`document.specSection.${id}`)} style={{ marginBottom: 12 }}>
              <Input.TextArea
                autoSize={{ minRows: 2, maxRows: 8 }}
                value={v.sections[id] ?? ''}
                placeholder={t('document.specTodo')}
                onChange={(e) => onChange({ ...v, sections: { ...v.sections, [id]: e.target.value } })}
              />
            </Form.Item>
          ))}
        </Form>
      </div>
    )
  }

  const setRow = (i: number, p: Partial<DocRevision>) =>
    onChange({ ...v, revisions: v.revisions.map((r, j) => (j === i ? { ...r, ...p } : r)) })
  return (
    <div style={{ maxHeight: 460, overflow: 'auto' }}>
      <div className="muted" style={{ marginBottom: 8 }}>{t('document.specRevisionsHint')}</div>
      {v.revisions.map((r, i) => (
        <div key={i} className="row" style={{ gap: 6, marginBottom: 6 }}>
          <Input style={{ width: 72 }} disabled={disabled} value={r.version} placeholder={t('document.revVersion')} onChange={(e) => setRow(i, { version: e.target.value })} />
          <Input style={{ width: 112 }} disabled={disabled} value={r.date} placeholder={t('document.revDate')} onChange={(e) => setRow(i, { date: e.target.value })} />
          <Input style={{ width: 96 }} disabled={disabled} value={r.author} placeholder={t('document.revAuthor')} onChange={(e) => setRow(i, { author: e.target.value })} />
          <Input className="grow" disabled={disabled} value={r.note} placeholder={t('document.revNote')} onChange={(e) => setRow(i, { note: e.target.value })} />
          <Button
            type="text"
            disabled={disabled}
            icon={<IconTrash size={16} />}
            aria-label={t('document.revDelete')}
            onClick={() => onChange({ ...v, revisions: v.revisions.filter((_, j) => j !== i) })}
          />
        </div>
      ))}
      <Button
        size="small"
        disabled={disabled}
        icon={<IconPlus size={16} />}
        onClick={() => onChange({ ...v, revisions: [...v.revisions, { version: '', date: today(), author: '', note: '' }] })}
      >
        {t('document.revAdd')}
      </Button>
    </div>
  )
}
