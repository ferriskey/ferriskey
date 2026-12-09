import { useTranslation } from 'react-i18next'

export function PageLoadFailed({ className = 'h-full' }: { className?: string }) {
  const { t } = useTranslation()

  return (
    <div className={`flex flex-col items-center justify-center gap-1 p-6 text-center ${className}`}>
      <p className='text-sm font-medium text-neutral-700 dark:text-neutral-300'>
        {t('shell.page_load_failed.title')}
      </p>
      <p className='max-w-sm text-sm text-neutral-500 dark:text-neutral-400'>
        {t('shell.page_load_failed.hint')}
      </p>
      <button
        type='button'
        onClick={() => window.location.reload()}
        className='mt-3 inline-flex h-9 cursor-pointer items-center justify-center rounded-sm bg-primary px-4 text-sm font-medium text-primary-foreground shadow-xs hover:bg-primary/90'
      >
        {t('action.reload')}
      </button>
    </div>
  )
}
