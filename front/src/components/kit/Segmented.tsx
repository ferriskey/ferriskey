import { cn } from '@/lib/utils'

export interface SegmentedItem {
  key: string
  label: string
}

export function Segmented({
  items,
  value,
  onChange,
  className,
}: {
  items: readonly SegmentedItem[]
  value: string
  onChange: (key: string) => void
  className?: string
}) {
  return (
    <div
      role='tablist'
      className={cn(
        'inline-flex items-center rounded-md bg-secondary p-0.5',
        className
      )}
    >
      {items.map((item) => {
        const active = item.key === value
        return (
          <button
            key={item.key}
            type='button'
            role='tab'
            aria-selected={active}
            onClick={() => onChange(item.key)}
            className={cn(
              'cursor-pointer min-h-7 rounded-md px-2.5 text-[13px] font-medium text-fk-ink transition-colors',
              'focus-visible:outline-none focus-visible:ring-3 focus-visible:ring-fk-primary/30',
              active
                ? 'bg-fk-surface shadow-[0_1px_2px_rgb(22_24_29/0.12)] dark:bg-[#45453f]'
                : 'hover:bg-fk-surface/50'
            )}
          >
            {item.label}
          </button>
        )
      })}
    </div>
  )
}
