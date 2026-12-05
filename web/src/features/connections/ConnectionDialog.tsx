// 新建 / 编辑连接（M1 设计稿第 2 部分）：左侧选数据库类型，右侧"常规 / SSL/TLS / 高级"三个标签。
// Oracle、达梦缺客户端库时，在对话框里直接确认目录。密码默认保存（系统钥匙串或主密码加密的本地密码库）。

import { Alert, App, Button, Checkbox, Form, Input, InputNumber, Modal, Radio, Segmented, Space, Tabs } from 'antd'
import { IconCircleCheck, IconPlug, IconSearch } from '@tabler/icons-react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { type ReactNode, useEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'

import { useApi } from '../../app/context'
import { useUi } from '../../app/ui'
import DbIcon from '../../shared/DbIcon'
import type { DriverId, Environment, ServerSummary } from '../../shared/api'
import { desktop } from '../../shared/shell'
import {
  type ClientKind,
  type ConnectionForm,
  databaseLabel,
  driverLabel,
  driverNote,
  emptyForm,
  fromProfile,
  isFileDb,
  isGenericJdbc,
  hostlessForm,
  isH2File,
  needsCredentials,
  pickedFile,
  serverText,
  supportsTls,
  serverNotes,
  splitFilePath,
  switchProduct,
  toProfileInput,
  validate,
  usesJdbc,
  usesNetworkSecret,
} from './form'
import DatabaseInput, { supportsDatabaseList } from './DatabaseInput'
import { GBASE_MODELS, PRODUCT_GROUPS, type ProductId, isGbase, listIcon, listLabel, listedProduct, matchesProduct, product, productLabel, productNote } from './products'
import { useAiConfig } from '../ai/store'
import { withVault } from './vault'

type Errors = ReturnType<typeof validate>

function Field({ label, error, children }: { label: string; error?: string; children: ReactNode }) {
  return (
    <Form.Item label={label} validateStatus={error ? 'error' : undefined} help={error} style={{ marginBottom: 12 }}>
      {children}
    </Form.Item>
  )
}

const ENVS: Environment[] = ['none', 'dev', 'test', 'prod']

/** Oracle、达梦需要原生客户端库：未确认目录时提示，并可直接确认建议目录或填写其他目录。 */
function NativeLibNotice({ driver }: { driver: DriverId }) {
  const api = useApi()
  const qc = useQueryClient()
  const { t } = useTranslation()
  const { message } = App.useApp()
  const { data: drivers } = useQuery({ queryKey: ['drivers'], queryFn: () => api.drivers() })
  const status = drivers?.find((d) => d.id === driver)
  const [dir, setDir] = useState('')
  if (!status?.needs_native_lib || status.available) return null
  const confirm = async (path: string) => {
    try {
      await api.setLibDir(driver, path)
      await qc.invalidateQueries({ queryKey: ['drivers'] })
    } catch (e) {
      message.error((e as Error).message)
    }
  }
  return (
    <Alert
      type="warning"
      showIcon
      style={{ marginBottom: 12 }}
      title={status.hint ?? t('connections.nativeLib.needed', { name: status.name })}
      description={
        <Space orientation="vertical" style={{ width: '100%' }}>
          {status.suggested_lib_dir && (
            <Button size="small" onClick={() => confirm(status.suggested_lib_dir!)}>
              {t('connections.nativeLib.useSuggested', { dir: status.suggested_lib_dir })}
            </Button>
          )}
          <Space.Compact style={{ width: '100%' }}>
            <Input size="small" placeholder={t('connections.nativeLib.otherDirPlaceholder')} value={dir} onChange={(e) => setDir(e.target.value)} />
            <Button size="small" disabled={!dir.trim()} onClick={() => confirm(dir.trim())}>
              {t('connections.nativeLib.useThisDir')}
            </Button>
          </Space.Compact>
        </Space>
      }
    />
  )
}

