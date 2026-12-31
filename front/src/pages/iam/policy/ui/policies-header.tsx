import type { ReactNode } from 'react'
import { useParams } from 'react-router'
import { useTranslation } from 'react-i18next'
import { PageTabs } from '@/components/kit'
import {
  POLICIES_URL,
  POLICY_SCHEMA_URL,
  POLICY_TEMPLATES_URL,
  POLICY_TEST_URL,
  type RouterParams,
} from '@/routes/router'
import { tokens } from '@/styles/style-tokens'

export type PoliciesTab = 'policies' | 'templates' | 'schema' | 'test'

export function PoliciesHeader({ tab, action }: { tab: PoliciesTab; action?: ReactNode }) {
  const { realm_name } = useParams<RouterParams>()
  const { t } = useTranslation('policy')

  return (
    <>
      <div className={`flex flex-wrap items-start justify-between gap-3 ${tokens.header.spacing}`}>
        <div className='min-w-0'>
          <h1 className={tokens.header.title}>{t('title')}</h1>
          <p className='mt-[7px] text-[15px] text-neutral-500 dark:text-neutral-400'>
            {t('description')}
          </p>
        </div>
        {action}
      </div>
      <PageTabs
        className='mb-5'
        value={tab}
        tabs={[
          { key: 'policies', label: t('tabs.policies'), href: POLICIES_URL(realm_name) },
          { key: 'templates', label: t('tabs.templates'), href: POLICY_TEMPLATES_URL(realm_name) },
          { key: 'schema', label: t('tabs.schema'), href: POLICY_SCHEMA_URL(realm_name) },
          { key: 'test', label: t('tabs.test'), href: POLICY_TEST_URL(realm_name) },
        ]}
      />
    </>
  )
}
