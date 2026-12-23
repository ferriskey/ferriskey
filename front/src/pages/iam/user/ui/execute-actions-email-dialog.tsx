import { useEffect, useMemo, useRef, useState, type FormEvent, type RefObject } from 'react'
import { AlertTriangle, Check, Mail } from 'lucide-react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import type { Schemas } from '@/api/api.client'
import { useGetClient, useGetClients } from '@/api/client.api'
import { useGetRealm } from '@/api/realm.api'
import { useSendExecuteActionsEmail } from '@/api/user.api'
import { Button } from '@/components/kit/button'
import {
  Dialog,
  DialogBody,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { DurationInput } from '@/components/ui/duration-input'
import { Input } from '@/components/ui/input'
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from '@/components/ui/select'
import { apiErrorMessage } from '@/lib/api-error'
import { cn } from '@/lib/utils'

type RequiredAction = Schemas.RequiredAction
type User = Schemas.User

const AVAILABLE_ACTIONS: RequiredAction[] = [
  'verify_email',
  'update_password',
  'configure_otp',
  'configure_passkey',
]

const NO_CLIENT = '__none__'
const DEFAULT_MAX_LIFESPAN = 43200
const MIN_LIFESPAN = 60

export interface ExecuteActionsEmailDialogProps {
  open: boolean
  realm: string
  user: User
  initialActions: RequiredAction[]
  returnFocusRef?: RefObject<HTMLButtonElement | null>
  onOpenChange: (open: boolean) => void
}

export default function ExecuteActionsEmailDialog({
  open,
  realm,
  user,
  initialActions,
  returnFocusRef,
  onOpenChange,
}: ExecuteActionsEmailDialogProps) {
  const { t } = useTranslation('user')
  const { data: realmData } = useGetRealm({ realm })
  const { data: clientsResponse } = useGetClients({
    realm,
    query: { enabled: true, limit: 100 },
    enabled: open,
  })
  const { mutate: sendEmail, isPending } = useSendExecuteActionsEmail()

  const maxLifespan =
    realmData?.settings?.action_token_max_lifespan_seconds ?? DEFAULT_MAX_LIFESPAN
  const defaultLifespan =
    realmData?.settings?.action_token_default_lifespan_seconds ?? maxLifespan

  const defaultSelected = useMemo<RequiredAction[]>(
    () => (initialActions.length > 0 ? [...initialActions] : ['update_password']),
    [initialActions]
  )

  const [wasOpen, setWasOpen] = useState(open)
  const [selectedActions, setSelectedActions] = useState<RequiredAction[]>(defaultSelected)
  const [selectedClientUuid, setSelectedClientUuid] = useState<string>(NO_CLIENT)
  const [redirectUri, setRedirectUri] = useState('')
  const [lifespanSeconds, setLifespanSeconds] = useState<number | null>(null)
  const dialogSessionRef = useRef(0)

  useEffect(() => {
    dialogSessionRef.current += 1
  }, [open])

  if (open !== wasOpen) {
    setWasOpen(open)
    if (open) {
      setSelectedActions(defaultSelected)
      setSelectedClientUuid(NO_CLIENT)
      setRedirectUri('')
      setLifespanSeconds(null)
    }
  }

  const clients = useMemo(
    () => (clientsResponse?.data ?? []).filter((c) => c.enabled),
    [clientsResponse]
  )

  const selectedClient = useMemo(
    () =>
      selectedClientUuid !== NO_CLIENT
        ? clients.find((c) => c.id === selectedClientUuid)
        : undefined,
    [clients, selectedClientUuid]
  )

  const { data: clientDetailResponse } = useGetClient({
    realm,
    clientId: open && selectedClient ? selectedClient.id : undefined,
  })

  const registeredRedirectUris = useMemo(
    () =>
      (clientDetailResponse?.data?.redirect_uris ?? [])
        .filter((uri) => uri.enabled)
        .map((uri) => uri.value),
    [clientDetailResponse]
  )

  const userDisabled = !user.enabled
  const missingEmail = !user.email?.trim()
  const blocked = userDisabled || missingEmail

  const lifespanError =
    lifespanSeconds != null && lifespanSeconds < MIN_LIFESPAN
      ? t('detail.overview.execute_actions_email.validation.lifespan_min')
      : lifespanSeconds != null && lifespanSeconds > maxLifespan
        ? t('detail.overview.execute_actions_email.validation.lifespan_max', {
            max: maxLifespan,
          })
        : undefined

  const redirectError =
    selectedClient && !redirectUri.trim()
      ? t('detail.overview.execute_actions_email.validation.redirect_required')
      : undefined

  const canSubmit =
    !blocked &&
    !isPending &&
    selectedActions.length > 0 &&
    !lifespanError &&
    !redirectError

  const toggleAction = (action: RequiredAction) => {
    setSelectedActions((prev) =>
      prev.includes(action) ? prev.filter((item) => item !== action) : [...prev, action]
    )
  }

  const handleClientChange = (nextId: string) => {
    setSelectedClientUuid(nextId)
    setRedirectUri('')
  }

  const handleSubmit = (event: FormEvent) => {
    event.preventDefault()
    if (!canSubmit) return

    const requestSession = dialogSessionRef.current

    sendEmail(
      {
        path: {
          realm_name: realm,
          user_id: user.id,
        },
        body: {
          actions: selectedActions,
          client_id: selectedClient ? selectedClient.client_id : null,
          redirect_uri: selectedClient ? redirectUri.trim() : null,
          lifespan_seconds: lifespanSeconds,
        },
      },
      {
        onSuccess: () => {
          toast.success(
            t('detail.overview.execute_actions_email.toast.sent', {
              email: user.email ?? user.username,
            })
          )
          if (dialogSessionRef.current === requestSession) {
            onOpenChange(false)
          }
        },
        onError: (error) => {
          toast.error(
            apiErrorMessage(
              error,
              t('detail.overview.execute_actions_email.toast.failed')
            )
          )
        },
      }
    )
  }

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        className='flex max-h-[90vh] flex-col overflow-hidden sm:max-w-lg'
        onCloseAutoFocus={(event) => {
          if (returnFocusRef?.current) {
            event.preventDefault()
            returnFocusRef.current.focus()
          }
        }}
      >
        <DialogHeader>
          <DialogTitle className='flex items-center gap-2'>
            <Mail className='size-4 text-fk-primary' />
            {t('detail.overview.execute_actions_email.dialog.title')}
          </DialogTitle>
          <DialogDescription>
            {t('detail.overview.execute_actions_email.dialog.description', {
              username: user.username,
            })}
          </DialogDescription>
        </DialogHeader>

        <form onSubmit={handleSubmit} className='flex min-h-0 flex-1 flex-col'>
          <DialogBody className='space-y-5 overflow-y-auto'>
            {blocked && (
              <div className='flex items-start gap-2.5 rounded-md border border-fk-amber-border bg-fk-amber-soft/50 px-3 py-2.5 text-xs text-neutral-700 dark:text-neutral-300'>
                <AlertTriangle className='mt-0.5 size-4 shrink-0 text-fk-amber' />
                <span>
                  {userDisabled
                    ? t('detail.overview.execute_actions_email.blocked.disabled')
                    : t('detail.overview.execute_actions_email.blocked.no_email')}
                </span>
              </div>
            )}

            <div className='space-y-2'>
              <p className='text-sm font-medium text-neutral-900 dark:text-neutral-100'>
                {t('detail.overview.execute_actions_email.fields.actions.label')}
              </p>
              <p className='text-xs text-neutral-500 dark:text-neutral-400'>
                {t('detail.overview.execute_actions_email.fields.actions.description')}
              </p>
              <div className='grid gap-2'>
                {AVAILABLE_ACTIONS.map((action) => {
                  const selectedIndex = selectedActions.indexOf(action)
                  const active = selectedIndex !== -1
                  return (
                    <button
                      key={action}
                      type='button'
                      role='checkbox'
                      aria-checked={active}
                      onClick={() => toggleAction(action)}
                      className={cn(
                        'flex cursor-pointer items-center gap-2.5 rounded-md border px-3 py-2 text-left transition-colors',
                        active
                          ? 'border-fk-primary-border bg-fk-primary-soft'
                          : 'border-fk-line bg-white hover:bg-neutral-50 dark:bg-fk-surface dark:hover:bg-fk-raised'
                      )}
                    >
                      <span
                        className={cn(
                          'grid size-4 shrink-0 place-items-center rounded border transition-colors',
                          active
                            ? 'border-fk-primary bg-fk-primary text-white'
                            : 'border-fk-line bg-white dark:bg-fk-surface'
                        )}
                      >
                        {active && <Check className='size-2.5' strokeWidth={3} />}
                      </span>
                      <span className='min-w-0 flex-1'>
                        <span
                          className={cn(
                            'block text-xs font-medium',
                            active
                              ? 'text-fk-primary-text'
                              : 'text-neutral-900 dark:text-neutral-100'
                          )}
                        >
                          {t(`detail.overview.required_actions.options.${action}.label`)}
                        </span>
                      </span>
                      {active && (
                        <span className='tnum rounded bg-fk-primary/10 px-1.5 py-0.5 text-[11px] font-medium text-fk-primary-text'>
                          #{selectedIndex + 1}
                        </span>
                      )}
                    </button>
                  )
                })}
              </div>
              {selectedActions.length === 0 && (
                <p className='text-xs text-fk-danger'>
                  {t('detail.overview.execute_actions_email.validation.actions_required')}
                </p>
              )}
            </div>

            <div className='space-y-2'>
              <label
                htmlFor='execute-actions-client'
                className='block text-sm font-medium text-neutral-900 dark:text-neutral-100'
              >
                {t('detail.overview.execute_actions_email.fields.client.label')}
              </label>
              <p className='text-xs text-neutral-500 dark:text-neutral-400'>
                {t('detail.overview.execute_actions_email.fields.client.description')}
              </p>
              <Select value={selectedClientUuid} onValueChange={handleClientChange}>
                <SelectTrigger id='execute-actions-client' className='w-full'>
                  <SelectValue
                    placeholder={t(
                      'detail.overview.execute_actions_email.fields.client.none'
                    )}
                  />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value={NO_CLIENT}>
                    {t('detail.overview.execute_actions_email.fields.client.none')}
                  </SelectItem>
                  {clients.map((client) => (
                    <SelectItem key={client.id} value={client.id}>
                      {client.name || client.client_id} ({client.client_id})
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>

            {selectedClient && (
              <div className='space-y-2'>
                <label
                  htmlFor='execute-actions-redirect-uri'
                  className='block text-sm font-medium text-neutral-900 dark:text-neutral-100'
                >
                  {t('detail.overview.execute_actions_email.fields.redirect_uri.label')}
                </label>
                <Input
                  id='execute-actions-redirect-uri'
                  type='url'
                  value={redirectUri}
                  onChange={(e) => setRedirectUri(e.target.value)}
                  placeholder={t(
                    'detail.overview.execute_actions_email.fields.redirect_uri.placeholder'
                  )}
                  aria-invalid={Boolean(redirectError)}
                />
                {registeredRedirectUris.length > 0 && (
                  <div className='flex flex-wrap gap-1.5 pt-1'>
                    {registeredRedirectUris.map((uri) => (
                      <button
                        key={uri}
                        type='button'
                        onClick={() => setRedirectUri(uri)}
                        className='cursor-pointer rounded border border-fk-line bg-neutral-50 px-2 py-0.5 font-mono-ui text-[11px] text-neutral-600 transition-colors hover:border-fk-primary-border hover:text-fk-primary-text dark:bg-fk-raised dark:text-neutral-300'
                      >
                        {uri}
                      </button>
                    ))}
                  </div>
                )}
                {redirectError && <p className='text-xs text-fk-danger'>{redirectError}</p>}
              </div>
            )}

            <div className='space-y-2'>
              <p className='text-sm font-medium text-neutral-900 dark:text-neutral-100'>
                {t('detail.overview.execute_actions_email.fields.lifespan.label')}
              </p>
              <p className='text-xs text-neutral-500 dark:text-neutral-400'>
                {t('detail.overview.execute_actions_email.fields.lifespan.description', {
                  defaultSeconds: defaultLifespan,
                  maxSeconds: maxLifespan,
                })}
              </p>
              <DurationInput
                label={t('detail.overview.execute_actions_email.fields.lifespan.label')}
                value={lifespanSeconds}
                nullable
                error={lifespanError}
                onChange={setLifespanSeconds}
              />
            </div>
          </DialogBody>

          <DialogFooter>
            <Button
              type='button'
              variant='outline'
              onClick={() => onOpenChange(false)}
              disabled={isPending}
            >
              {t('detail.overview.execute_actions_email.dialog.cancel')}
            </Button>
            <Button type='submit' disabled={!canSubmit}>
              {isPending
                ? t('detail.overview.execute_actions_email.dialog.sending')
                : t('detail.overview.execute_actions_email.dialog.submit')}
            </Button>
          </DialogFooter>
        </form>
      </DialogContent>
    </Dialog>
  )
}
