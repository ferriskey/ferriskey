import { useTranslation } from 'react-i18next'
import { NavLink } from 'react-router-dom'
import type { LucideIcon } from 'lucide-react'
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip'
import { cn } from '@/lib/utils'

export interface NavTreeItem {
  key: string
  to: string
  label: string
  icon: LucideIcon
  active: boolean
  disabled?: boolean
}

export interface NavTreeGroup {
  key: string
  label: string
  items: NavTreeItem[]
}

function ItemBody({ item, collapsed }: { item: NavTreeItem; collapsed: boolean }) {
  return (
    <>
      <item.icon className='size-[17px] shrink-0' strokeWidth={1.7} />
      {!collapsed && <span className='min-w-0 flex-1 truncate'>{item.label}</span>}
    </>
  )
}

function SidebarLink({ item, collapsed }: { item: NavTreeItem; collapsed: boolean }) {
  const { t } = useTranslation()

  const shape = cn(
    'flex min-h-8 items-center gap-[11px] rounded-md text-sm transition-colors',
    collapsed ? 'justify-center' : 'px-2.5'
  )

  if (item.disabled) {
    return (
      <Tooltip>
        <TooltipTrigger asChild>
          <span
            className={cn(shape, 'cursor-not-allowed text-neutral-300 dark:text-neutral-600')}
            aria-disabled
          >
            <ItemBody item={item} collapsed={collapsed} />
          </span>
        </TooltipTrigger>
        <TooltipContent side='right'>
          {t('nav.not_implemented', { label: item.label })}
        </TooltipContent>
      </Tooltip>
    )
  }

  const link = (
    <NavLink
      to={item.to}
      aria-label={collapsed ? item.label : undefined}
      className={cn(
        shape,
        'text-fk-ink focus-visible:outline-2 focus-visible:outline-fk-primary',
        item.active ? 'bg-secondary font-semibold' : 'hover:bg-accent'
      )}
    >
      <ItemBody item={item} collapsed={collapsed} />
    </NavLink>
  )

  if (!collapsed) return link

  return (
    <Tooltip>
      <TooltipTrigger asChild>{link}</TooltipTrigger>
      <TooltipContent side='right'>{item.label}</TooltipContent>
    </Tooltip>
  )
}

export function NavTree({ groups, collapsed }: { groups: NavTreeGroup[]; collapsed: boolean }) {
  const { t } = useTranslation()

  return (
    <nav
      aria-label={t('shell.navigation')}
      className={cn(
        'flex flex-1 flex-col gap-3 overflow-x-hidden overflow-y-auto pt-1 pb-3',
        collapsed ? 'px-2' : 'px-2.5'
      )}
    >
      {groups.map((group) => (
        <div key={group.key} className='flex flex-col gap-px'>
          {!collapsed && (
            <p className='px-2.5 pb-1 text-xs text-neutral-600 dark:text-neutral-400'>
              {group.label}
            </p>
          )}
          {group.items.map((item) => (
            <SidebarLink key={item.key} item={item} collapsed={collapsed} />
          ))}
        </div>
      ))}
    </nav>
  )
}
