import type { Schemas } from '@/api/api.client'
import type { BuilderNode } from '../builder-core'

type PageType = Schemas.PortalPageType

const NEW_PASSWORD_PAGES: ReadonlySet<PageType> = new Set<PageType>(['register', 'reset_password'])

export function resolveAutoComplete(
  node: Pick<BuilderNode, 'type' | 'props'>,
  pageType?: PageType,
): string | undefined {
  switch (node.type) {
    case 'email_input':
      return pageType === 'login' ? 'username' : 'email'
    case 'username_input':
      return 'username'
    case 'password_input':
      return pageType !== undefined && NEW_PASSWORD_PAGES.has(pageType)
        ? 'new-password'
        : 'current-password'
    case 'password_confirm_input':
      return 'new-password'
    case 'first_name_input':
      return 'given-name'
    case 'last_name_input':
      return 'family-name'
    case 'totp_input':
      return 'one-time-code'
    default:
      return (node.props.autoComplete as string) || undefined
  }
}
