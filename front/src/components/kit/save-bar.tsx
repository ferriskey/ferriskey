import { AnimatePresence, motion, useReducedMotion } from 'motion/react'
import type { ReactNode} from 'react'
import { useLayoutEffect, useRef, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { cn } from '@/lib/utils'
import { Button } from './button'

export interface SaveBarAction {
  label: string
  variant?: 'default' | 'destructive' | 'outline' | 'secondary' | 'ghost' | 'link'
  onClick: () => void
  icon?: ReactNode
  disabled?: boolean
}

export interface SaveBarProps {
  show: boolean
  title: string
  description?: string
  onCancel?: () => void
  actions: SaveBarAction[]
  cancelLabel?: string
  className?: string
}

export default function SaveBar({
  show,
  title,
  description,
  actions,
  onCancel,
  cancelLabel,
  className,
}: SaveBarProps) {
  const { t } = useTranslation()
  const prefersReducedMotion = useReducedMotion()
  const barRef = useRef<HTMLDivElement>(null)
  const [barHeight, setBarHeight] = useState(0)

  useLayoutEffect(() => {
    if (!show || !barRef.current) return
    const bar = barRef.current
    const update = () => setBarHeight(bar.getBoundingClientRect().height)
    const observer = new ResizeObserver(update)
    observer.observe(bar)
    return () => observer.disconnect()
  }, [show])

  return (
    <>
      <div
        aria-hidden='true'
        className='shrink-0 transition-[height] duration-200 ease-out motion-reduce:transition-none'
        style={{
          height: show && barHeight
            ? `calc(${barHeight}px + 3rem + env(safe-area-inset-bottom))`
            : 0,
        }}
      />

      <AnimatePresence>
        {show && (
          <motion.div
            ref={barRef}
            initial={prefersReducedMotion ? { opacity: 0 } : { y: 100, opacity: 0 }}
            animate={prefersReducedMotion ? { opacity: 1 } : { y: 0, opacity: 1 }}
            exit={prefersReducedMotion ? { opacity: 0 } : { y: 100, opacity: 0 }}
            transition={
              prefersReducedMotion
                ? { duration: 0.15 }
                : { type: 'spring', stiffness: 320, damping: 32 }
            }
            className={cn(
              'fixed inset-x-4 bottom-[calc(1.5rem+env(safe-area-inset-bottom))] z-40 mx-auto w-auto max-w-[680px]',
              'rounded-xl bg-fk-bar py-[9px] pr-[9px] pl-4 text-white shadow-[0_12px_32px_rgb(22_24_29/0.22)]',
              className
            )}
          >
            <div className='flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between sm:gap-4'>
              <div className='min-w-0'>
                <p className='text-sm font-semibold'>{title}</p>
                {description && (
                  <p className='text-[13px] text-[#c9cbd0]'>{description}</p>
                )}
              </div>

              <div className='flex shrink-0 items-center gap-2'>
                {onCancel && (
                  <Button
                    variant='ghost'
                    className='bg-fk-bar-raised text-white hover:bg-fk-bar-raised/80 hover:text-white'
                    onClick={onCancel}
                  >
                    {cancelLabel ?? t('action.discard')}
                  </Button>
                )}
                {actions.map((action) => (
                  <Button
                    key={action.label}
                    variant={action.variant ?? 'default'}
                    className={
                      action.variant === undefined || action.variant === 'default'
                        ? 'bg-white text-[#16181d] hover:bg-white/90'
                        : action.variant === 'destructive'
                          ? 'bg-[#b3261e] text-white hover:bg-[#b3261e]/90'
                          : 'bg-fk-bar-raised text-white hover:bg-fk-bar-raised/80 hover:text-white'
                    }
                    onClick={action.onClick}
                    disabled={action.disabled}
                  >
                    {action.icon}
                    {action.label}
                  </Button>
                ))}
              </div>
            </div>
          </motion.div>
        )}
      </AnimatePresence>
    </>
  )
}
