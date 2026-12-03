// 二进制单元格：认图片、另存为文件、从文件载入。

import type { Api } from '../../shared/api'
import { desktop } from '../../shared/shell'

const SIGNATURES: [string, string, number[]][] = [
  ['image/png', 'png', [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]],
  ['image/jpeg', 'jpg', [0xff, 0xd8, 0xff]],
  ['image/gif', 'gif', [0x47, 0x49, 0x46, 0x38]],
  ['image/bmp', 'bmp', [0x42, 0x4d]],
  ['application/pdf', 'pdf', [0x25, 0x50, 0x44, 0x46, 0x2d]],
  ['application/zip', 'zip', [0x50, 0x4b, 0x03, 0x04]],
]

/** 按文件头认出的类型；认不出为 null。 */
export function sniff(bytes: Uint8Array): { mime: string; ext: string } | null {
  // WebP：RIFF....WEBP
  if (bytes.length >= 12 && String.fromCharCode(...bytes.subarray(0, 4)) === 'RIFF' && String.fromCharCode(...bytes.subarray(8, 12)) === 'WEBP')
    return { mime: 'image/webp', ext: 'webp' }
  for (const [mime, ext, sig] of SIGNATURES) {
    if (bytes.length >= sig.length && sig.every((b, i) => bytes[i] === b)) return { mime, ext }
  }
  return null
}

export const isImage = (bytes: Uint8Array) => sniff(bytes)?.mime.startsWith('image/') ?? false

export function toBase64(bytes: Uint8Array): string {
  let s = ''
  for (let i = 0; i < bytes.length; i += 0x8000) s += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  return btoa(s)
}

/** 另存为：桌面程序弹保存对话框写到本机，浏览器下载。取消时返回 false。 */
export async function saveBytes(api: Api, bytes: Uint8Array, name: string): Promise<boolean> {
  if (desktop) {
    const path = await desktop.saveDialog(name, [])
    if (!path) return false
    await api.saveFile(path, bytes)
    return true
  }
  const a = document.createElement('a')
  a.href = URL.createObjectURL(new Blob([bytes as BlobPart]))
  a.download = name
  a.click()
  setTimeout(() => URL.revokeObjectURL(a.href), 1000)
  return true
}

/** 选一个文件读成字节；取消时为 null。 */
export function pickFileBytes(): Promise<{ name: string; bytes: Uint8Array } | null> {
  return new Promise((resolve) => {
    const input = document.createElement('input')
    input.type = 'file'
    input.onchange = async () => {
      const f = input.files?.[0]
      resolve(f ? { name: f.name, bytes: new Uint8Array(await f.arrayBuffer()) } : null)
    }
    input.addEventListener('cancel', () => resolve(null))
    input.click()
  })
}
