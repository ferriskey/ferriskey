export type Rgb = { r: number; g: number; b: number }

const MIN_READABLE_CONTRAST = 4.5
const MUTED_SHARES = [0.6, 0.65, 0.7, 0.75, 0.8, 0.85, 0.9, 0.95]

const OPAQUE = String.raw`(?:\s*[,/]\s*(?:1(?:\.0+)?|100%))?`
const SEPARATOR = String.raw`\s*[,\s]\s*`
const HEX = /^#([0-9a-f]{3}|[0-9a-f]{6})$/i
const RGB = new RegExp(
  String.raw`^rgba?\(\s*(\d{1,3})${SEPARATOR}(\d{1,3})${SEPARATOR}(\d{1,3})${OPAQUE}\s*\)$`,
  'i',
)
const HSL = new RegExp(
  String.raw`^hsla?\(\s*(-?\d+(?:\.\d+)?)(?:deg)?${SEPARATOR}(\d+(?:\.\d+)?)%${SEPARATOR}(\d+(?:\.\d+)?)%${OPAQUE}\s*\)$`,
  'i',
)

function parseHex(value: string): Rgb | null {
  const match = HEX.exec(value)
  if (!match) return null

  const digits = match[1].length === 3 ? [...match[1]].map((digit) => digit + digit).join('') : match[1]
  return {
    r: Number.parseInt(digits.slice(0, 2), 16),
    g: Number.parseInt(digits.slice(2, 4), 16),
    b: Number.parseInt(digits.slice(4, 6), 16),
  }
}

function parseRgb(value: string): Rgb | null {
  const match = RGB.exec(value)
  if (!match) return null

  const [r, g, b] = match.slice(1, 4).map(Number)
  if (r > 255 || g > 255 || b > 255) return null
  return { r, g, b }
}

function parseHsl(value: string): Rgb | null {
  const match = HSL.exec(value)
  if (!match) return null

  const saturation = Number(match[2]) / 100
  const lightness = Number(match[3]) / 100
  if (saturation > 1 || lightness > 1) return null

  const sector = (((Number(match[1]) % 360) + 360) % 360) / 60
  const chroma = (1 - Math.abs(2 * lightness - 1)) * saturation
  const second = chroma * (1 - Math.abs((sector % 2) - 1))
  const floor = lightness - chroma / 2
  const channels = [
    [chroma, second, 0],
    [second, chroma, 0],
    [0, chroma, second],
    [0, second, chroma],
    [second, 0, chroma],
    [chroma, 0, second],
  ][Math.floor(sector)]

  const [r, g, b] = channels.map((channel) => Math.round((channel + floor) * 255))
  return { r, g, b }
}

export function parseColor(value: string): Rgb | null {
  const color = value.trim()
  return parseHex(color) ?? parseRgb(color) ?? parseHsl(color)
}

function linear(channel: number): number {
  const share = channel / 255
  return share <= 0.03928 ? share / 12.92 : ((share + 0.055) / 1.055) ** 2.4
}

function luminance({ r, g, b }: Rgb): number {
  return 0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

export function contrastRatio(first: Rgb, second: Rgb): number {
  const [darker, lighter] = [luminance(first), luminance(second)].sort((a, b) => a - b)
  return (lighter + 0.05) / (darker + 0.05)
}

function mix(ink: Rgb, paper: Rgb, inkShare: number): Rgb {
  const blend = (from: number, to: number) => Math.round(from * inkShare + to * (1 - inkShare))
  return { r: blend(ink.r, paper.r), g: blend(ink.g, paper.g), b: blend(ink.b, paper.b) }
}

function toHex({ r, g, b }: Rgb): string {
  return `#${[r, g, b].map((channel) => channel.toString(16).padStart(2, '0')).join('')}`
}

export function readableMutedColor(text: string, background: string): string {
  const ink = parseColor(text)
  const paper = parseColor(background)
  if (!ink || !paper) return text

  for (const inkShare of MUTED_SHARES) {
    const muted = mix(ink, paper, inkShare)
    if (contrastRatio(muted, paper) >= MIN_READABLE_CONTRAST) return toHex(muted)
  }
  return text
}
