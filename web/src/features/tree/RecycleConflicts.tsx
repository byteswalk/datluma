// 回收站撞名时的选择（只有 GoldenDB 会撞，见后端 recycle.rs）：列出回收站里带同名检查约束的旧副本，让用户选怎么处理。
// 删表确认框和表设计器的重建预览共用。

import { Alert, Radio, Space } from 'antd'
import { useTranslation } from 'react-i18next'

import type { BinConflict, RecycleChoice } from '../../shared/api'

export default function RecycleConflicts({ conflicts, value, onChange, choices }: {
  conflicts: BinConflict[]
  value: RecycleChoice
  onChange: (c: RecycleChoice) => void
  /** 可选的处理方式；删表确认框里"彻底删除"是单独的勾选，不在这里。 */
  choices: RecycleChoice[]
}) {
  const { t } = useTranslation()
  return (
    <Alert
      type="warning"
      showIcon
      message={t('tree.recycle.conflictTitle')}
      description={
        <div>
          <div>{t('tree.recycle.conflictDesc')}</div>
          <ul style={{ margin: '4px 0 8px', paddingLeft: 20 }}>
            {conflicts.map((c) => (
              <li key={`${c.bin_table}.${c.constraint}`}>
                {c.original_table
                  ? t('tree.recycle.item', { bin: c.bin_table, table: c.original_table, at: c.dropped_at ?? '', constraint: c.constraint })
                  : t('tree.recycle.itemNoOrigin', { bin: c.bin_table, constraint: c.constraint })}
              </li>
            ))}
          </ul>
          <Radio.Group value={value} onChange={(e) => onChange(e.target.value as RecycleChoice)}>
            <Space direction="vertical" size={4}>
              {choices.map((c) => (
                <Radio key={c} value={c}>
                  {t(`tree.recycle.${c}`)}
                </Radio>
              ))}
            </Space>
          </Radio.Group>
        </div>
      }
    />
  )
}
