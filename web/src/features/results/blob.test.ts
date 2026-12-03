import { describe, expect, it } from 'vitest'

import { isImage, sniff, toBase64 } from './blob'

const b = (...n: number[]) => new Uint8Array(n)

describe('二进制单元格', () => {
  it('按文件头认类型', () => {
    expect(sniff(b(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0))?.ext).toBe('png')
    expect(sniff(b(0xff, 0xd8, 0xff, 0xe0))?.mime).toBe('image/jpeg')
    expect(sniff(new TextEncoder().encode('RIFF\0\0\0\0WEBPVP8 '))?.ext).toBe('webp')
    expect(sniff(new TextEncoder().encode('%PDF-1.7'))?.ext).toBe('pdf')
    expect(isImage(new TextEncoder().encode('%PDF-1.7'))).toBe(false)
    expect(sniff(b(1, 2, 3))).toBeNull()
  })

  it('大数组转 base64 不爆栈', () => {
    const big = new Uint8Array(200_000).fill(65)
    expect(atob(toBase64(big)).length).toBe(200_000)
    expect(toBase64(b(1, 2, 3))).toBe('AQID')
  })
})
