export type PolicyEffect = 'permit' | 'forbid'

const LEADING_NOISE = /^(?:\s+|\/\/[^\n]*(?:\n|$)|@\w+(?:\s*\(\s*"(?:[^"\\]|\\.)*"\s*\))?)+/
const EFFECT = /^(permit|forbid)\b/

/** The effect a Cedar policy starts with, past its comments and annotations. */
export function effectOf(source: string): PolicyEffect | undefined {
  const match = EFFECT.exec(source.replace(LEADING_NOISE, ''))
  return match ? (match[1] as PolicyEffect) : undefined
}
