import { useTranslation } from 'react-i18next'
import { useNavigate, useParams } from 'react-router-dom'
import {
  BadgeCheck,
  Check,
  ChevronsUpDown,
  LayoutGrid,
  LogOut,
  Settings2,
} from 'lucide-react'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { useAuth } from '@/hooks/use-auth'
import { cn } from '@/lib/utils'
import type { RouterParams } from '@/routes/router'
import { ACCOUNT_URL } from '@/routes/router'
import { usePanel, useSwitchPanel } from './ciam/use-console-switch'
import { getInitials } from './initials'

const ADMIN_PANEL = 'admin'
const CONSOLE_PANEL = 'console'

export function AccountMenu({ collapsed = false }: { collapsed?: boolean }) {
  const { t } = useTranslation()
  const { user, logout } = useAuth()
  const navigate = useNavigate()
  const { realm_name = 'master' } = useParams<RouterParams>()
  const panel = usePanel()
  const switchPanel = useSwitchPanel()

  if (!user) return null

  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <button
          type='button'
          aria-label={t('shell.account.trigger')}
          className={cn(
            'flex min-h-12 w-full cursor-pointer items-center gap-2.5 rounded-md text-left transition-colors hover:bg-accent data-[state=open]:bg-secondary',
            collapsed ? 'justify-center' : 'px-2'
          )}
        >
          <span
            aria-hidden
            className='grid size-8 shrink-0 place-items-center rounded-full bg-secondary text-xs font-semibold text-fk-ink'
          >
            {getInitials(user.preferred_username)}
          </span>
          {!collapsed && (
            <>
              <span className='min-w-0 flex-1'>
                <span className='block truncate text-[13px] font-medium'>
                  {user.preferred_username}
                </span>
                <span className='block truncate text-xs text-neutral-600 dark:text-neutral-400'>
                  {t(panel === ADMIN_PANEL ? 'shell.account.panel_admin' : 'shell.account.panel_console')}
                </span>
              </span>
              <ChevronsUpDown className='size-3.5 shrink-0 text-neutral-500' />
            </>
          )}
        </button>
      </DropdownMenuTrigger>

      <DropdownMenuContent side='top' align='start' sideOffset={6} className='w-60 p-1.5'>
        <DropdownMenuLabel className='flex items-center gap-2 px-1.5 py-1.5 font-normal'>
          <span className='grid size-8 shrink-0 place-items-center rounded-full bg-secondary text-xs font-semibold text-fk-ink'>
            {getInitials(user.preferred_username)}
          </span>
          <span className='grid min-w-0 flex-1'>
            <span className='truncate text-[13px] font-medium text-neutral-900 dark:text-neutral-100'>
              {user.preferred_username}
            </span>
            <span className='truncate text-[11px] text-neutral-500 dark:text-neutral-400'>{user.email}</span>
          </span>
        </DropdownMenuLabel>

        <DropdownMenuSeparator />

        <DropdownMenuItem
          className='min-h-9 gap-[11px] px-2.5 text-sm'
          onClick={() => navigate(ACCOUNT_URL(realm_name))}
        >
          <BadgeCheck className='size-4' />
          {t('shell.account.account')}
        </DropdownMenuItem>

        <DropdownMenuSeparator />

        <DropdownMenuGroup>
          <DropdownMenuLabel className='px-1.5 py-1 text-[11px] font-medium text-neutral-400 dark:text-neutral-500'>
            {t('shell.account.panel_mode')}
          </DropdownMenuLabel>
          <DropdownMenuItem
            className='min-h-9 gap-[11px] px-2.5 text-sm'
            onClick={() => switchPanel(ADMIN_PANEL)}
          >
            <Settings2 className='size-4' />
            {t('shell.account.panel_admin')}
            {panel === ADMIN_PANEL && <Check className='ml-auto size-4' />}
          </DropdownMenuItem>
          <DropdownMenuItem
            className='min-h-9 gap-[11px] px-2.5 text-sm'
            onClick={() => switchPanel(CONSOLE_PANEL)}
          >
            <LayoutGrid className='size-4' />
            {t('shell.account.panel_console')}
            {panel === CONSOLE_PANEL && <Check className='ml-auto size-4' />}
          </DropdownMenuItem>
        </DropdownMenuGroup>

        <DropdownMenuSeparator />

        <DropdownMenuItem className='min-h-9 gap-[11px] px-2.5 text-sm' onClick={logout}>
          <LogOut className='size-4' />
          {t('shell.account.logout')}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}
