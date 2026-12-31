const NAMESPACE = /^[A-Za-z_]\w*(?:::[A-Za-z_]\w*)*$/
const RESERVED = /^FerrisKey(?:::|$)/

export const isSchemaNamespace = (value: string) => NAMESPACE.test(value) && !RESERVED.test(value)
