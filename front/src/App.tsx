import type { AxiosInstance } from 'axios'
import axios from 'axios'
import { lazy, Suspense, useEffect, useMemo, useState, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Navigate, Route, Routes, useLocation, useNavigate } from 'react-router'
import { fetcher } from './api'
import { createApiClient } from './api/api.client'
import { TanstackQueryApiClient } from './api/api.tanstack'
import { useGetConfig } from './api/config.api'
import './App.css'
import { PageLoadFailed } from './components/page-load-failed'
import { RouteErrorBoundary } from './components/route-error-boundary'
import { useTheme } from './components/theme-provider'
import { Toaster } from './components/ui/sonner'
import { BasicSpinner } from './components/ui/spinner'
import { useAuth } from './hooks/use-auth'
import { useConfig } from './hooks/use-config'
import { useLocaleSync } from './hooks/use-locale'
import { authStore } from './store/auth.store'

const PageAuthentication = lazy(() => import('./pages/authentication/page-authentication'))
const IamApp = lazy(() => import('./iam-app'))

function RouteFallback() {
  return (
    <div className='h-screen flex items-center justify-center text-gray-500'>
      <BasicSpinner />
    </div>
  )
}

function LazyRoute({ children }: { children: ReactNode }) {
  const { pathname } = useLocation()

  return (
    <RouteErrorBoundary resetKey={pathname} fallback={<PageLoadFailed className='h-screen' />}>
      <Suspense fallback={<RouteFallback />}>{children}</Suspense>
    </RouteErrorBoundary>
  )
}

declare global {
  interface Window {
    api: ReturnType<typeof createApiClient>
    tanstackApi: TanstackQueryApiClient
    apiUrl: string
    axios: AxiosInstance
  }
}

function normalizeApiUrl(value: string) {
  return value.trim().replace(/\/+$/, '')
}

function toAbsoluteApiUrl(value: string) {
  const normalized = normalizeApiUrl(value)

  try {
    return normalizeApiUrl(new URL(normalized || '/', window.location.origin).toString())
  } catch {
    return normalizeApiUrl(window.location.origin)
  }
}

function inferApiUrlCandidatesFromWindowOrigin() {
  const { hostname, origin } = window.location

  if (hostname.startsWith('accounts.')) {
    const authOrigin = origin.replace(/\/\/accounts\./, '//auth.')
    return [`${authOrigin}/api`, authOrigin]
  }

  if (hostname.startsWith('auth.')) {
    return [`${origin}/api`, origin]
  }

  return [origin]
}

function withApiPathVariant(url: string) {
  try {
    const parsed = new URL(url, window.location.origin)
    const currentPath = parsed.pathname.replace(/\/+$/, '')

    if (!currentPath) {
      parsed.pathname = '/api'
      return normalizeApiUrl(parsed.toString())
    }

    if (currentPath === '/api') {
      parsed.pathname = ''
      return normalizeApiUrl(parsed.toString())
    }
  } catch {
    // Fallback to base url if URL parsing fails.
  }

  return null
}

async function isReachableApiBase(url: string) {
  const controller = new AbortController()
  const timeoutId = window.setTimeout(() => controller.abort(), 1500)

  try {
    const response = await fetch(`${normalizeApiUrl(url)}/health/live`, {
      method: 'GET',
      credentials: 'include',
      signal: controller.signal,
    })

    return response.ok
  } catch {
    return false
  } finally {
    window.clearTimeout(timeoutId)
  }
}

async function resolveApiUrl(baseUrl: string) {
  const primary = normalizeApiUrl(baseUrl)
  const fallback = withApiPathVariant(primary)
  const candidates = [primary, fallback].filter((value, index, self): value is string => {
    return typeof value === 'string' && value.length > 0 && self.indexOf(value) === index
  })

  for (const candidate of candidates) {
    if (await isReachableApiBase(candidate)) {
      return candidate
    }
  }

  return primary
}

async function resolveApiUrlFromWindowOrigin() {
  const candidates = inferApiUrlCandidatesFromWindowOrigin()

  for (const candidate of candidates) {
    const resolved = await resolveApiUrl(candidate)
    if (resolved) {
      return resolved
    }
  }

  return normalizeApiUrl(candidates[0] ?? window.location.origin)
}

function isUnresolvedApiUrl(value: unknown) {
  if (typeof value !== 'string') {
    return true
  }

  const trimmed = value.trim()
  return trimmed.length === 0 || trimmed.includes('${')
}

/**
 * Reads `api_url` from the runtime JSON file at `path`, or returns null.
 * The request and body read are aborted after 3 seconds so a stalled
 * response cannot block startup.
 *
 * nginx serves index.html with a 200 for missing files, so a missing runtime
 * file only shows up as a JSON parse failure or a missing api_url.
 */
async function fetchRuntimeApiUrl(path: string) {
  const controller = new AbortController()
  const timeoutId = window.setTimeout(() => controller.abort(), 3000)

  try {
    const response = await fetch(path, { signal: controller.signal })
    if (!response.ok) {
      return null
    }

    const result = await response.json()
    return typeof result?.api_url === 'string' ? result.api_url.trim() : null
  } catch {
    return null
  } finally {
    window.clearTimeout(timeoutId)
  }
}

