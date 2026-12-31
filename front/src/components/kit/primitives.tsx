import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'
import { initialsOf } from './initials'

export type PillTone =
  | 'neutral'
  | 'success'
  | 'info'
  | 'violet'
  | 'amber'
  | 'danger'
  | 'primary'

const pillTones: Record<PillTone, string> = {
  neutral: 'bg-fk-tile text-neutral-600 dark:bg-fk-raised dark:text-neutral-400',
  success: 'bg-fk-success-soft text-fk-success',
  info: 'bg-fk-info-soft text-fk-info',
  violet: 'bg-fk-violet-soft text-fk-violet',
  amber: 'bg-fk-amber-soft text-fk-amber',
  danger: 'bg-fk-danger-soft text-fk-danger',
  primary: 'bg-fk-primary-soft text-fk-primary-text',
}

export function Pill({
  tone = 'neutral',
  mono,
  className,
  children,
}: {
  tone?: PillTone
  mono?: boolean
  className?: string
  children: ReactNode
}) {
  return (
    <span
      className={cn(
        'inline-flex items-center gap-1 rounded-full px-2 py-0.5 text-xs font-medium whitespace-nowrap',
        mono && 'font-mono-ui',
        pillTones[tone],
        className
      )}
    >
      {children}
    </span>
  )
}

export function StatusDot({ on }: { on: boolean }) {
  return (
    <span
      className={cn(
        'inline-block size-[7px] rounded-full',
        on ? 'bg-fk-success-dot' : 'bg-[#8f949d]'
      )}
    />
  )
}

export function Avatar({
  name,
  size = 'md',
  className,
}: {
  name: string
  size?: 'md' | 'xl'
  className?: string
}) {
  return (
    <span
      aria-hidden
      className={cn(
        'grid shrink-0 place-items-center rounded-full bg-[#eaeae6] font-semibold text-neutral-900 dark:bg-fk-raised dark:text-neutral-100',
        size === 'md' && 'size-[34px] text-xs',
        size === 'xl' && 'size-14 text-xl sm:size-[72px] sm:text-2xl',
        className
      )}
    >
      {initialsOf(name)}
    </span>
  )
}

export function Eyebrow({ children }: { children: ReactNode }) {
  return (
    <p className='text-[13px] font-medium text-neutral-500 dark:text-neutral-400'>
      {children}
    </p>
  )
}

const iconTileTones = {
  info: 'bg-fk-info-soft text-fk-info',
  success: 'bg-fk-success-soft text-fk-success',
  violet: 'bg-fk-violet-soft text-fk-violet',
  amber: 'bg-fk-amber-soft text-fk-amber',
  danger: 'bg-fk-danger-soft text-fk-danger',
  primary: 'bg-fk-primary-soft text-fk-primary-text',
} as const

export function IconTile({
  tone,
  children,
  className,
}: {
  tone: keyof typeof iconTileTones
  children: ReactNode
  className?: string
}) {
  return (
    <span
      className={cn(
        'grid size-9 shrink-0 place-items-center rounded-md',
        iconTileTones[tone],
        className
      )}
    >
      {children}
    </span>
  )
}
