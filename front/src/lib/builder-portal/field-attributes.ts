import type { InputHTMLAttributes } from 'react'

export const FORM_ERROR_ID = 'fk-form-error'

type FieldAttributes = Pick<
  InputHTMLAttributes<HTMLInputElement>,
  'aria-invalid' | 'aria-describedby' | 'autoCapitalize' | 'autoCorrect' | 'spellCheck'
>

const VERBATIM_FIELDS: ReadonlySet<string> = new Set([
  'email_input',
  'username_input',
  'password_input',
  'password_confirm_input',
])

const VERBATIM: FieldAttributes = { autoCapitalize: 'none', autoCorrect: 'off', spellCheck: false }
const IN_ERROR: FieldAttributes = { 'aria-invalid': true, 'aria-describedby': FORM_ERROR_ID }

export function fieldAttributes(type: string, formError: string | null | undefined): FieldAttributes {
  return {
    ...(VERBATIM_FIELDS.has(type) ? VERBATIM : {}),
    ...(formError ? IN_ERROR : {}),
  }
}
