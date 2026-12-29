export type LoginStep = 'credentials' | 'identifier' | 'password'

/**
 * Determine which form step to render on the login page.
 *
 * When realm password login is enabled, users see the classic single-step
 * username + password form (`credentials`). When disabled, the login page
 * switches to an identifier-first flow (`identifier` -> `password`) so only
 * holders of the break-glass exempt role are prompted for a password.
 */
export function resolveLoginStep(passwordLoginEnabled: boolean, identified: boolean): LoginStep {
  if (passwordLoginEnabled) return 'credentials'
  return identified ? 'password' : 'identifier'
}

export function canOfferMagicLink(
  magicLinkEnabled: boolean,
  passwordLoginEnabled: boolean
): boolean {
  return magicLinkEnabled && passwordLoginEnabled
}

export function canShowForgotPassword(
  forgotPasswordEnabled: boolean,
  step: LoginStep
): boolean {
  return forgotPasswordEnabled && step !== 'identifier'
}

export function canShowRegistration(
  userRegistrationEnabled: boolean,
  passwordLoginEnabled: boolean
): boolean {
  return userRegistrationEnabled && passwordLoginEnabled
}
