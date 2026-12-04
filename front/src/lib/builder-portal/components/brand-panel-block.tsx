import type { CSSProperties } from 'react'
import type { BuilderNode } from '../../builder-core'
import { panelSurfaceStyle, placementStyle, readBrandPanel, type BrandPanel } from '../brand-panel'

type BrandPanelBlockProps = {
  node: BuilderNode
  orderStyle: CSSProperties
  chromeStyle?: CSSProperties
  showPlaceholder?: boolean
}

const EMPTY_PLACEHOLDER = 'Brand panel: add a logo, heading, points or links'

const ROOT_STYLE: CSSProperties = {
  display: 'flex',
  flexDirection: 'column',
  gap: 'var(--fk-spacing-section-gap, 16px)',
  fontSize: 'var(--fk-font-base-size, 16px)',
  ...panelSurfaceStyle(),
}

const LOGO_STYLE: CSSProperties = { maxWidth: '100%', maxHeight: 64, objectFit: 'contain', alignSelf: 'flex-start' }

const HEADING_STYLE: CSSProperties = {
  margin: 0,
  fontSize: 'var(--fk-font-title-size, 24px)',
  fontWeight: 'var(--fk-font-title-weight, 600)' as CSSProperties['fontWeight'],
}

const LIST_STYLE: CSSProperties = {
  margin: 0,
  paddingLeft: 20,
  listStyleType: 'disc',
  display: 'flex',
  flexDirection: 'column',
  gap: 'var(--fk-spacing-field-gap, 8px)',
}

const NAV_STYLE: CSSProperties = {
  display: 'flex',
  flexWrap: 'wrap',
  gap: 'var(--fk-spacing-field-gap, 8px) 16px',
}

const LINK_STYLE: CSSProperties = {
  color: 'var(--fk-color-links, #635dff)',
  fontSize: 'var(--fk-font-link-size, 14px)',
  fontWeight: 'var(--fk-font-link-weight, 500)' as CSSProperties['fontWeight'],
  textDecoration: 'var(--fk-font-link-decoration, none)',
}

const HTTPS_PREFIX = 'https://'

function isEmpty(panel: BrandPanel): boolean {
  return !panel.logo && panel.heading === '' && panel.items.length === 0 && panel.links.length === 0
}

function PanelLinks({ links }: { links: BrandPanel['links'] }) {
  if (links.length === 0) return null
  return (
    <nav style={NAV_STYLE}>
      {links.map((link, index) => (
        <a
          key={`${index}-${link.url}`}
          href={link.url}
          rel='noopener noreferrer'
          target={link.url.startsWith(HTTPS_PREFIX) ? '_blank' : undefined}
          style={LINK_STYLE}
        >
          {link.label}
        </a>
      ))}
    </nav>
  )
}

function PanelBody({ panel }: { panel: BrandPanel }) {
  return (
    <>
      {panel.logo && <img src={panel.logo.src} alt={panel.logo.alt} style={LOGO_STYLE} />}
      {panel.heading !== '' && <h2 style={HEADING_STYLE}>{panel.heading}</h2>}
      {panel.items.length > 0 && (
        <ul style={LIST_STYLE}>
          {panel.items.map((item, index) => (
            <li key={`${index}-${item}`}>{item}</li>
          ))}
        </ul>
      )}
      <PanelLinks links={panel.links} />
    </>
  )
}

export function BrandPanelBlock({ node, orderStyle, chromeStyle, showPlaceholder }: BrandPanelBlockProps) {
  const panel = readBrandPanel(node.props)
  const style = { ...ROOT_STYLE, ...placementStyle(panel.placement), ...orderStyle, ...chromeStyle }
  return (
    <aside data-fk-id={node.id} style={style}>
      {isEmpty(panel) ? showPlaceholder && <span>{EMPTY_PLACEHOLDER}</span> : <PanelBody panel={panel} />}
    </aside>
  )
}