export default function ConnectionDialog() {
  const api = useApi()
  const qc = useQueryClient()
  const { t } = useTranslation()
  const { message, modal } = App.useApp()
  const { connectionDialog, closeConnection } = useUi()
  const editingId = connectionDialog?.profileId ?? null
  const [form, setForm] = useState<ConnectionForm>(emptyForm())
  // 编辑时打开对话框那一刻的连接配置：保存时对比，改了才刷新对象树里这个连接
  const opened = useRef<string | null>(null)
  const [errors, setErrors] = useState<Errors>({})
  const [result, setResult] = useState<{ ok: ServerSummary } | { error: string } | null>(null)
  const [busy, setBusy] = useState<'test' | 'save' | null>(null)
  const [tab, setTab] = useState('general')
  // SQLite 只在能打开本机文件时（桌面版）出现在产品列表里
  const { data: drivers } = useQuery({ queryKey: ['drivers'], queryFn: () => api.drivers(), enabled: connectionDialog !== null })
  const sqliteReady = drivers?.some((d) => d.id === 'sqlite' && d.available) ?? false
  // 通用 JDBC 同样要加载本机的 jar
  const jdbcReady = drivers?.some((d) => d.id === 'jdbc' && d.available) ?? false
  const [productQuery, setProductQuery] = useState('')
  // 列表里的产品：没装好的 SQLite、通用 JDBC 不列（正在编辑的除外），再按搜索过滤；空组不显示
  const shownGroups = PRODUCT_GROUPS.map((g) => ({
    key: g.key,
    products: g.products
      .map(product)
      .filter((p) => (p.id !== 'sqlite' || sqliteReady || form.product === 'sqlite') && (p.id !== 'jdbc' || jdbcReady || form.product === 'jdbc'))
      .filter((p) => matchesProduct(p.id, productQuery)),
  })).filter((g) => g.products.length > 0)

  useEffect(() => {
    setErrors({})
    setResult(null)
    setTab('general')
    setProductQuery('')
    if (!connectionDialog) return
    if (editingId === null) {
      setForm(emptyForm())
      return
    }
    api.profile(editingId).then(
      (p) => {
        const f = fromProfile(p, true)
        opened.current = JSON.stringify([toProfileInput(f), f.savePassword])
        setForm(f)
      },
      (e: Error) => message.error(e.message),
    )
  }, [connectionDialog, editingId, api, message])

  const set = <K extends keyof ConnectionForm>(k: K, v: ConnectionForm[K]) => setForm((f) => ({ ...f, [k]: v }))
  // 测试连接不看环境；保存时才要求“本机”只用于本机地址
  const check = (saving = false) => {
    const e = validate(form)
    if (!saving) delete e.environment
    setErrors(e)
    // 出错的字段不在当前页时，切到第一个出错的页
    const tabOf = (k: string) => (k.startsWith('ssh') || k.startsWith('proxy') ? 'ssh' : k === 'timeoutSecs' || k === 'extra' ? 'advanced' : 'general')
    const tabs = Object.keys(e).map(tabOf)
    if (tabs.length > 0 && !(tabs as string[]).includes(tab)) setTab(tabs[0])
    return tabs.length === 0
  }

  const test = async () => {
    if (!check()) return
    setBusy('test')
    setResult(null)
    try {
      const ok = await api.testConnection(toProfileInput(form), form.password, usesNetworkSecret(form) ? form.sshSecret || null : null, editingId)
      setResult({ ok })
      // 选的 OceanBase、实际是 Oracle 模式租户（后端已改走 JDBC 连上）：表单跟着改，保存时直接存成这种连接
      if (ok.variant === 'oceanbase_oracle' && form.product === 'oceanbase') setForm((f) => switchProduct(f, 'oceanbase_oracle'))
    } catch (e) {
      setResult({ error: (e as Error).message })
    } finally {
      setBusy(null)
    }
  }

  const save = async () => {
    if (!check(true)) return
    setBusy('save')
    try {
      const input = toProfileInput(form)
      if (editingId === null) {
        const pw = form.savePassword && form.password ? form.password : null
        const sshSecret = usesNetworkSecret(form) && form.sshSecret ? form.sshSecret : null
        await withVault(api, () => api.createProfile(input, pw, sshSecret))
      } else {
        await api.updateProfile(editingId, input)
        // 编辑时密码留空表示沿用已保存的密码
        if (!form.savePassword) await withVault(api, () => api.setPassword(editingId, null))
        else if (form.password) await withVault(api, () => api.setPassword(editingId, form.password))
        // SSH 密码同样留空表示沿用；关掉 SSH 时清掉保存的
        if (!usesNetworkSecret(form)) await withVault(api, () => api.setSshSecret(editingId, null))
        else if (form.sshSecret) await withVault(api, () => api.setSshSecret(editingId, form.sshSecret))
        if (form.password || form.sshSecret || JSON.stringify([input, form.savePassword]) !== opened.current) {
          useUi.getState().refreshTree(editingId, null)
        }
      }
      await qc.invalidateQueries({ queryKey: ['profiles'] })
      message.success(editingId === null ? t('connections.dialog.created') : t('connections.dialog.saved'))
      closeConnection()
    } catch (e) {
      message.error((e as Error).message)
    } finally {
      setBusy(null)
    }
  }

  const oceanbaseOracle = form.product === 'oceanbase_oracle'

  const pickFile = async () => {
    if (!desktop) return
    const filters = [
      form.driver === 'h2' ? { name: 'H2', extensions: ['db'] } : { name: 'SQLite', extensions: ['db', 'sqlite', 'sqlite3', 'db3'] },
      { name: t('connections.sqlite.allFiles'), extensions: ['*'] },
    ]
    // 从当前填的文件所在目录打开；勾了"不存在时新建"时也接受新文件名
    const current = splitFilePath(form.database)
    const path = await desktop.openDialog(filters, { ...current, allowNew: form.createFile && !form.readOnly })
    if (path) setForm((f) => pickedFile(f, path))
  }

  const h2File = isH2File(form)
  // H2：连 TCP 服务器还是本机的嵌入式库文件
  const h2Mode = form.driver === 'h2' && (
    <Field label={t('connections.h2.mode')}>
      <Segmented
        value={h2File ? 'file' : 'server'}
        onChange={(v) => set('h2File', v === 'file')}
        options={(['server', 'file'] as const).map((value) => ({ value, label: t(`connections.h2.${value}`) }))}
      />
    </Field>
  )

  const fileGeneral = (
    <>
      {h2Mode}
      <Field label={t('connections.general.name')} error={errors.name}>
        <Input value={form.name} onChange={(e) => set('name', e.target.value)} placeholder={h2File ? 'app.mv.db' : 'app.db'} />
      </Field>
      <Field label={t('connections.sqlite.file')} error={errors.database}>
        <Space.Compact style={{ width: '100%' }}>
          <Input value={form.database} onChange={(e) => { const v = e.target.value; setForm((f) => pickedFile(f, v)) }} placeholder={t(h2File ? 'connections.h2.filePlaceholder' : 'connections.sqlite.filePlaceholder')} />
          {desktop && <Button onClick={() => void pickFile()}>{t('connections.sqlite.choose')}</Button>}
        </Space.Compact>
      </Field>
      <Field label={t('connections.sqlite.options')}>
        <Space orientation="vertical" size={2}>
          <Checkbox checked={form.readOnly} onChange={(e) => set('readOnly', e.target.checked)}>
            {t('connections.sqlite.readOnly')}
          </Checkbox>
          <Checkbox checked={form.createFile} disabled={form.readOnly} onChange={(e) => set('createFile', e.target.checked)}>
            {t('connections.sqlite.create')}
          </Checkbox>
        </Space>
      </Field>
      {h2File && (
        <>
          <Field label={t('connections.general.user')} error={errors.user}>
            <Input value={form.user} onChange={(e) => set('user', e.target.value)} autoComplete="off" placeholder="sa" />
          </Field>
          <Field label={t('connections.general.password')}>
            <Input.Password
              value={form.password}
              onChange={(e) => set('password', e.target.value)}
              autoComplete="new-password"
              placeholder={editingId ? t('connections.general.passwordKeepPlaceholder') : undefined}
            />
            <Checkbox checked={form.savePassword} onChange={(e) => set('savePassword', e.target.checked)} style={{ marginTop: 4 }}>
              {t('connections.general.savePassword')}
            </Checkbox>
          </Field>
        </>
      )}
      <Field label={t('connections.general.environment')} error={errors.environment}>
        <Radio.Group
          optionType="button"
          value={form.environment}
          onChange={(e) => set('environment', e.target.value)}
          options={ENVS.map((value) => ({ value, label: t(`connections.env.${value}`) }))}
        />
      </Field>
    </>
  )

  const pickJarDir = async () => {
    const dir = await desktop?.folderDialog()
    if (dir) set('jdbcDir', dir)
  }

  const credentials = (
    <>
      <Field label={t('connections.general.user')} error={errors.user}>
        <Input value={form.user} onChange={(e) => set('user', e.target.value)} autoComplete="off" />
      </Field>
      <Field label={t('connections.general.password')}>
        <Input.Password
          value={form.password}
          onChange={(e) => set('password', e.target.value)}
          autoComplete="new-password"
          placeholder={editingId ? t('connections.general.passwordKeepPlaceholder') : undefined}
        />
        <Checkbox checked={form.savePassword} onChange={(e) => set('savePassword', e.target.checked)} style={{ marginTop: 4 }}>
          {t('connections.general.savePassword')}
        </Checkbox>
      </Field>
    </>
  )

  const environment = (
    <Field label={t('connections.general.environment')} error={errors.environment}>
      <Radio.Group
        optionType="button"
        value={form.environment}
        onChange={(e) => set('environment', e.target.value)}
        options={ENVS.map((value) => ({ value, label: t(`connections.env.${value}`) }))}
      />
    </Field>
  )

  // 通用 JDBC：URL、驱动类、jar 目录都由用户给出
  const jdbcGeneral = (
    <>
      <Field label={t('connections.general.name')} error={errors.name}>
        <Input value={form.name} onChange={(e) => set('name', e.target.value)} placeholder="h2-local" />
      </Field>
      <Field label="JDBC URL" error={errors.jdbcUrl}>
        <Input value={form.jdbcUrl} onChange={(e) => set('jdbcUrl', e.target.value)} placeholder="jdbc:h2:tcp://localhost/~/test" />
      </Field>
      <Field label={t('connections.jdbc.driverClass')} error={errors.driverClass}>
        <Input value={form.driverClass} onChange={(e) => set('driverClass', e.target.value)} placeholder="org.h2.Driver" />
      </Field>
      <Field label={t('connections.jdbc.dir')} error={errors.jdbcDir}>
        <Space.Compact style={{ width: '100%' }}>
          <Input value={form.jdbcDir} onChange={(e) => set('jdbcDir', e.target.value)} placeholder={t('connections.jdbc.dirPlaceholder')} />
          {desktop && <Button onClick={() => void pickJarDir()}>{t('connections.sqlite.choose')}</Button>}
        </Space.Compact>
      </Field>
      {credentials}
      {environment}
      <div className="muted">{t('connections.jdbc.scope')}</div>
    </>
  )

  const general = isFileDb(form.driver) || h2File ? fileGeneral : isGenericJdbc(form.driver) ? jdbcGeneral : (
    <>
      {h2Mode}
      {/* 型号放在最前：8s 缺驱动时下面的提示很长 */}
      {isGbase(form.product) && (
        <Field label={t('connections.gbase.model')}>
          <Segmented
            value={form.product}
            onChange={(v) => setForm((f) => switchProduct(f, v as ProductId))}
            options={GBASE_MODELS.map((id) => ({ value: id, label: productLabel(id) }))}
          />
        </Field>
      )}
      {!usesJdbc(form) && <NativeLibNotice driver={form.driver} />}
      <Field label={t('connections.general.name')} error={errors.name}>
        {/* 示例名称跟着所选的库变：prod-gaussdb、prod-oceanbase-oracle…… */}
        <Input value={form.name} onChange={(e) => set('name', e.target.value)} placeholder={`prod-${form.product.replace(/_/g, '-')}`} />
      </Field>
      <Field label={t('connections.general.hostPort')} error={errors.host ?? errors.port}>
        <Space.Compact style={{ width: '100%' }}>
          <Input value={form.host} onChange={(e) => set('host', e.target.value)} />
          <InputNumber style={{ width: 110 }} min={1} max={65535} value={form.port} onChange={(v) => set('port', v ?? 0)} />
        </Space.Compact>
      </Field>
      {form.driver === 'informix' && (
        <Field label={t('connections.gbase.serverName')} error={errors.serverName}>
          <Input value={form.serverName} onChange={(e) => set('serverName', e.target.value)} placeholder="gbase01" />
        </Field>
      )}
      {form.driver === 'sqlserver' && (
        <Field label={t('connections.sqlserver.auth')}>
          <Radio.Group
            value={form.sqlAuth}
            onChange={(e) => set('sqlAuth', e.target.value)}
            options={(['sql', 'windows', 'integrated'] as const).map((value) => ({ value, label: t(`connections.sqlserver.authOption.${value}`) }))}
          />
          {form.sqlAuth !== 'sql' && (
            <div className="muted" style={{ marginTop: 4 }}>
              {t(form.sqlAuth === 'windows' ? 'connections.sqlserver.windowsHint' : 'connections.sqlserver.integratedHint')}
            </div>
          )}
        </Field>
      )}
      {needsCredentials(form) && (
        <Field label={t('connections.general.user')} error={errors.user}>
          <Input
            value={form.user}
            onChange={(e) => set('user', e.target.value)}
            autoComplete="off"
            placeholder={form.driver === 'sqlserver' && form.sqlAuth === 'windows' ? 'HOST\\user' : undefined}
          />
        </Field>
      )}
      {needsCredentials(form) && <Field label={t('connections.general.password')}>
        <Space.Compact style={{ width: '100%' }}>
          <Input.Password
            value={form.password}
            onChange={(e) => set('password', e.target.value)}
            autoComplete="new-password"
            placeholder={editingId ? t('connections.general.passwordKeepPlaceholder') : undefined}
          />
        </Space.Compact>
        <Checkbox checked={form.savePassword} onChange={(e) => set('savePassword', e.target.checked)} style={{ marginTop: 4 }}>
          {t('connections.general.savePassword')}
        </Checkbox>
      </Field>}
      <Field
        label={
          oceanbaseOracle
            ? t('connections.obOracle.schema')
            : form.product === 'oceanbase' ? t('connections.oceanbase.databaseOrSchema') : databaseLabel(form.driver)
        }
        error={errors.database}
      >
        {supportsDatabaseList(form) ? (
          <DatabaseInput form={form} editingId={editingId} onChange={(v) => set('database', v)} />
        ) : (
          <Input
            value={form.database}
            onChange={(e) => set('database', e.target.value)}
            placeholder={
              oceanbaseOracle
                ? t('connections.obOracle.schemaPlaceholder')
                : form.driver === 'oracle'
                  ? t('connections.general.oracleServicePlaceholder')
                  : form.driver === 'db2'
                    ? 'SAMPLE'
                    : form.driver === 'h2' ? t('connections.h2.databasePlaceholder') : t('connections.general.optional')
            }
          />
        )}
      </Field>
      <Field label={t('connections.general.environment')} error={errors.environment}>
        <Radio.Group
          optionType="button"
          value={form.environment}
          onChange={(e) => set('environment', e.target.value)}
          options={ENVS.map((value) => ({ value, label: t(`connections.env.${value}`) }))}
        />
        {form.environment === 'prod' && (
          <div className="muted" style={{ marginTop: 4 }}>
            {t('connections.general.prodHint')}
          </div>
        )}
      </Field>
    </>
  )

  const tls = supportsTls(form.driver) && form.product !== 'goldendb' ? (
    <>
      <Field label={t('connections.tls.mode')}>
        <Radio.Group
          value={form.tls}
          onChange={(e) => set('tls', e.target.value)}
          options={[
            { value: 'disable', label: t('connections.tls.disable') },
            { value: 'require', label: t('connections.tls.require') },
            { value: 'verify', label: t('connections.tls.verify') },
            ...(form.driver === 'sqlserver' ? [{ value: 'none', label: t('connections.tls.none') }] : []),
          ]}
        />
        {form.tls === 'none' && (
          <div className="muted" style={{ marginTop: 4 }}>
            {t('connections.tls.noneHint')}
          </div>
        )}
      </Field>
      {form.tls === 'verify' && (
        <Field label={t('connections.tls.ca')}>
          <Input value={form.tlsCa} onChange={(e) => set('tlsCa', e.target.value)} placeholder={t('connections.tls.caPlaceholder')} />
        </Field>
      )}
      {form.driver === 'sqlserver' && (
        <Field label={t('connections.sqlserver.trustCert')}>
          <Checkbox checked={form.trustCert} onChange={(e) => set('trustCert', e.target.checked)}>
            {t('connections.sqlserver.trustCertHint')}
          </Checkbox>
        </Field>
      )}
    </>
  ) : (
    <Alert type="info" showIcon title={t('connections.tls.unsupported', { driver: form.product === 'goldendb' ? 'GoldenDB' : driverLabel(form.driver) })} />
  )

  const forgetHostKey = async () => {
    try {
      await api.forgetSshHostKey(form.sshHost.trim(), form.sshPort)
      message.success(t('connections.ssh.forgot'))
    } catch (e) {
      message.error((e as Error).message)
    }
  }

  const ssh = (
    <>
      <Field label={t('connections.ssh.via')}>
        <Radio.Group
          value={form.ssh ? 'ssh' : form.proxy === 'none' ? 'direct' : form.proxy}
          onChange={(e) => {
            const v = e.target.value as 'direct' | 'ssh' | 'socks5' | 'http'
            setForm((f) => ({
              ...f,
              ssh: v === 'ssh',
              proxy: v === 'socks5' || v === 'http' ? v : 'none',
              // 换了代理类型而端口还是另一种的默认值时，跟着换
              proxyPort: v === 'http' && f.proxyPort === 1080 ? 8080 : v === 'socks5' && f.proxyPort === 8080 ? 1080 : f.proxyPort,
            }))
          }}
          options={[
            { value: 'direct', label: t('connections.ssh.direct') },
            { value: 'ssh', label: t('connections.ssh.enable') },
            { value: 'socks5', label: t('connections.ssh.socks5') },
            { value: 'http', label: t('connections.ssh.http') },
          ]}
        />
      </Field>
      {!form.ssh && form.proxy !== 'none' && (
        <>
          <Field label={t('connections.ssh.proxyHostPort')} error={errors.proxyHost ?? errors.proxyPort}>
            <Space.Compact style={{ width: '100%' }}>
              <Input value={form.proxyHost} onChange={(e) => set('proxyHost', e.target.value)} placeholder="proxy.example.com" />
              <InputNumber style={{ width: 110 }} min={1} max={65535} value={form.proxyPort} onChange={(v) => set('proxyPort', v ?? 0)} />
            </Space.Compact>
          </Field>
          <Field label={t('connections.ssh.user')}>
            <Input value={form.proxyUser} onChange={(e) => set('proxyUser', e.target.value)} placeholder={t('connections.general.optional')} autoComplete="off" />
          </Field>
          <Field label={t('connections.general.password')}>
            <Input.Password
              value={form.sshSecret}
              onChange={(e) => set('sshSecret', e.target.value)}
              autoComplete="new-password"
              placeholder={editingId ? t('connections.general.passwordKeepPlaceholder') : t('connections.general.optional')}
            />
          </Field>
        </>
      )}
      {form.ssh && (
        <>
          <Field label={t('connections.ssh.hostPort')} error={errors.sshHost ?? errors.sshPort}>
            <Space.Compact style={{ width: '100%' }}>
              <Input value={form.sshHost} onChange={(e) => set('sshHost', e.target.value)} placeholder="jump.example.com" />
              <InputNumber style={{ width: 110 }} min={1} max={65535} value={form.sshPort} onChange={(v) => set('sshPort', v ?? 0)} />
            </Space.Compact>
          </Field>
          <Field label={t('connections.ssh.user')} error={errors.sshUser}>
            <Input value={form.sshUser} onChange={(e) => set('sshUser', e.target.value)} autoComplete="off" />
          </Field>
          <Field label={t('connections.ssh.auth')}>
            <Radio.Group
              value={form.sshAuth}
              onChange={(e) => set('sshAuth', e.target.value)}
              options={[
                { value: 'password', label: t('connections.ssh.authPassword') },
                // 私钥文件在服务端机器上读，浏览器版不提供
                { value: 'key', label: t('connections.ssh.authKey'), disabled: !desktop && form.sshAuth !== 'key' },
              ]}
            />
            {!desktop && <div className="muted" style={{ marginTop: 4 }}>{t('connections.ssh.keyDesktopOnly')}</div>}
          </Field>
          {form.sshAuth === 'key' && (
            <Field label={t('connections.ssh.keyFile')} error={errors.sshKey}>
              <Space.Compact style={{ width: '100%' }}>
                <Input value={form.sshKey} onChange={(e) => set('sshKey', e.target.value)} placeholder={t('connections.ssh.keyPlaceholder')} />
                {desktop && (
                  <Button
                    onClick={async () => {
                      const path = await desktop!.openDialog([{ name: t('connections.sqlite.allFiles'), extensions: ['*'] }], splitFilePath(form.sshKey))
                      if (path) set('sshKey', path)
                    }}
                  >
                    {t('connections.sqlite.choose')}
                  </Button>
                )}
              </Space.Compact>
            </Field>
          )}
          <Field label={form.sshAuth === 'key' ? t('connections.ssh.passphrase') : t('connections.general.password')}>
            <Input.Password
              value={form.sshSecret}
              onChange={(e) => set('sshSecret', e.target.value)}
              autoComplete="new-password"
              placeholder={editingId ? t('connections.general.passwordKeepPlaceholder') : form.sshAuth === 'key' ? t('connections.general.optional') : undefined}
            />
          </Field>
          <Field label={t('connections.ssh.hostKey')}>
            <Space>
              <span className="muted">{t('connections.ssh.hostKeyHint')}</span>
              <Button size="small" disabled={!form.sshHost.trim()} onClick={forgetHostKey}>
                {t('connections.ssh.forget')}
              </Button>
            </Space>
          </Field>
        </>
      )}
    </>
  )

  // 生产连接打开样例数据要再确认
  const aiView = useAiConfig().data
  const setAiSamples = (on: boolean) => {
    if (on && form.environment === 'prod') {
      modal.confirm({
        title: t('connections.ai.samplesProdTitle'),
        content: t('connections.ai.samplesProdContent'),
        onOk: () => set('aiSamples', true),
      })
    } else set('aiSamples', on)
  }

  const advanced = (
    <>
      {!isFileDb(form.driver) && (
        <Field label={t('connections.advanced.timeout')} error={errors.timeoutSecs}>
          <InputNumber min={1} max={600} value={form.timeoutSecs} onChange={(v) => set('timeoutSecs', v ?? 0)} />
        </Field>
      )}
      {form.driver === 'oracle' && form.product !== 'oceanbase_oracle' && (
        <Field label={t('connections.client.label')}>
          <Segmented
            value={form.client}
            onChange={(v) => set('client', v as ClientKind)}
            options={(['native', 'jdbc'] as const).map((value) => ({ value, label: t(`connections.client.${value}`) }))}
          />
        </Field>
      )}
      {form.driver === 'h2' && (
        <Field label={t('connections.client.dir')}>
          <Input value={form.jdbcDir} onChange={(e) => set('jdbcDir', e.target.value)} placeholder={t('connections.h2.dirPlaceholder')} />
        </Field>
      )}
      {usesJdbc(form) && (
        <Field label={t('connections.client.dir')}>
          <Input value={form.jdbcDir} onChange={(e) => set('jdbcDir', e.target.value)} placeholder={t(form.product === 'goldendb' ? 'connections.client.goldendbDirPlaceholder' : 'connections.client.dirPlaceholder')} />
        </Field>
      )}
      {form.driver === 'informix' && (
        <Field label="DB_LOCALE">
          <Input value={form.dbLocale} onChange={(e) => set('dbLocale', e.target.value)} placeholder="zh_CN.utf8" />
        </Field>
      )}
      {form.driver === 'sqlserver' && (
        <Field label={t('connections.sqlserver.instance')}>
          <Input value={form.instance} onChange={(e) => set('instance', e.target.value)} placeholder={t('connections.sqlserver.instancePlaceholder')} />
        </Field>
      )}
      {form.driver === 'oracle' && form.product !== 'oceanbase_oracle' && (
        <Field label="SID">
          <Input value={form.oracleSid} onChange={(e) => set('oracleSid', e.target.value)} placeholder={t('connections.advanced.sidPlaceholder')} />
        </Field>
      )}
      {aiView?.configurable && (
        <Field label="AI">
          <Space orientation="vertical" size={2}>
            {aiView.samples_allowed && (
              <Checkbox checked={form.aiSamples} onChange={(e) => setAiSamples(e.target.checked)}>
                {t('connections.ai.samples')}
              </Checkbox>
            )}
            <Checkbox checked={form.mcpAccess} onChange={(e) => set('mcpAccess', e.target.checked)}>
              {t('connections.ai.mcp')}
            </Checkbox>
            <span className="muted" style={{ fontSize: 12 }}>
              {t('connections.ai.hint')}
            </span>
          </Space>
        </Field>
      )}
      <Field label={t('connections.advanced.color')}>
        <Input value={form.color} onChange={(e) => set('color', e.target.value)} placeholder={t('connections.advanced.colorPlaceholder')} />
      </Field>
      <Field label={t('connections.advanced.extra')} error={errors.extra}>
        <Input.TextArea rows={3} value={form.extra} onChange={(e) => set('extra', e.target.value)} placeholder={t('connections.advanced.extraPlaceholder')} />
      </Field>
    </>
  )

  return (
    <Modal
      open={connectionDialog !== null}
      title={editingId ? t('connections.dialog.titleEdit') : t('connections.dialog.titleNew')}
      width={760}
      // 窗口矮时（如浏览器版开在小屏上）对话框整体留在窗口里，内容区自己滚动
      centered
      styles={{ body: { maxHeight: 'calc(100vh - 160px)', overflowY: 'auto', overflowX: 'hidden' } }}
      onCancel={closeConnection}
      destroyOnHidden
      footer={
        <div className="row" style={{ gap: 8 }}>
          <Button icon={<IconPlug size={14} />} loading={busy === 'test'} onClick={test}>
            {t('connections.dialog.test')}
          </Button>
          <span className="grow" />
          <Button onClick={closeConnection}>{t('connections.dialog.cancel')}</Button>
          <Button type="primary" loading={busy === 'save'} onClick={save}>
            {t('connections.dialog.save')}
          </Button>
        </div>
      }
    >
      <div className="row" style={{ alignItems: 'stretch', minHeight: 430 }}>
        {/* 产品越来越多：列表固定高度、单独滚动，顶上可搜索；说明放到右边表单顶部 */}
        <div style={{ width: 170, height: 430, display: 'flex', flexDirection: 'column', borderRight: '1px solid var(--border)', paddingRight: 8, marginRight: 16 }}>
          <Input
            size="small"
            allowClear
            prefix={<IconSearch size={14} />}
            placeholder={t('connections.dialog.searchProduct')}
            value={productQuery}
            onChange={(e) => setProductQuery(e.target.value)}
            onPressEnter={() => {
              const first = shownGroups[0]?.products[0]
              if (first) setForm((f) => (listedProduct(f.product) === first.id ? f : switchProduct(f, first.id)))
            }}
            style={{ marginBottom: 4, flex: 'none' }}
          />
          <div style={{ flex: 1, overflowY: 'auto' }}>
          {shownGroups.length === 0 && <div className="muted" style={{ padding: '8px 10px' }}>{t('connections.dialog.noProduct')}</div>}
          {shownGroups.map((g) => (
            <div key={g.key}>
              <div className="product-group">{t(`connections.dialog.group.${g.key}`)}</div>
              {g.products.map((p) => (
                <div
                  key={p.id}
                  className="row"
                  // 已识别为 OceanBase Oracle 模式租户的连接，点 OceanBase 时保持原配置
                  onClick={() => setForm((f) => (listedProduct(f.product) === p.id ? f : switchProduct(f, p.id)))}
                  style={{
                    gap: 8,
                    padding: '4px 10px',
                    borderRadius: 4,
                    cursor: 'pointer',
                    background: listedProduct(form.product) === p.id ? 'var(--sel)' : undefined,
                  }}
                >
                  <DbIcon driver={p.driver} variant={listIcon(p.id)} size={16} />
                  {listLabel(p.id)}
                </div>
              ))}
            </div>
          ))}
          </div>
        </div>
        <Form className="grow" layout="horizontal" labelCol={{ flex: '100px' }} labelAlign="left">
          <div className="muted" style={{ lineHeight: 1.5, marginBottom: 4 }}>
            {productNote(form.product) || driverNote(form.driver)}
          </div>
          <Tabs
            size="small"
            // 停在 SSL/TLS 页时换成本地文件库，这一页没有了，回到常规页（文件路径在那里）
            activeKey={(tab === 'tls' || tab === 'ssh') && hostlessForm(form) ? 'general' : tab}
            onChange={setTab}
            items={[
              { key: 'general', label: t('connections.dialog.tabGeneral'), children: general },
              // 本地文件库没有网络连接，不显示 SSL/TLS 页
              ...(hostlessForm(form)
                ? []
                : [
                    { key: 'tls', label: 'SSL/TLS', children: tls },
                    { key: 'ssh', label: t('connections.ssh.tab'), children: ssh },
                  ]),
              { key: 'advanced', label: t('connections.dialog.tabAdvanced'), children: advanced },
            ]}
          />
          {result &&
            ('ok' in result ? (
              <Alert
                type="success"
                showIcon
                icon={<IconCircleCheck size={16} />}
                title={t('connections.dialog.testOk', { server: serverText(result.ok), variant: result.ok.variant_name })}
                description={
                  (serverNotes(result.ok, form.product).length > 0 || result.ok.ssh_fingerprint) && (
                    <>
                      {serverNotes(result.ok, form.product).map((n) => (
                        <div key={n.text} style={n.warn ? { color: 'var(--warn)' } : undefined}>
                          {n.text}
                        </div>
                      ))}
                      {result.ok.ssh_fingerprint && (
                        <div className="muted">{t('connections.ssh.fingerprint', { fp: result.ok.ssh_fingerprint })}</div>
                      )}
                    </>
                  )
                }
              />
            ) : (
              <Alert type="error" showIcon title={result.error} />
            ))}
        </Form>
      </div>
    </Modal>
  )
}
