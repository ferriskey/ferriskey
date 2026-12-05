import type { CSSProperties } from 'react'

export const MAX_LOGO_BYTES = 131072
export const MAX_ITEMS = 6
export const MAX_LINKS = 4
export const MAX_HEADING_CHARS = 120
export const MAX_ITEM_CHARS = 160
export const MAX_LINK_LABEL_CHARS = 40
export const MAX_LINK_URL_CHARS = 2048
export const MAX_LOGO_ALT_CHARS = 120
export const LOGO_MIME_TYPES = ['image/png', 'image/jpeg', 'image/webp', 'image/svg+xml'] as const
export const PLACEMENTS = ['start', 'end', 'top'] as const

export type BrandPlacement = (typeof PLACEMENTS)[number]

export type BrandPanel = {
  logo: { src: string; alt: string } | null
  heading: string
  items: string[]
  links: { label: string; url: string }[]
  placement: BrandPlacement
}

const BASE64_PAYLOAD = /^[A-Za-z0-9+/]+={0,2}$/
const BLANK_OR_BACKSLASH = /[\s\\]/
const DELETE_CODE = 0x7f
const LAST_C1_CODE = 0x9f
const FIRST_PRINTABLE_CODE = 0x20
const HTTPS_PREFIX = 'https://'
const DATA_PREFIX = 'data:'
const BASE64_MARKER = ';base64,'

function hasControlChar(text: string): boolean {
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index)
    if (code < FIRST_PRINTABLE_CODE || (code >= DELETE_CODE && code <= LAST_C1_CODE)) return true
  }
  return false
}

export function isSafeLinkUrl(url: string): boolean {
  if (url.length === 0 || url.length > MAX_LINK_URL_CHARS) return false
  if (BLANK_OR_BACKSLASH.test(url) || hasControlChar(url)) return false
  if (url.startsWith(HTTPS_PREFIX)) return url.length > HTTPS_PREFIX.length
  return url.startsWith('/') && !url.startsWith('//')
}

export function isLogoDataUri(value: string): boolean {
  if (value.length > MAX_LOGO_BYTES || !value.startsWith(DATA_PREFIX)) return false
  const markerAt = value.indexOf(BASE64_MARKER)
  if (markerAt < 0) return false
  const mime = value.slice(DATA_PREFIX.length, markerAt)
  const payload = value.slice(markerAt + BASE64_MARKER.length)
  return (LOGO_MIME_TYPES as readonly string[]).includes(mime) && BASE64_PAYLOAD.test(payload)
}

export function placementStyle(placement: BrandPlacement): CSSProperties {
  switch (placement) {
    case 'end':
      return { order: 1 }
    case 'top':
      return { order: -1, gridColumn: '1 / -1', flexBasis: '100%' }
    default:
      return { order: -1 }
  }
}

export function isBrandPanelEmpty(panel: BrandPanel): boolean {
  return !panel.logo && panel.heading === '' && panel.items.length === 0 && panel.links.length === 0
}

export function panelSurfaceStyle(): CSSProperties {
  return {
    backgroundColor: 'var(--fk-color-widget-bg, #ffffff)',
    color: 'var(--fk-color-body-text, #1e212a)',
    borderRadius: 'var(--fk-radius-widget, 12px)',
    padding: 'var(--fk-spacing-widget-padding, 32px)',
  }
}

function readText(value: unknown, maxChars: number): string {
  return typeof value === 'string' && value.trim().length > 0 ? value.slice(0, maxChars) : ''
}

function readLogo(props: Record<string, unknown>): BrandPanel['logo'] {
  const src = props.logo
  const alt = readText(props.logoAlt, MAX_LOGO_ALT_CHARS)
  if (typeof src !== 'string' || !isLogoDataUri(src) || alt === '') return null
  return { src, alt }
}

function readItems(value: unknown): string[] {
  if (!Array.isArray(value)) return []
  return value
    .map((item) => readText(item, MAX_ITEM_CHARS))
    .filter((item) => item !== '')
    .slice(0, MAX_ITEMS)
}

function readLink(value: unknown): BrandPanel['links'][number] | null {
  if (typeof value !== 'object' || value === null) return null
  const { label, url } = value as Record<string, unknown>
  const text = readText(label, MAX_LINK_LABEL_CHARS)
  if (text === '' || typeof url !== 'string' || !isSafeLinkUrl(url)) return null
  return { label: text, url }
}

function readLinks(value: unknown): BrandPanel['links'] {
  if (!Array.isArray(value)) return []
  const links: BrandPanel['links'] = []
  for (const entry of value) {
    const link = readLink(entry)
    if (link) links.push(link)
    if (links.length === MAX_LINKS) break
  }
  return links
}

function readPlacement(value: unknown): BrandPlacement {
  return (PLACEMENTS as readonly unknown[]).includes(value) ? (value as BrandPlacement) : 'start'
}

export function readBrandPanel(props: Record<string, unknown>): BrandPanel {
  return {
    logo: readLogo(props),
    heading: readText(props.heading, MAX_HEADING_CHARS),
    items: readItems(props.items),
    links: readLinks(props.links),
    placement: readPlacement(props.placement),
  }
}
