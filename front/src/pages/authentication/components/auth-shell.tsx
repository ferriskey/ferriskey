import { useEffect, type ReactNode } from 'react'
import { useParams } from 'react-router'
import { BRAND_NAME } from '../constants'

export interface AuthShellProps {
  title: ReactNode
  description?: ReactNode
  notice?: ReactNode
  footer?: ReactNode
  realmName?: string
  children: ReactNode
}

export default function AuthShell({
  title,
  description,
  notice,
  footer,
  realmName,
  children,
}: AuthShellProps) {
  const { realm_name } = useParams()
  const realm = realmName ?? realm_name

  return (
    <AuthShellCenter
      footer={
        <>
          {realm && <span>{realm}</span>}
          {footer}
        </>
      }
    >
      <div className='flex w-full max-w-[420px] flex-col items-center gap-[26px]'>
        <span className='flex size-[84px] -rotate-[5deg] items-center justify-center rounded-md bg-fk-surface shadow-[0_1px_0_var(--color-fk-line),0_8px_18px_rgb(22_24_29/0.07)]'>
          <img src='/logo_ferriskey.png' alt={BRAND_NAME} className='h-[58px] w-14 object-contain' />
        </span>
        <div className='text-center'>
          <h1 className='text-[30px] leading-[1.15] font-semibold tracking-[-0.04em] text-balance text-fk-ink'>
            {title}
          </h1>
          {description && (
            <div className='mt-[9px] text-[15px] leading-normal text-fk-muted'>{description}</div>
          )}
        </div>
        {notice && <div className='w-full'>{notice}</div>}
        <section className='w-full'>{children}</section>
      </div>
    </AuthShellCenter>
  )
}

export function AuthShellCenter({
  children,
  footer,
}: {
  children: ReactNode
  footer?: ReactNode
}) {
  useEffect(() => {
    document.documentElement.dataset.style = 'ferriskey'
    return () => {
      delete document.documentElement.dataset.style
    }
  }, [])

  return (
    <div className='flex min-h-svh flex-col items-center gap-8 bg-fk-canvas px-5 pt-10 pb-7 text-fk-ink'>
      <main className='flex w-full flex-1 flex-col items-center justify-center'>{children}</main>
      {footer && (
        <footer className='flex flex-wrap justify-center gap-x-[18px] gap-y-1 text-[13px] text-fk-muted'>
          {footer}
        </footer>
      )}
    </div>
  )
}
