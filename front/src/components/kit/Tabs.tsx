import type { ReactNode } from 'react'
import { Link } from 'react-router-dom'
import { cn } from '@/lib/utils'

const TAB_BASE_CLASS =
  'inline-flex min-h-[29px] shrink-0 cursor-pointer items-center whitespace-nowrap rounded-md px-2.5 text-[13px] font-medium text-fk-ink transition-colors'
const TAB_ACTIVE_CLASS = 'bg-fk-surface shadow-[0_1px_2px_rgb(22_24_29/0.12)] dark:bg-[#45453f]'
const TAB_IDLE_CLASS = 'hover:bg-fk-surface/50'

export interface TabItem {
  key: string
  label: string
  href?: string
  count?: number
  warn?: boolean
}

interface TabsProps {
  tabs: readonly TabItem[]
  value: string
  onChange?: (key: string) => void
  children?: ReactNode
  className?: string
}

export function PageTabs({
  tabs,
  value,
  onChange,
  children,
  className,
}: TabsProps) {
  return (
    <div className={className}>
      <div role='tablist' className='flex w-fit max-w-full overflow-x-auto scrollbar-none rounded-md bg-secondary p-0.5'>
        {tabs.map((tab) => {
          const active = tab.key === value
          const inner = (
            <>
              {tab.label}
              {tab.warn && (
                <span className='ml-1.5 size-1.5 rounded-full bg-fk-amber-dot' />
              )}
              {tab.count !== undefined && (
                <span
                  className={cn(
                    'tnum ml-1.5 text-[11px]',
                    active ? 'text-fk-primary-text' : 'text-neutral-400 dark:text-neutral-500'
                  )}
                >
                  {tab.count}
                </span>
              )}
            </>
          )

          const shape = cn(TAB_BASE_CLASS, active ? TAB_ACTIVE_CLASS : TAB_IDLE_CLASS)

          return tab.href ? (
            <Link
              key={tab.key}
              to={tab.href}
              role='tab'
              aria-selected={active}
              className={shape}
            >
              {inner}
            </Link>
          ) : (
            <button
              key={tab.key}
              type='button'
              role='tab'
              aria-selected={active}
              onClick={() => onChange?.(tab.key)}
              className={shape}
            >
              {inner}
            </button>
          )
        })}
      </div>
      {children !== undefined && <div className='mt-3'>{children}</div>}
    </div>
  )
}
