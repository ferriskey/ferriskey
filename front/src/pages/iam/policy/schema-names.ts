const COMMENT = /\/\/[^\n]*/g
const ACTIONS = /\baction\s+((?:"[^"]*"|\w+)(?:\s*,\s*(?:"[^"]*"|\w+))*)/g
const ENTITIES = /\bentity\s+(\w+(?:\s*,\s*\w+)*)/g

const namesIn = (source: string, declaration: RegExp) =>
  [...source.replace(COMMENT, '').matchAll(declaration)].flatMap((match) =>
    match[1].split(',').map((name) => name.trim().replace(/^"|"$/g, ''))
  )

/** The actions a Cedar schema declares, to suggest them. The server stays the judge. */
export const actionsOf = (source: string) => namesIn(source, ACTIONS)

/** The entity types a Cedar schema declares, with their namespace. */
export const entityTypesOf = (namespace: string, source: string) =>
  namesIn(source, ENTITIES).map((name) => `${namespace}::${name}`)
