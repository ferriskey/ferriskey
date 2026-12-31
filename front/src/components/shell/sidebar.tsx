import { useTranslation } from 'react-i18next'
import { PanelLeftClose, PanelLeftOpen } from 'lucide-react'
import { Link } from 'react-router-dom'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { cn } from '@/lib/utils'
import { AccountMenu } from './account-menu'
import { NavTree, type NavTreeGroup } from './nav-tree'

const BRAND_NAME = 'FerrisKey'

export function Sidebar({
  groups,
  homeHref,
  collapsed,
  onToggle,
}: {
  groups: NavTreeGroup[]
  homeHref: string
  collapsed: boolean
  onToggle: () => void
}) {
  const { t } = useTranslation()

  return (
    <aside
      className={cn(
        'flex shrink-0 flex-col border-r border-fk-line bg-fk-nav transition-[width] duration-200 motion-reduce:transition-none',
        collapsed ? 'w-[3.75rem]' : 'w-64'
      )}
    >
      <div
        className={cn(
          'flex shrink-0 items-center pt-3.5 pb-2.5',
          collapsed ? 'flex-col gap-2 px-2' : 'gap-[9px] pr-2.5 pl-4'
        )}
      >
        <Link
          to={homeHref}
          aria-label={BRAND_NAME}
          className='flex min-w-0 flex-1 items-center gap-[9px]'
        >
          <img src='/logo_ferriskey.png' alt='' className='size-7 shrink-0 object-contain' />
          {!collapsed && (
            <span className='truncate text-[17px] font-semibold tracking-[-0.03em]'>
              {BRAND_NAME}
            </span>
          )}
        </Link>
        <Tooltip>
          <TooltipTrigger asChild>
            <button
              type='button'
              onClick={onToggle}
              aria-label={
                collapsed ? t('shell.sidebar.expand_hint') : t('shell.sidebar.collapse_hint')
              }
              aria-expanded={!collapsed}
              className='grid size-[34px] shrink-0 cursor-pointer place-items-center rounded-md text-neutral-700 transition-colors hover:bg-accent dark:text-neutral-300'
            >
              {collapsed ? (
                <PanelLeftOpen className='size-[17px]' strokeWidth={1.7} />
              ) : (
                <PanelLeftClose className='size-[17px]' strokeWidth={1.7} />
              )}
            </button>
          </TooltipTrigger>
          <TooltipContent side='right'>
            {collapsed ? t('shell.sidebar.expand_shortcut') : t('shell.sidebar.collapse_shortcut')}
          </TooltipContent>
        </Tooltip>
      </div>

      <NavTree groups={groups} collapsed={collapsed} />

      {!collapsed && (
        <p className='tnum shrink-0 px-5 pb-2 font-mono-ui text-[11px] text-neutral-600 dark:text-neutral-400'>
          {t('shell.sidebar.version', { version: __APP_VERSION__ })}
        </p>
      )}
      <div className='shrink-0 border-t border-fk-line p-2'>
        <AccountMenu collapsed={collapsed} />
      </div>
    </aside>
  )
}
