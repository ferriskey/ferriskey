import { useEffect, useState, type MouseEvent, type ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Sheet, SheetContent } from '@/components/ui/sheet'
import { TooltipProvider } from '@/components/ui/tooltip'
import { useLayoutTier } from '@/hooks/use-media-query'
import { AccountMenu } from './account-menu'
import { NavTree, type NavTreeGroup } from './nav-tree'
import { Sidebar } from './sidebar'
import { TopBar } from './top-bar'
import { useSidebarCollapsed } from './use-sidebar-collapsed'

export function ShellFrame({
  realm,
  homeHref,
  realmHrefFor,
  groups,
  crumbs,
  children,
}: {
  realm: string
  homeHref: string
  realmHrefFor: (realmName: string) => string
  groups: NavTreeGroup[]
  crumbs: ReactNode
  children: ReactNode
}) {
  const { t } = useTranslation()
  const { collapsed, toggle } = useSidebarCollapsed()
  const desktop = useLayoutTier() === 'desktop'
  const [navOpen, setNavOpen] = useState(false)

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
      <div className='flex h-screen overflow-hidden bg-fk-canvas text-fk-ink'>
        {desktop && (
          <Sidebar groups={groups} homeHref={homeHref} collapsed={collapsed} onToggle={toggle} />
        )}
        <div className='flex min-w-0 flex-1 flex-col'>
          <TopBar
            realm={realm}
            realmHrefFor={realmHrefFor}
            onOpenNav={desktop ? undefined : () => setNavOpen(true)}
          >
            {crumbs}
          </TopBar>
          <main className='min-h-0 min-w-0 flex-1 overflow-y-auto'>{children}</main>
        </div>
        <Sheet open={navOpen && !desktop} onOpenChange={setNavOpen}>
          <SheetContent label={t('shell.navigation')}>
            <div className='flex min-h-full flex-col pt-2'>
              <div className='flex flex-1 flex-col' onClick={closeOnNavigate}>
                <NavTree groups={groups} collapsed={false} />
              </div>
              <div className='border-t border-fk-line p-2'>
                <AccountMenu />
              </div>
            </div>
          </SheetContent>
        </Sheet>
      </div>
    </TooltipProvider>
  )
}
