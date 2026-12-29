import { LogOut, Monitor, ShieldOff, UserRound } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { useAccountTabs } from './use-account-tabs'
import { ConfirmDeleteAlert } from '@/components/confirm-delete-alert'
import { useConfirmDeleteAlert } from '@/hooks/use-confirm-delete-alert.ts'
import {
  Button,
  DataView,
  DetailHeader,
  IconTile,
  PageShell,
  PageTabs,
  PaginationBar,
  Pill,
  Section,
  type Column,
  type PagedListing,
  type PaginationMetadata,
  type ViewMode,
} from '@/components/kit'
import { cn } from '@/lib/utils'
import { tokens } from '@/styles/style-tokens'
import { formatDate, formatDateTime } from '@/utils/format-date'
import type { Schemas } from '@/api/api.client'

type User = Schemas.User
type OwnSessionDto = Schemas.Paginated_OwnSessionDto['data'][number]

const SESSION_VIEW: ViewMode = 'list'

export interface PageAccountSessionsProps {
  profile?: User
  isLoading: boolean
  isSessionsLoading: boolean
  sessions: OwnSessionDto[]
  pagination?: PaginationMetadata
  listing: PagedListing
  onRevoke: (sessionId: string) => void
  onRevokeOthers: () => void
}

export default function PageAccountSessions({
  profile,
  isLoading,
  isSessionsLoading,
  sessions,
  pagination,
  listing,
  onRevoke,
  onRevokeOthers,
}: PageAccountSessionsProps) {
  const { t } = useTranslation('account')
  const { confirm, ask, close } = useConfirmDeleteAlert()

  const { tabs, tab } = useAccountTabs()

  const deviceName = (session: OwnSessionDto) => session.user_agent ?? t('sessions.this_device')

  const persistence = (session: OwnSessionDto) => {
    if (session.offline) return 'offline'
    return session.persistent ? 'remembered' : 'browser'
  }

  const askRevoke = (session: OwnSessionDto) =>
    ask({
      title: t('sessions.confirm.title'),
      description: t('sessions.confirm.description', { device: deviceName(session) }),
      onConfirm: () => {
        onRevoke(session.id)
        close()
      },
    })

  const askRevokeOthers = () =>
    ask({
      title: t('sessions.confirm_others.title'),
      description: t('sessions.confirm_others.description'),
      onConfirm: () => {
        onRevokeOthers()
        close()
      },
    })

  const total = pagination?.total ?? sessions.length
  const hasOtherSessions = sessions.some((session) => !session.current)

  const columns: Column<OwnSessionDto>[] = [
    {
      key: 'device',
      header: t('sessions.columns.device'),
      render: (session) => (
        <div className='flex min-w-0 items-center gap-3'>
          <IconTile tone='info' className='size-7'>
            <Monitor className='size-3.5' strokeWidth={1.75} />
          </IconTile>
          <p className='flex min-w-0 items-center gap-1.5 truncate font-medium text-neutral-900 dark:text-neutral-100'>
            <span className='truncate'>{session.user_agent ?? t('sessions.unknown_device')}</span>
            {session.current && (
              <Pill tone='success' mono>
                {t('sessions.current')}
              </Pill>
            )}
            {session.offline && (
              <Pill tone='amber' mono>
                {t('sessions.offline')}
              </Pill>
            )}
          </p>
        </div>
      ),
    },
    {
      key: 'ip_address',
      header: t('sessions.columns.ip_address'),
      render: (session) => (
        <span className='font-mono-ui text-[12px] text-neutral-600 dark:text-neutral-400'>
          {session.ip_address ?? t('sessions.unknown_ip')}
        </span>
      ),
    },
    {
      key: 'persistent',
      header: t('sessions.columns.persistent'),
      render: (session) => (
        <Pill tone={session.persistent ? 'info' : 'neutral'} mono>
          {t(`sessions.persistent_state.${persistence(session)}`)}
        </Pill>
      ),
    },
    {
      key: 'last_seen_at',
      header: t('sessions.columns.last_seen_at'),
      align: 'right',
      render: (session) => (
        <span className='tnum whitespace-nowrap'>
          {session.last_seen_at ? formatDateTime(session.last_seen_at) : t('sessions.never')}
        </span>
      ),
      sortKey: 'last_seen_at',
    },
    {
      key: 'expires_at',
      header: t('sessions.columns.expires_at'),
      align: 'right',
      render: (session) => (
        <span className='tnum whitespace-nowrap'>{formatDateTime(session.expires_at)}</span>
      ),
      sortKey: 'expires_at',
    },
    {
      key: 'created_at',
      header: t('sessions.columns.created_at'),
      align: 'right',
      render: (session) => (
        <span className='tnum whitespace-nowrap'>{formatDateTime(session.created_at)}</span>
      ),
      sortKey: 'created_at',
    },
    {
      key: 'actions',
      header: '',
      align: 'right',
      render: (session) =>
        session.current ? null : (
          <Button
            variant='ghost'
            size='sm'
            aria-label={t('sessions.revoke_label', { device: deviceName(session) })}
            onClick={() => askRevoke(session)}
            className='shrink-0 text-neutral-400 dark:text-neutral-500 hover:text-fk-danger'
          >
            <LogOut className='size-3.5' />
            {t('sessions.revoke')}
          </Button>
        ),
    },
  ]

  if (isLoading) {
    return (
      <PageShell>
        <div className='flex items-center gap-3'>
          <div className='size-15 animate-pulse rounded-md bg-neutral-100 dark:bg-fk-raised' />
          <div className='space-y-2'>
            <div className='h-5 w-48 animate-pulse rounded bg-neutral-100 dark:bg-fk-raised' />
            <div className='h-4 w-32 animate-pulse rounded bg-neutral-100 dark:bg-fk-raised' />
          </div>
        </div>
      </PageShell>
    )
  }

  if (!profile) {
    return (
      <PageShell>
        <div className={cn(tokens.surface.panel, 'grid place-items-center px-6 py-16')}>
          <p className='text-sm font-medium text-neutral-700 dark:text-neutral-300'>
            {t('unavailable.title')}
          </p>
          <p className='mt-1 max-w-sm text-center text-sm text-neutral-500 dark:text-neutral-400'>
            {t('unavailable.description')}
          </p>
        </div>
      </PageShell>
    )
  }

  return (
    <PageShell>
      <DetailHeader
        icon={
          <IconTile tone='primary' className='size-15'>
            <UserRound className='size-6' strokeWidth={1.75} />
          </IconTile>
        }
        title={profile.username}
        pills={
          <Pill tone={profile.email_verified ? 'info' : 'amber'} mono>
            {profile.email_verified ? t('header.email_verified') : t('header.email_unverified')}
          </Pill>
        }
        meta={
          <dl className='shrink-0 text-right text-xs text-neutral-500 dark:text-neutral-400'>
            <dt className='sr-only'>{t('header.member_since_label')}</dt>
            <dd className='tnum'>
              {t('header.member_since', { date: formatDate(profile.created_at) })}
            </dd>
            <dt className='sr-only'>{t('header.identifier_label')}</dt>
            <dd className='font-mono-ui text-[11px] text-neutral-400 dark:text-neutral-500'>{profile.id}</dd>
          </dl>
        }
      />

      <PageTabs tabs={tabs} value={tab} className='mt-5' />

      <div className={cn('mt-5', tokens.page.blockGap)}>
        <Section
          title={t('sessions.title', { total })}
          description={t('sessions.description')}
          contained={false}
          action={
            hasOtherSessions && (
              <Button variant='outline' size='sm' onClick={askRevokeOthers}>
                <ShieldOff className='size-3.5' />
                {t('sessions.revoke_others')}
              </Button>
            )
          }
        >
          <DataView
            listing={listing}
            rows={sessions}
            columns={columns}
            card={{
              title: (session) => session.user_agent ?? t('sessions.unknown_device'),
              subtitle: (session) => session.ip_address ?? t('sessions.unknown_ip'),
              footer: (session) => formatDateTime(session.created_at),
            }}
            getKey={(session) => session.id}
            view={SESSION_VIEW}
            loading={isSessionsLoading}
            sort={listing.state.sort}
            onSortChange={listing.setSort}
            emptyLabel={t('sessions.empty')}
          />
          {pagination && (
            <div className='mt-3 px-1'>
              <PaginationBar pagination={pagination} onPageChange={listing.setPage} />
            </div>
          )}
        </Section>
      </div>

      <ConfirmDeleteAlert
        title={confirm.title}
        description={confirm.description}
        open={confirm.open}
        onConfirm={confirm.onConfirm}
        onCancel={close}
      />
    </PageShell>
  )
}