function realmFromPath(pathname: string): string {
  const match = pathname.match(/^\/realms\/([^/]+)/)
  return match?.[1] ?? 'master'
}

function App() {
  const [apiUrlSetup, setApiUrlSetup] = useState<boolean>(false)

  useEffect(() => {
    const init = async () => {
      let uri = import.meta.env.VITE_API_URL?.trim()

      if (isUnresolvedApiUrl(uri)) {
        uri = (await fetchRuntimeApiUrl('/runtime.json')) ?? ''

        // Temporary fallback for deployments that still mount their own
        // /config.json. That name is blocked by OWASP CRS >= 4.16 (rule 930130),
        // hence the move to /runtime.json (#1839).
        if (isUnresolvedApiUrl(uri)) {
          uri = (await fetchRuntimeApiUrl('/config.json')) ?? ''
        }
      }

      if (isUnresolvedApiUrl(uri)) {
        uri = await resolveApiUrlFromWindowOrigin()
      } else {
        uri = await resolveApiUrl(uri)
      }

      const apiUrl = toAbsoluteApiUrl(uri)
      const api = createApiClient({ fetch: fetcher }).setBaseUrl(apiUrl)
      const axiosClient = axios.create({
        baseURL: apiUrl,
        headers: {
          'Content-Type': 'application/json',
        },
        withCredentials: true,
      })
      window.api = api
      window.tanstackApi = new TanstackQueryApiClient(api, { consumeQuerySignal: true })
      window.apiUrl = apiUrl
      window.axios = axiosClient

      if (apiUrl) {
        setApiUrlSetup(true)
      }
    }

    void init()
  }, [])

  if (!apiUrlSetup) {
    return (
      <div className='h-screen flex items-center justify-center text-gray-500'>
        <BasicSpinner />
      </div>
    )
  }

  return <AppRoutes />
}

function AppRoutes() {
  const { pathname } = useLocation()
  const navigate = useNavigate()
  const { isAuthenticated, isLoading } = useAuth()
  const { setConfig } = useConfig()
  const { theme } = useTheme()
  const { t } = useTranslation()
  const { data: responseConfig } = useGetConfig()

  const currentRealm = useMemo(() => realmFromPath(pathname), [pathname])
  // An expired session signs in again at the realm that issued it, which is
  // not the browsed realm while an admin of one realm manages another.
  const sessionRealm = authStore((state) => state.sessionRealm)
  const loginRealm = sessionRealm ?? currentRealm

  useLocaleSync()

  useEffect(() => {
    if (responseConfig) {
      setConfig(responseConfig)
    }
  }, [responseConfig, setConfig])

  const authenticateRoute = useMemo(() => {
    // Public auth flow lives at /realms/:realm/authentication/* — NOT under /console/.
    // We match the dedicated segment to avoid catching the console "Authentication" tab.
    return /\/realms\/[^/]+\/authentication(\/|$)/.test(pathname)
  }, [pathname])

  useEffect(() => {
    const urlParams = new URLSearchParams(window.location.search)
    const clientId = urlParams.get('client_id')
    const redirectUri = urlParams.get('redirect_uri')

    if (isLoading || pathname.includes('/authentication/callback') || (clientId && redirectUri))
      return
    if (!isAuthenticated && !authenticateRoute) {
      if (!pathname.includes('authentication/login')) {
        navigate(`/realms/${loginRealm}/authentication/login`, { replace: true })
      }
    } else if (
      isAuthenticated &&
      authenticateRoute &&
      !pathname.includes('/callback') &&
      !pathname.includes('/required-action') &&
      !pathname.includes('/execute-actions') &&
      !pathname.includes('/reset-password') &&
      !pathname.includes('/device')
    ) {
      navigate(`/realms/${currentRealm}/overview`, { replace: true })
    }
  }, [isAuthenticated, isLoading, authenticateRoute, pathname, currentRealm, loginRealm, navigate])

  return (
    <>
      <Routes>
        <Route path='realms/:realm_name'>
          <Route
            path='authentication/*'
            element={
              <LazyRoute>
                <PageAuthentication />
              </LazyRoute>
            }
          />
          <Route
            path='*'
            element={
              <LazyRoute>
                <IamApp />
              </LazyRoute>
            }
          />
        </Route>

        <Route
          path='/'
          element={
            isLoading ? (
              <div className='h-screen flex items-center justify-center text-gray-500'>
                <BasicSpinner />
              </div>
            ) : (
              <Navigate
                to={
                  isAuthenticated
                    ? `/realms/${currentRealm}/overview`
                    : `/realms/${loginRealm}/authentication/login`
                }
                replace
              />
            )
          }
        />
        <Route
          path='*'
          element={
            isLoading ? (
              <div className='h-screen flex items-center justify-center text-gray-500'>
                <BasicSpinner />
              </div>
            ) : (
              <Navigate
                to={
                  isAuthenticated
                    ? `/realms/${currentRealm}/overview`
                    : `/realms/${loginRealm}/authentication/login`
                }
                replace
              />
            )
          }
        />
      </Routes>
      <Toaster richColors containerAriaLabel={t('toaster.label')} theme={theme as 'light' | 'dark' | 'system'} />
    </>
  )
}

export default App
