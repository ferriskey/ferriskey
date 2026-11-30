const SAFE_NODE_ID = /^[A-Za-z0-9_-]{1,64}$/
const SAFE_VALUE_CHARACTERS = /^[A-Za-z0-9 #%(),.+*/_-]*$/
const CAMEL_TO_KEBAB = /[A-Z]/g

export function isSafeNodeId(id: unknown): id is string {
  return typeof id === 'string' && SAFE_NODE_ID.test(id)
}

/**
 * A breakpoint override is written into a stylesheet as text, so a value is
 * only emitted when it cannot end its own declaration: no brace, semicolon,
 * quote, comment or unbalanced parenthesis. The server applies the same rule
 * when a tree is saved (`ferriskey_domain::common::builder_tree`).
 */
export function isSafeCssValue(value: unknown): boolean {
  if (typeof value === 'number') return Number.isFinite(value)
  if (typeof value !== 'string') return false
  if (!SAFE_VALUE_CHARACTERS.test(value) || value.includes('/*')) return false

  let depth = 0
  for (const character of value) {
    if (character === '(') depth += 1
    if (character === ')') depth -= 1
    if (depth < 0) return false
  }
  return depth === 0
}

function cssKey(camel: string): string {
  return camel.replace(CAMEL_TO_KEBAB, (m) => `-${m.toLowerCase()}`)
}

function declarations(style: Record<string, unknown>): string {
  return Object.entries(style)
    .filter(([, v]) => v !== undefined && v !== '' && v !== null)
    .filter(([, v]) => isSafeCssValue(v))
    .map(([k, v]) => `${cssKey(k)}: ${v} !important;`)
    .join(' ')
}

export function breakpointRule(
  nodeId: unknown,
  minWidth: number,
  style: Record<string, unknown>,
): string | null {
  if (!isSafeNodeId(nodeId)) return null
  const body = declarations(style)
  if (!body) return null

  // We target both `data-fk-id` (the rendered block — what runtime hits)
  // and `data-sortable-id` (dnd-kit's wrapper that becomes the real
  // flex/grid item inside the editor canvas). Item-positioning props
  // (`order`, `align-self`, etc.) only take effect on the wrapper in the
  // editor; container props (`grid-template-columns`, `gap`, …) are
  // no-ops on the wrapper (no `display: grid` there), so emitting both
  // selectors is safe.
  return `@media (min-width: ${minWidth}px) { [data-fk-id="${nodeId}"], [data-sortable-id="${nodeId}"] { ${body} } }`
}
