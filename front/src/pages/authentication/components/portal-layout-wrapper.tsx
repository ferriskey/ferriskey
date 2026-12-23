import type { CSSProperties, FormEvent, MouseEvent, ReactNode } from 'react'
import { useCallback, useEffect, useMemo, useState } from 'react'
import { useLocation, useNavigate, useParams } from 'react-router-dom'
import { toast } from 'sonner'
import {
  useGetActivePortalTheme,
  useGetPortalPageRequirements,
} from '@/api/portal-theme.api'
import { useGetPublicPortalLayout } from '@/api/portal-layouts.api'
import { useGetLoginSettings } from '@/api/realm.api'
import { useSetupOtp } from '@/api/trident.api'
import type { RouterParams } from '@/routes/router'
import type { BuilderNode } from '@/lib/builder-core'
import {
  BREAKPOINT_WIDTHS,
  generateBreakpointCss,
  treeToReactNode,
} from '@/lib/builder-portal'
import { collectRenderedTypes } from '@/lib/builder-portal/rendered-types'
import type { AccountChooserOptions } from '@/lib/builder-portal/components/account-list-block'
import {
  darkPaletteCssVars,
  mergeWithDefaults,
  ownSurfaceCss,
  ownSurfaceTheme,
  themeToCssVars,
  withDarkPalette,
} from '@/lib/portal-theme/theme'
import { useMediaQuery } from '@/hooks/use-media-query'
import type { Schemas } from '@/api/api.client'
import { useDevicePreview } from '@/api/device.api'
import { toConsentScopeList, useGetConsentRequest } from '@/api/consent.api'
import { authFlowSearch, hasAuthFlowClient } from '@/lib/auth-flow-query'
import { usePortalDocumentTitle } from '../hooks/use-portal-document-title'
import {
  usePortalPageSubmit,
  type MagicLinkVerifyOptions,
} from '../hooks/use-portal-page-submit'
import { usePasskeyAuth } from '../hooks/use-passkey-auth'
import {
  DeviceVerifyResult,
  DeviceVerifyShell,
} from '../ui/page-device-verify'

// Builder-authored pages have no "remember me" control yet.
const neverRemember = () => false

const FORM_ERROR_BANNER = ['form_error_banner']

const HIDDEN_BOOTSTRAP_STYLE: CSSProperties = {
  position: 'absolute',
  width: 0,
  height: 0,
  overflow: 'hidden',
  visibility: 'hidden',
  pointerEvents: 'none',
}

const VISIBLE_FALLBACK_STYLE: CSSProperties = {
  display: 'contents',
}

function parseTree(tree: unknown): BuilderNode[] {
  if (Array.isArray(tree)) {
    return tree as BuilderNode[]
  }
  if (tree && typeof tree === 'object' && Array.isArray((tree as { children?: unknown }).children)) {
    return (tree as { children: BuilderNode[] }).children
  }
  return []
}

function hasAllRequiredBlocks(tree: BuilderNode[], required: string[]): boolean {
  if (required.length === 0) return true
  const present = new Set<string>()
  collectRenderedTypes(tree, present)
  return required.every((type) => present.has(type))
}

// A layout without a `page-content` slot has nowhere to render the page,
// so it would produce a blank screen — treat it the same as "no layout"
// and fall back to the default hardcoded page.
function layoutHasPageContent(tree: BuilderNode[]): boolean {
  const present = new Set<string>()
  collectRenderedTypes(tree, present)
  return present.has('page-content')
}

interface Props {
  children: ReactNode
  pageType: Schemas.PortalPageType
  accountChooser?: AccountChooserOptions
  magicLinkVerify?: MagicLinkVerifyOptions
}

