import type { ReactNode } from 'react'
import { useTranslation } from 'react-i18next'
import { Menu } from 'lucide-react'
import { LanguageSwitcher } from './language-switcher'
import { ThemeSwitcher } from './theme-switcher'
import { RealmPicker } from './realm-picker'

export function TopBar({
  realm,
  realmHrefFor,
  children,
  onOpenNav,
}: {
  realm: string
  realmHrefFor: (realmName: string) => string
  children?: ReactNode
  onOpenNav?: () => void
}) {
  const { t } = useTranslation()

  return (
    <header className='flex h-12 shrink-0 items-center gap-2 border-b border-fk-line bg-fk-canvas px-4 md:px-9'>
      {onOpenNav && (
        <button
          type='button'
          onClick={onOpenNav}
          aria-label={t('shell.open_navigation')}
          className='grid size-7 shrink-0 cursor-pointer place-items-center rounded-md text-neutral-500 transition-colors hover:bg-neutral-100 hover:text-neutral-900 dark:text-neutral-400 dark:hover:bg-fk-raised dark:hover:text-neutral-100'
        >
          <Menu className='size-4' />
        </button>
      )}
      <RealmPicker realm={realm} hrefFor={realmHrefFor} />

      {children}

      <div className='ml-auto flex items-center gap-2'>
        <LanguageSwitcher />
        <ThemeSwitcher />
      </div>
    </header>
  )
}
