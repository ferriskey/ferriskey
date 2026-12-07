import { Suspense, useEffect, useState, type MouseEvent } from 'react'
import { useTranslation } from 'react-i18next'
import { Outlet, useLocation, useParams } from 'react-router-dom'
import { TooltipProvider } from '@/components/ui/tooltip'
import { BasicSpinner } from '@/components/ui/spinner'
import { PageLoadFailed } from '@/components/page-load-failed'
import { RouteErrorBoundary } from '@/components/route-error-boundary'
import { useLayoutTier } from '@/hooks/use-media-query'
import type { RouterParams } from '@/routes/router'
import { TopBar } from '../top-bar'
import { REALM_URL } from '@/routes/router'
import { Sidebar } from './sidebar'
import { Crumbs } from './crumbs'
import { useCrumbs } from './use-crumbs'
import { useSidebarCollapsed } from './use-sidebar-collapsed'
import { Sheet, SheetContent } from '@/components/ui/sheet'
import { NavTree } from '../nav-tree'

export function AppShell() {
  const { t } = useTranslation()
  const crumbs = useCrumbs()
  const { collapsed, toggle } = useSidebarCollapsed()
  const { realm_name } = useParams<RouterParams>()
  const { pathname } = useLocation()
  const tier = useLayoutTier()
  const [navOpen, setNavOpen] = useState(false)
  const realm = realm_name ?? 'master'
  const base = REALM_URL(realm)

  useEffect(() => {
    document.documentElement.dataset.style = 'ferriskey'
    return () => {
      delete document.documentElement.dataset.style
    }
  }, [])

  const closeOnNavigate = (event: MouseEvent<HTMLDivElement>) => {
    if ((event.target as Element).closest('a')) setNavOpen(false)
  }

  return (
    <TooltipProvider delayDuration={200}>
      <div className='flex h-screen flex-col bg-white dark:bg-fk-surface text-fk-ink'>
        <TopBar
          realm={realm}
          homeHref={`${base}/overview`}
          realmHrefFor={(name) => `${REALM_URL(name)}/overview`}
          onOpenNav={tier === 'desktop' ? undefined : () => setNavOpen(true)}
        >
          <Crumbs crumbs={crumbs} />
        </TopBar>
        <div className='flex min-h-0 flex-1'>
          {tier === 'desktop' && <Sidebar collapsed={collapsed} onToggle={toggle} />}
          <main className='min-w-0 flex-1 overflow-y-auto bg-fk-canvas'>
            <RouteErrorBoundary resetKey={pathname} fallback={<PageLoadFailed />}>
              <Suspense
                fallback={
                  <div className='flex h-full items-center justify-center text-gray-500'>
                    <BasicSpinner />
                  </div>
                }
              >
                <Outlet />
              </Suspense>
            </RouteErrorBoundary>
          </main>
        </div>
        <Sheet open={navOpen && tier !== 'desktop'} onOpenChange={setNavOpen}>
          <SheetContent label={t('shell.navigation')}>
            <div onClick={closeOnNavigate}>
              <NavTree base={base} collapsed={false} />
            </div>
          </SheetContent>
        </Sheet>
      </div>
    </TooltipProvider>
  )
}