export function PortalLayoutWrapper({
  children,
  pageType,
  accountChooser,
  magicLinkVerify,
}: Props) {
  const { realm_name } = useParams<RouterParams>()
  const realm = realm_name ?? 'master'
  const { search } = useLocation()
  // Pulled separately from the auth feature so portal pages that don't render
  // the React `<PageLogin />` fallback still have the realm's configured
  // identity providers available to the `identity_providers` block.
  const { data: loginSettings, isLoading: isLoginSettingsLoading } = useGetLoginSettings({
    realm,
  })
  // Passed to every render of the tree: links keep the application's sign-in query, and "Email
  // verified" offers a sign-in only when that query names the client to sign in to.
  const flowOptions = {
    authFlowSearch: search,
    hideSignInLink: pageType === 'email_verified' && !hasAuthFlowClient(search),
    passkeyEnabled: loginSettings?.passkey_enabled,
    pageType,
  }

  const { data: activeData, isLoading: isThemeLoading } = useGetActivePortalTheme({
    realm,
    pageType,
  })
  // Device-verify only: the approved-state success screen is a separate
  // themeable page (`device_verified`). Fetch its tree alongside so we can
  // swap the hardcoded result for the admin's custom design once the user
  // approves. Enabled only on the device-verify page to avoid an extra call
  // everywhere else.
  const { data: verifiedData } = useGetActivePortalTheme({
    realm,
    pageType: 'device_verified',
    enabled: pageType === 'device_verify',
  })
  const layoutId = activeData?.layout_id
  const { data: layoutData, isLoading: isLayoutLoading } = useGetPublicPortalLayout({
    realm,
    layoutId: layoutId ?? '',
  })
  const { data: requirementsData, isLoading: isRequirementsLoading } =
    useGetPortalPageRequirements({ realm })
  const identityProviders = loginSettings?.identity_providers ?? []
  usePortalDocumentTitle(
    pageType,
    loginSettings ? { displayName: loginSettings.display_name, name: loginSettings.name } : null
  )

  // TOTP setup: when the user is mid-enrolment we need to fetch the QR
  // code + secret from the backend's setup endpoint. Only run the query
  // on the totp_setup page — every other page would waste a network call
  // and risk a 4xx outside of an enrolment flow.
  const { data: totpSetupData } = useSetupOtp({
    realm,
    enabled: pageType === 'totp_setup',
  })
  const deviceUserCode =
    pageType === 'device_verify'
      ? new URLSearchParams(
          typeof window === 'undefined' ? '' : window.location.search,
        ).get('user_code') ?? ''
      : ''
  const { data: devicePreviewData } = useDevicePreview({
    realm,
    userCode: deviceUserCode,
    enabled: pageType === 'device_verify' && deviceUserCode.length > 0,
  })
  const deviceConsent = useMemo(() => {
    if (pageType !== 'device_verify' || !devicePreviewData) return undefined
    return {
      clientName: devicePreviewData.client_name || devicePreviewData.client_id,
      scopes: devicePreviewData.scopes,
    }
  }, [pageType, devicePreviewData])

  const consentToken =
    pageType === 'consent'
      ? new URLSearchParams(
          typeof window === 'undefined' ? '' : window.location.search,
        ).get('consent_token') ?? ''
      : ''
  const { data: consentRequestData } = useGetConsentRequest({
    realm,
    consentToken,
    enabled: pageType === 'consent' && consentToken.length > 0,
  })
  const consent = useMemo(() => {
    if (pageType !== 'consent' || !consentRequestData) return undefined
    return {
      clientName: consentRequestData.client_name,
      defaultScopes: toConsentScopeList(consentRequestData.granted_by_default),
      optionalScopes: toConsentScopeList(consentRequestData.awaiting_decision),
    }
  }, [pageType, consentRequestData])

  const totpSetup = useMemo(
    () => {
      if (
        pageType === 'totp_setup' &&
        totpSetupData?.otpauth_url &&
        totpSetupData?.secret
      ) {
        return {
          otpauthUrl: totpSetupData.otpauth_url,
          secret: totpSetupData.secret,
        }
      }
      return undefined
    },
    [pageType, totpSetupData],
  )

  // Cache the *already-computed* CSS vars in localStorage keyed by realm
  // so a refresh can apply the realm's last-known theme instantly. The
  // pre-computed shape lets us read the same cache from a tiny inline
  // script in `index.html` that runs before React mounts — that script
  // applies the vars to `:root` before the browser paints, killing the
  // last ~50ms of flash that survived the React-side fallback alone.
  const cachedVars = useMemo(() => readCachedCssVars(realm), [realm])
  const isDarkScheme = useMediaQuery('(prefers-color-scheme: dark)')
  const tokens = useMemo(
    () =>
      activeData &&
      (isDarkScheme ? withDarkPalette(activeData.design_tokens) : activeData.design_tokens),
    [activeData, isDarkScheme],
  )
  const cssVars = useMemo(() => {
    if (tokens) {
      return themeToCssVars(mergeWithDefaults(tokens)) as unknown as CSSProperties
    }
    if (cachedVars) {
      return cachedVars as unknown as CSSProperties
    }
    return themeToCssVars(mergeWithDefaults(undefined)) as CSSProperties
  }, [tokens, cachedVars])
  const hasDarkPalette = activeData ? Boolean(activeData.design_tokens.darkColors) : false
  // A dark palette draws outlines in its text colour.
  // Blocks with their own surface keep the light palette.
  const darkPalette = useMemo(() => {
    if (!isDarkScheme || !hasDarkPalette || !activeData) {
      return { vars: {}, own: { apply: '', release: '' } }
    }
    const own = ownSurfaceTheme(mergeWithDefaults(activeData.design_tokens))
    return {
      vars: { ...darkPaletteCssVars(mergeWithDefaults(tokens)), ...own.vars },
      own,
    }
  }, [isDarkScheme, hasDarkPalette, activeData, tokens])
  useEffect(() => {
    if (activeData?.design_tokens) {
      writeCachedCssVars(
        realm,
        themeToCssVars(mergeWithDefaults(activeData.design_tokens)) as Record<
          string,
          string
        >,
      )
    }
  }, [realm, activeData?.design_tokens])

  const pageTree = parseTree(activeData?.page_tree)
  const layoutTree = layoutData?.data ? parseTree(layoutData.data.tree) : []
  const requiredBlocks = useMemo(() => {
    const entry = requirementsData?.data?.find((r) => r.page_type === pageType)
    return entry?.required_blocks ?? []
  }, [requirementsData, pageType])
  // The layout only wraps the custom page when that page is valid (i.e. ships
  // all required blocks). Otherwise we fall back to the hardcoded React
  // feature, which already provides its own layout — wrapping it inside the
  // admin's layout would render an incoherent mix of two designs.
  const pageIsValid = pageTree.length > 0 && hasAllRequiredBlocks(pageTree, requiredBlocks)
  // Inline form-error banner state. Submit handlers populate this so the
  // user gets feedback on failed sign-ins / registrations / etc. without
  // having to find a corner-of-screen toast. The `form_error_banner`
  // block reads this through the render options and shows or hides
  // itself accordingly.
  const [formError, setFormError] = useState<string | null>(null)
  const hasErrorBanner =
    hasAllRequiredBlocks(pageTree, FORM_ERROR_BANNER) ||
    hasAllRequiredBlocks(layoutTree, FORM_ERROR_BANNER)
  const reportFormError = (message: string | null) => {
    if (hasErrorBanner) {
      setFormError(message)
      return
    }
    if (message) toast.error(message)
  }
  const { onSubmit, isSubmitting, onDeviceDeny, deviceResult, onDeviceReset, onConsentDeny } =
    usePortalPageSubmit(pageType, {
      onFormError: reportFormError,
      consentOptionalScopes: consent?.optionalScopes,
      magicLinkVerify,
    })

  // The magic link is verified above this wrapper, so its failure arrives as a prop rather than
  // through a submit handler: shown in the page's banner, or as a toast when it has none.
  const magicLinkError = magicLinkVerify?.errorMessage ?? null
  const shownFormError = formError ?? magicLinkError
  useEffect(() => {
    if (pageIsValid && !hasErrorBanner && magicLinkError) toast.error(magicLinkError)
  }, [magicLinkError, pageIsValid, hasErrorBanner])

  // Passkey + magic-link buttons rendered inside the custom portal tree
  // expose themselves via `data-fk-action` (see renderer.tsx). The React
  // PageLogin fallback wires real onClick handlers, but a tree authored in
  // the builder is just declarative markup — so we delegate clicks from the
  // wrapper here and route them to the same flows the fallback uses.
  const { onPasskeyLogin } = usePasskeyAuth({
    realm_name: realm,
    enabled: loginSettings?.passkey_enabled ?? false,
    isAuthInitiated: true,
    getRememberMe: neverRemember,
  })
  const navigate = useNavigate()

  const handlePortalActionClick = useCallback(
    (event: MouseEvent<HTMLDivElement>) => {
      const trigger = (event.target as HTMLElement | null)?.closest(
        '[data-fk-action]',
      ) as HTMLElement | null
      if (!trigger) return

      const action = trigger.getAttribute('data-fk-action')
      if (action === 'passkey') {
        // The button lives inside the surrounding <form>; without preventing
        // default the click would also submit the form (because `<button>`
        // defaults to type=submit when not explicitly set — `type=button` is
        // set in the renderer but we belt-and-brace here too).
        event.preventDefault()
        onPasskeyLogin()
        return
      }

      if (action === 'device-deny') {
        // Deny lives outside the form's submit path (that's reserved for
        // approve). Read the typed user_code from the surrounding form and
        // hand it to the device-verify hook with action=deny.
        event.preventDefault()
        const form = trigger.closest('form')
        if (form && onDeviceDeny) onDeviceDeny(new FormData(form))
        return
      }

      if (action === 'consent-deny') {
        event.preventDefault()
        const form = trigger.closest('form')
        if (form && onConsentDeny) onConsentDeny(new FormData(form))
        return
      }

      if (action === 'magic-link') {
        event.preventDefault()
        // Carry over whatever the user already typed into the page's
        // email/username field so the dedicated form lands pre-filled — most
        // realms accept either, so try both names.
        const form = trigger.closest('form')
        const formData = form ? new FormData(form) : null
        const email = String(
          formData?.get('email') ?? formData?.get('username') ?? '',
        ).trim()
        // Keep the application's sign-in query, so "Back to login" there returns to it.
        const query = new URLSearchParams(authFlowSearch(search))
        if (email) query.set('email', email)
        const queryString = query.toString()
        navigate(
          `/realms/${realm}/authentication/magic-link-request${queryString ? `?${queryString}` : ''}`,
        )
      }
    },
    [navigate, onConsentDeny, onDeviceDeny, onPasskeyLogin, realm, search],
  )

  /**
   * The page the portal is drawn on.
   *
   * The theme has always exposed a page background, but only the loading state
   * ever painted it — every finished screen rendered on whatever the browser
   * happened to show, which is why a layout shorter than the viewport left a
   * bare strip below itself. Giving the root the theme's colour and the full
   * viewport height makes that setting mean something, and gives a layout a
   * page to fill.
   *
   * `flex column` is what lets a layout opt into filling the leftover height
   * (see the container's `flexGrow`); with a single child it changes nothing
   * for layouts that don't ask.
   */
  const pageSurface: CSSProperties = {
    ...cssVars,
    ...darkPalette.vars,
    minHeight: '100vh',
    background: 'var(--fk-color-page-bg)',
    display: 'flex',
    flexDirection: 'column',
  }

  if (
    isThemeLoading ||
    (layoutId && isLayoutLoading) ||
    isRequirementsLoading ||
    (pageType === 'login' && isLoginSettingsLoading)
  ) {
    // While the active theme / layout / requirements resolve, paint a themed
    // (background-only) surface instead of the hardcoded React fallback —
    // showing the fallback here flashes the default page structure + colours
    // for a frame before the custom tree replaces it, which reads as the
    // screen "jumping" and the base/custom themes blinking.
    //
    // BUT `children` (PageLoginFeature) owns the auth-flow bootstrap: when the
    // session cookie isn't set yet, its effect redirects to the OIDC authorize
    // endpoint to create it. Custom-theme realms render the custom tree (not
    // `children`) once loaded, so this loading phase is the ONLY place that
    // bootstrap runs for them — dropping it entirely left them with no session
    // (passkey/login → 401 "Missing session cookie"). So we keep it MOUNTED
    // but visually hidden: its effects (the redirect) still run, the user just
    // never sees the fallback form flash.
    //
    // Keep the outer `<div style={pageSurface}>`, two leading placeholder slots
    // (matching `responsiveStyle` and `buttonInteractionStyle` in the fallback
    // branch), and wrapper `<div>` at identical tree positions for `login` so
    // transitioning to the React fallback never unmounts/remounts
    // `PageLoginFeature` (which would re-trigger mount-time query retries if
    // `login-settings` errored). Non-login pages keep distinct keys so visible
    // fallback controls (such as `autoFocus` on `device_verify`) still mount
    // when revealed.
    return (
      <div style={pageSurface}>
        {null}
        {null}
        <div
          key={pageType === 'login' ? 'login-fallback' : 'loading-bootstrap'}
          aria-hidden
          style={HIDDEN_BOOTSTRAP_STYLE}
        >
          {children}
        </div>
      </div>
    )
  }

  // Page content: realm admin's custom tree when present, fall back to the
  // hardcoded React feature otherwise. When a custom tree is rendered, wrap
  // it in a <form> so submit_button can fire the page-specific handler.
  const handleSubmit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault()
    if (!onSubmit) return
    onSubmit(new FormData(event.currentTarget))
  }

  // Collect responsive overrides from both the page tree and the layout tree
  // (each node's id is unique across them) into a single <style> block.
  // The light palette follows each block's background across widths.
  const treeCss = (tree: BuilderNode[]): string =>
    [generateBreakpointCss(tree), ownSurfaceCss(tree, darkPalette.own, BREAKPOINT_WIDTHS)]
      .filter(Boolean)
      .join('\n')
  const breakpointCss = [treeCss(pageTree), treeCss(layoutTree)]
    .filter(Boolean)
    .join('\n')

  const responsiveStyle = breakpointCss ? (
    <style dangerouslySetInnerHTML={{ __html: breakpointCss }} />
  ) : null

  // Hover / active / busy CSS for portal buttons. Inline styles can't
  // express `:hover` so we inject a static rule set keyed by a marker
  // attribute (`data-fk-portal-btn`) the renderer puts on every button.
  // - hover: subtle opacity dip — works for primary, secondary, social
  //   and alt-auth buttons regardless of their underlying colour
  // - active: a touch more pronounced for the press-down feel
  // - busy: rendered `cursor: wait` + dimmer + `pointer-events: none` so
  //   the user can't double-click submit while the network call is in
  //   flight. The renderer flips `data-fk-busy` when the submit handler
  //   is in flight.
  const buttonInteractionCss = `
    [data-fk-portal-btn]:not(:disabled):not([data-fk-busy="true"]):hover {
      opacity: 0.92;
      filter: brightness(1.03);
    }
    [data-fk-portal-btn]:not(:disabled):not([data-fk-busy="true"]):active {
      opacity: 0.85;
      filter: brightness(0.97);
    }
    [data-fk-portal-btn][data-fk-busy="true"] {
      cursor: wait;
      opacity: 0.75;
      pointer-events: none;
    }
    [data-fk-portal-btn]:disabled {
      cursor: not-allowed;
      opacity: 0.55;
    }
    @keyframes fk-portal-spin {
      from { transform: rotate(0deg); }
      to { transform: rotate(360deg); }
    }
    [data-fk-portal-spinner] {
      animation: fk-portal-spin 0.8s linear infinite;
    }
  `
  const buttonInteractionStyle = (
    <style dangerouslySetInnerHTML={{ __html: buttonInteractionCss }} />
  )

  // The layout is only renderable when it has a `page-content` slot.
  // Without one, applying it would hide the page entirely.
  const layoutIsValid = layoutTree.length > 0 && layoutHasPageContent(layoutTree)

  // Device-verify terminal state: once the user has approved / denied, swap
  // the code-entry tree for the result screen. The approved state renders the
  // admin's custom `device_verified` tree when they've authored one — routed
  // through the SAME layout slot as a normal page so it sits exactly where the
  // code-entry screen does (centering comes from the active layout). Denied /
  // no custom tree falls back to the hardcoded result, which centers itself
  // via its own full-height shell.
  if (pageType === 'device_verify' && deviceResult) {
    const verifiedTree = parseTree(verifiedData?.page_tree)
    if (deviceResult === 'approved' && verifiedTree.length > 0) {
      const verifiedContent: ReactNode = treeToReactNode(verifiedTree, {
        ...flowOptions,
        runtime: true,
        identityProviders,
      })
      const verifiedStyleCss = [treeCss(verifiedTree), treeCss(layoutTree)]
        .filter(Boolean)
        .join('\n')
      const verifiedStyle = verifiedStyleCss ? (
        <style dangerouslySetInnerHTML={{ __html: verifiedStyleCss }} />
      ) : null
      return (
        <div style={pageSurface} onClick={handlePortalActionClick}>
          {verifiedStyle}
          {buttonInteractionStyle}
          {layoutIsValid
            ? treeToReactNode(layoutTree, {
                ...flowOptions,
                runtime: true,
                pageContent: verifiedContent,
                identityProviders,
              })
            : verifiedContent}
        </div>
      )
    }
    return (
      <div style={pageSurface}>
        <DeviceVerifyShell>
          <DeviceVerifyResult
            status={deviceResult}
            onBackToStart={() => onDeviceReset?.()}
          />
        </DeviceVerifyShell>
      </div>
    )
  }

  // Custom portal login trees expect username+password immediately and do not
  // yet implement the two-step identifier-first flow used when password login
  // is disabled for the realm, so fall back to the standard login page.
  const useIdentifierFirstFallback =
    pageType === 'login' && loginSettings?.password_login_enabled === false

  if (useIdentifierFirstFallback || !pageIsValid || (layoutTree.length > 0 && !layoutIsValid)) {
    return (
      <div style={pageSurface}>
        {responsiveStyle}
        {buttonInteractionStyle}
        <div
          key={pageType === 'login' ? 'login-fallback' : 'visible-fallback'}
          style={VISIBLE_FALLBACK_STYLE}
        >
          {children}
        </div>
      </div>
    )
  }

  const pageContent: ReactNode = (
    <form method='post' onSubmit={handleSubmit}>
      {treeToReactNode(pageTree, { ...flowOptions, runtime: true, identityProviders, totpSetup, deviceConsent, consent, accountChooser, formError: shownFormError, isSubmitting })}
    </form>
  )

  if (!layoutIsValid) {
    return (
      <div style={pageSurface} onClick={handlePortalActionClick}>
        {responsiveStyle}
        {buttonInteractionStyle}
        {pageContent}
      </div>
    )
  }

  return (
    <div style={pageSurface} onClick={handlePortalActionClick}>
      {responsiveStyle}
      {buttonInteractionStyle}
      {treeToReactNode(layoutTree, { ...flowOptions, runtime: true, pageContent, identityProviders, totpSetup, deviceConsent, consent, accountChooser, formError: shownFormError, isSubmitting })}
    </div>
  )
}

// Keep this prefix in sync with the inline pre-paint script in
// `index.html` — both sides need to agree on the key shape, otherwise the
// browser ends up with two competing caches that drift.
const CSSVARS_CACHE_PREFIX = 'fk_portal_theme_cssvars:'

/**
 * Read the previously-persisted CSS vars for `realm`. Used to pre-paint
 * the portal with the last-known theme before the API responds, avoiding a
 * "default → custom" flash on refresh. Returns `null` on parse failure or
 * absence — callers fall back to default-derived vars.
 */
function readCachedCssVars(realm: string): Record<string, string> | null {
  if (typeof window === 'undefined') return null
  try {
    const raw = window.localStorage.getItem(CSSVARS_CACHE_PREFIX + realm)
    if (!raw) return null
    return JSON.parse(raw) as Record<string, string>
  } catch {
    return null
  }
}

function writeCachedCssVars(
  realm: string,
  vars: Record<string, string>,
): void {
  if (typeof window === 'undefined') return
  try {
    window.localStorage.setItem(CSSVARS_CACHE_PREFIX + realm, JSON.stringify(vars))
  } catch {
    // Quota exceeded or storage disabled — silently skip; the cache is a
    // pure perf optimisation, the page still works without it.
  }
}
