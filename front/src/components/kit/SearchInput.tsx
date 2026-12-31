import { Search } from 'lucide-react'
import { cn } from '@/lib/utils'

export function SearchInput({
  value,
  onChange,
  placeholder,
  className,
}: {
  value: string
  onChange: (value: string) => void
  placeholder: string
  className?: string
}) {
  return (
    <label className={cn('relative flex h-9 min-w-[15rem] flex-1 items-center', className)}>
      <Search className='pointer-events-none absolute left-2.5 size-3.5 text-neutral-400 dark:text-neutral-500' />
      <input
        type='search'
        aria-label={placeholder}
        value={value}
        onChange={(e) => onChange(e.target.value)}
        placeholder={placeholder}
        className='h-full w-full rounded-md border border-input bg-fk-surface shadow-fk-field pl-8 pr-3 text-sm outline-none placeholder:text-neutral-400 focus:border-ring focus:ring-3 focus:ring-fk-primary-soft'
      />
    </label>
  )
}
