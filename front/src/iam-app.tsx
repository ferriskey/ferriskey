import { lazy, Suspense } from 'react'
import { Navigate, Route, Routes } from 'react-router'
import { AppShell } from './components/shell/iam/app-shell'
import { BasicSpinner } from './components/ui/spinner'

const ConsoleApp = lazy(() => import('./console-app'))
const PageRole = lazy(() => import('./pages/iam/role/page-role'))
const PageOverview = lazy(() => import('./pages/iam/overview/page-overview'))
const PageClients = lazy(() => import('./pages/iam/client/page-client'))
const PageUsers = lazy(() => import('./pages/iam/user/page-user'))
const PageClientScopes = lazy(() => import('./pages/iam/client-scope/page-client-scope'))
const PageOrganizations = lazy(() => import('./pages/iam/organization/page-organization'))
const PageRealmSettings = lazy(() => import('./pages/iam/realm/page-realm'))
const PagePortal = lazy(() => import('./pages/iam/portal/page-portal'))
const PageEmailTemplates = lazy(() => import('./pages/iam/email-template/page-email-template'))
const PageWebhooks = lazy(() => import('./pages/iam/webhook/page-webhook'))
const PageIdentityProviders = lazy(() => import('./pages/iam/identity-providers/page-identity-providers'))
const PageUserFederation = lazy(() => import('./pages/iam/user-federation/page-user-federation'))
const PageSeaWatch = lazy(() => import('./pages/iam/seawatch/page-seawatch'))
const PageCompass = lazy(() => import('./pages/iam/compass/page-compass'))
const PagePolicies = lazy(() => import('./pages/iam/policy/page-policies'))
const PageAccount = lazy(() => import('./pages/iam/account/page-account'))

export default function IamApp() {
  return (
    <Suspense
      fallback={
        <div className='h-full flex items-center justify-center text-gray-500'>
          <BasicSpinner />
        </div>
      }
    >
      <Routes>
      <Route path='console/*' element={<ConsoleApp />} />

      <Route element={<AppShell />}>
        <Route index element={<Navigate to='overview' replace />} />
        <Route path='roles/*' element={<PageRole />} />
        <Route path='overview/*' element={<PageOverview />} />
        <Route path='clients/*' element={<PageClients />} />
        <Route path='users/*' element={<PageUsers />} />
        <Route path='client-scopes/*' element={<PageClientScopes />} />
        <Route path='organizations/*' element={<PageOrganizations />} />
        <Route path='realm-settings/*' element={<PageRealmSettings />} />
        <Route path='portal/*' element={<PagePortal />} />
        <Route path='email-templates/*' element={<PageEmailTemplates />} />
        <Route path='webhooks/*' element={<PageWebhooks />} />
        <Route path='identity-providers/*' element={<PageIdentityProviders />} />
        <Route path='user-federation/*' element={<PageUserFederation />} />
        <Route path='seawatch/*' element={<PageSeaWatch />} />
        <Route path='compass/*' element={<PageCompass />} />
        <Route path='policies/*' element={<PagePolicies />} />
        <Route path='account/*' element={<PageAccount />} />
      </Route>
    </Routes>
    </Suspense>
  )
}
