import { Suspense } from 'react'
import { useTranslation } from 'react-i18next'
import { Outlet, useLocation, useParams } from 'react-router-dom'
import { BasicSpinner } from '@/components/ui/spinner'
import { PageLoadFailed } from '@/components/page-load-failed'
import { RouteErrorBoundary } from '@/components/route-error-boundary'
import type { RouterParams } from '@/routes/router'
import { REALM_URL } from '@/routes/router'
import { ShellFrame } from '../shell-frame'
import { Crumbs } from './crumbs'
import { navSectionKey, navSections, navSegmentKey } from './nav'
import { useCrumbs } from './use-crumbs'

export function AppShell() {
  const { t } = useTranslation()
  const crumbs = useCrumbs()
  const { realm_name } = useParams<RouterParams>()
  const { pathname } = useLocation()
  const realm = realm_name ?? 'master'
  const base = REALM_URL(realm)

  const groups = navSections.map((section) => ({
    key: section.key,
    label: t(navSectionKey(section.key)),
    items: section.items.map((item) => ({
      key: item.to,
      to: `${base}/${item.to}`,
      label: t(navSegmentKey(item.to)),
      icon: item.icon,
      active: pathname.startsWith(`${base}/${item.to}`),
      disabled: item.disabled,
    })),
  }))

  return (
    <ShellFrame
      realm={realm}
      homeHref={`${base}/overview`}
      realmHrefFor={(name) => `${REALM_URL(name)}/overview`}
      groups={groups}
      crumbs={<Crumbs crumbs={crumbs} />}
    >
      <RouteErrorBoundary resetKey={pathname} fallback={<PageLoadFailed />}>
        <Suspense
          fallback={
            <div className='flex h-full items-center justify-center text-neutral-500'>
              <BasicSpinner />
            </div>
          }
        >
          <Outlet />
        </Suspense>
      </RouteErrorBoundary>
    </ShellFrame>
  )
}
