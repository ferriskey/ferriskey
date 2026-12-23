export type RuntimeVisibility = {
  runtime?: boolean
  hideSignInLink?: boolean
  passkeyEnabled?: boolean
}

export function isHiddenAtRuntime(blockType: string, options: RuntimeVisibility): boolean {
  if (!options.runtime) return false
  if (blockType === 'back_to_login_link') return options.hideSignInLink === true
  if (blockType === 'passkey_button') return options.passkeyEnabled !== true
  return false
}
