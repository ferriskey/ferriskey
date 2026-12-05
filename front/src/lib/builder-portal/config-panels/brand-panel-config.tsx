import { useState, type ChangeEvent } from 'react'
import type { BuilderNode } from '../../builder-core'
import {
  LOGO_MIME_TYPES,
  MAX_HEADING_CHARS,
  MAX_ITEMS,
  MAX_ITEM_CHARS,
  MAX_LINKS,
  MAX_LINK_LABEL_CHARS,
  MAX_LINK_URL_CHARS,
  MAX_LOGO_ALT_CHARS,
  MAX_LOGO_BYTES,
  PLACEMENTS,
  isLogoDataUri,
  isSafeLinkUrl,
} from '../brand-panel'
import { ConfigSection } from './config-section'
import { SelectField, TextField } from './shared-fields'

type PropsUpdate = (props: Record<string, unknown>) => void

type LinkRow = { label: string; url: string }

type SectionProps = { node: BuilderNode; update: PropsUpdate }

const LOGO_ACCEPT = LOGO_MIME_TYPES.join(',')
const LOGO_TOO_LARGE = 'Logo is too large (128 KB maximum).'
const LOGO_BAD_TYPE = 'Logo must be a PNG, JPEG, WebP or SVG image.'
const LOGO_READ_FAILED = 'The file could not be read.'
const URL_HINT = 'Use an https:// address or a path starting with /.'
const ALT_REQUIRED = 'Describe the logo: it is not shown without an alt text.'
const BUTTON_CLASS = 'h-7 rounded border border-border px-2 text-[11px] disabled:opacity-50'
const MESSAGE_CLASS = 'text-[11px] text-destructive'
const PLACEMENT_LABELS: Record<(typeof PLACEMENTS)[number], string> = {
  start: 'Start',
  end: 'End',
  top: 'Top',
}

function readStrings(value: unknown): string[] {
  return Array.isArray(value) ? value.map((entry) => (typeof entry === 'string' ? entry : '')) : []
}

function readRows(value: unknown): LinkRow[] {
  if (!Array.isArray(value)) return []
  return value.map((entry) => {
    const row = (typeof entry === 'object' && entry !== null ? entry : {}) as Record<string, unknown>
    return {
      label: typeof row.label === 'string' ? row.label : '',
      url: typeof row.url === 'string' ? row.url : '',
    }
  })
}

function replaceAt<T>(list: T[], index: number, value: T): T[] {
  return list.map((entry, i) => (i === index ? value : entry))
}

function removeAt<T>(list: T[], index: number): T[] {
  return list.filter((_, i) => i !== index)
}

function LogoSection({ node, update }: SectionProps) {
  const [error, setError] = useState<string | null>(null)
  const logo = typeof node.props.logo === 'string' ? node.props.logo : ''
  const alt = typeof node.props.logoAlt === 'string' ? node.props.logoAlt : ''

  const onFile = (event: ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0]
    event.target.value = ''
    if (!file) return
    const reader = new FileReader()
    reader.onerror = () => setError(LOGO_READ_FAILED)
    reader.onload = () => {
      const result = typeof reader.result === 'string' ? reader.result : ''
      if (result.length > MAX_LOGO_BYTES) return setError(LOGO_TOO_LARGE)
      if (!isLogoDataUri(result)) return setError(LOGO_BAD_TYPE)
      setError(null)
      update({ logo: result })
    }
    reader.readAsDataURL(file)
  }

  return (
    <ConfigSection title='Logo'>
      <input type='file' accept={LOGO_ACCEPT} onChange={onFile} className='w-full text-[11px]' />
      {error && <p className={MESSAGE_CLASS}>{error}</p>}
      {logo !== '' && (
        <button
          type='button'
          className={BUTTON_CLASS}
          onClick={() => {
            setError(null)
            update({ logo: '' })
          }}
        >
          Remove logo
        </button>
      )}
      <TextField
        label='Logo alt'
        value={node.props.logoAlt as string | undefined}
        onChange={(v) => update({ logoAlt: v.slice(0, MAX_LOGO_ALT_CHARS) })}
      />
      {logo !== '' && alt.trim() === '' && <p className={MESSAGE_CLASS}>{ALT_REQUIRED}</p>}
    </ConfigSection>
  )
}

function ItemsSection({ node, update }: SectionProps) {
  const items = readStrings(node.props.items)
  return (
    <ConfigSection title='Points'>
      {items.map((item, index) => (
        <div key={index} className='flex items-center gap-1'>
          <div className='min-w-0 flex-1'>
            <TextField
              label={`Point ${index + 1}`}
              value={item}
              onChange={(v) => update({ items: replaceAt(items, index, v.slice(0, MAX_ITEM_CHARS)) })}
            />
          </div>
          <button
            type='button'
            className={BUTTON_CLASS}
            aria-label={`Remove point ${index + 1}`}
            onClick={() => update({ items: removeAt(items, index) })}
          >
            Remove
          </button>
        </div>
      ))}
      <button
        type='button'
        className={BUTTON_CLASS}
        disabled={items.length >= MAX_ITEMS}
        onClick={() => update({ items: [...items, ''] })}
      >
        Add point
      </button>
    </ConfigSection>
  )
}

function LinksSection({ node, update }: SectionProps) {
  const links = readRows(node.props.links)
  return (
    <ConfigSection title='Links'>
      {links.map((link, index) => (
        <div key={index} className='flex flex-col gap-1'>
          <TextField
            label='Label'
            value={link.label}
            onChange={(v) =>
              update({ links: replaceAt(links, index, { ...link, label: v.slice(0, MAX_LINK_LABEL_CHARS) }) })
            }
          />
          <TextField
            label='URL'
            value={link.url}
            onChange={(v) =>
              update({ links: replaceAt(links, index, { ...link, url: v.slice(0, MAX_LINK_URL_CHARS) }) })
            }
          />
          {link.url !== '' && !isSafeLinkUrl(link.url) && <p className={MESSAGE_CLASS}>{URL_HINT}</p>}
          <button
            type='button'
            className={BUTTON_CLASS}
            aria-label={`Remove link ${index + 1}`}
            onClick={() => update({ links: removeAt(links, index) })}
          >
            Remove link
          </button>
        </div>
      ))}
      <button
        type='button'
        className={BUTTON_CLASS}
        disabled={links.length >= MAX_LINKS}
        onClick={() => update({ links: [...links, { label: '', url: '' }] })}
      >
        Add link
      </button>
    </ConfigSection>
  )
}

export function BrandPanelConfig({ node, update }: SectionProps) {
  return (
    <>
      <LogoSection node={node} update={update} />
      <ConfigSection title='Content'>
        <TextField
          label='Heading'
          value={node.props.heading as string | undefined}
          onChange={(v) => update({ heading: v.slice(0, MAX_HEADING_CHARS) })}
        />
        <SelectField
          label='Placement'
          value={node.props.placement as string | undefined}
          options={PLACEMENTS.map((value) => ({ label: PLACEMENT_LABELS[value], value }))}
          onChange={(v) => update({ placement: v })}
          allowEmpty={false}
        />
      </ConfigSection>
      <ItemsSection node={node} update={update} />
      <LinksSection node={node} update={update} />
    </>
  )
}
