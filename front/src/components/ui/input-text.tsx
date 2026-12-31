import { cn } from '@/lib/utils'
import { Eye, EyeClosed } from 'lucide-react'
import { useId, useState } from 'react'
import { useTranslation } from 'react-i18next'
import { Input } from '@/components/ui/input'

export interface InputTextProps {
  name: string
  label: string
  value?: string | number
  type?: 'text' | 'number' | 'password' | 'email'
  className?: string
  onChange?: (value: string | number | undefined) => void
  onBlur?: () => void
  error?: string
  disabled?: boolean
  autoComplete?: string
  // variable to control the toggle visibility of the password even if it's in disable
  togglePasswordVisibility?: boolean
  /**
   * Mark the field as required: appends a red `*` after the label and sets
   * the HTML `required` attribute so the browser's native form validation
   * kicks in as a fallback if the form-level Zod validation is bypassed
   * (e.g., when the input is used outside react-hook-form).
   */
  required?: boolean
}

export function InputText({
  name,
  label,
  value = '',
  onChange,
  onBlur,
  type = 'text',
  error,
  className = '',
  disabled,
  autoComplete,
  togglePasswordVisibility = false,
  required = false,
}: InputTextProps) {
  const id = useId()
  const { t } = useTranslation()
  const [revealed, setRevealed] = useState(false)
  const currentValue = typeof value === 'number' && Number.isNaN(value) ? '' : value
  const isPassword = type === 'password'
  const canReveal =
    isPassword && String(currentValue).length > 0 && (!disabled || togglePasswordVisibility)

  return (
    <div className={cn('flex flex-col gap-[7px]', className)}>
      <label htmlFor={id} className='text-sm font-semibold text-foreground'>
        {label}
        {required && (
          <span aria-hidden='true' className='ml-0.5 text-destructive'>
            *
          </span>
        )}
      </label>

      <div className='relative'>
        <Input
          id={id}
          name={name}
          type={isPassword && revealed ? 'text' : type}
          className={cn(isPassword && 'pr-10')}
          disabled={disabled}
          required={required}
          aria-required={required || undefined}
          aria-invalid={error ? true : undefined}
          aria-describedby={error ? `${id}-error` : undefined}
          autoComplete={autoComplete}
          value={currentValue}
          onChange={(e) =>
            onChange?.(type === 'number' ? e.currentTarget.valueAsNumber : e.currentTarget.value)
          }
          onBlur={onBlur}
        />

        {canReveal && (
          <button
            type='button'
            onClick={() => setRevealed((shown) => !shown)}
            aria-label={t('portal_input.show_password')}
            aria-pressed={revealed}
            className='absolute inset-y-0 right-0 grid w-10 cursor-pointer place-items-center text-muted-foreground transition-colors hover:text-foreground'
          >
            {revealed ? <EyeClosed className='size-4' /> : <Eye className='size-4' />}
          </button>
        )}
      </div>

      {error && (
        <p id={`${id}-error`} className='text-xs font-medium text-destructive'>
          {error}
        </p>
      )}
    </div>
  )
}
