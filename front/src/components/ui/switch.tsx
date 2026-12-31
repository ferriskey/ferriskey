import * as SwitchPrimitive from '@radix-ui/react-switch'
import { CheckIcon } from 'lucide-react'
import * as React from 'react'

import { cn } from '@/lib/utils'
import { FormControl, FormDescription, FormItem, FormLabel } from './form'

function Switch({
  className,
  checked = false,
  ...props
}: React.ComponentProps<typeof SwitchPrimitive.Root> & { checked?: boolean }) {
  return (
    <SwitchPrimitive.Root
      data-slot='switch'
      className={cn(
        'peer data-[state=checked]:bg-fk-primary data-[state=unchecked]:bg-[#8f949d] focus-visible:border-ring focus-visible:ring-fk-primary-soft inline-flex h-5 w-9 shrink-0 cursor-pointer items-center rounded-md p-[3px] transition-all outline-none focus-visible:ring-[3px] disabled:cursor-not-allowed disabled:opacity-50',
        className
      )}
      checked={checked}
      {...props}
    >
      <SwitchPrimitive.Thumb
        data-slot='switch-thumb'
        className={cn(
          'group/thumb pointer-events-none grid size-3.5 place-items-center rounded-sm bg-white transition-transform data-[state=checked]:translate-x-4 data-[state=unchecked]:translate-x-0'
        )}
      >
        <CheckIcon
          className='size-2.5 text-fk-primary opacity-0 group-data-[state=checked]/thumb:opacity-100'
          strokeWidth={3}
        />
      </SwitchPrimitive.Thumb>
    </SwitchPrimitive.Root>
  )
}

type FormSwitchProps = {
  label: string
  description: string | ((value: boolean) => string)
  checked?: boolean
  onChange: (checked: boolean) => void
}

function FormSwitch(props: FormSwitchProps) {
  return (
    <FormItem className='flex flex-row items-center justify-between gap-5 rounded-lg border p-3 shadow-sm'>
      <div className='space-y-0.5'>
        <FormLabel>{props.label}</FormLabel>
        <FormDescription>
          {typeof props.description === 'function'
            ? props.description(props.checked ?? false)
            : props.description
          }
        </FormDescription>
      </div>
      <FormControl>
        <Switch
          checked={props.checked}
          onCheckedChange={props.onChange}
        />
      </FormControl>
    </FormItem>

  )
}

export { FormSwitch, Switch }
