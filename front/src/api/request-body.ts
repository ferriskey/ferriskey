export interface EncodedRequestBody {
  body: BodyInit
  contentType: string | null
}

const FORM_URL = 'form-url'

const isEncoded = (body: unknown): body is BodyInit =>
  typeof body === 'string' ||
  body instanceof URLSearchParams ||
  body instanceof FormData ||
  body instanceof Blob ||
  body instanceof ArrayBuffer

const formFields = (body: object) => {
  const fields = new URLSearchParams()

  for (const [name, value] of Object.entries(body)) {
    for (const item of Array.isArray(value) ? value : [value]) {
      if (item != null) fields.append(name, String(item))
    }
  }

  return fields
}

export const encodeRequestBody = (body: unknown, requestFormat: string): EncodedRequestBody => {
  if (isEncoded(body)) return { body, contentType: null }

  if (requestFormat === FORM_URL && body !== null && typeof body === 'object') {
    return { body: formFields(body), contentType: null }
  }

  return { body: JSON.stringify(body), contentType: 'application/json' }
}
